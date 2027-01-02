//! What a call certainly writes: the places its callee writes on every path that
//! returns, through the calls that one makes too.

use super::given::{Given, arguments};
use super::place::{Named, Place, is_immutable, named};
use super::{bindings, moved};
use crate::ast::{AstId, ClosureExpr, Expr, Function, Pattern};
use crate::elaborator::flow::{Access, Body, Check, Fact, handed_back};
use crate::hashmap::{IndexMap, IndexSet};
use crate::semantics::Semantics;
use crate::source_place::runs_nothing;
use std::rc::Rc;

pub(super) struct CertainWrites<'a> {
    sem: &'a Semantics,
    /// By callee, the places it writes, each in a `global` or in the cell that a
    /// parameter, or a variable a closure copied, leads to.
    of: IndexMap<AstId, Rc<Written>>,
    /// The callees reached from the one asked about, and what is known of each
    /// so far, until all is known.
    solving: IndexMap<AstId, (Callee<'a>, Rc<Written>)>,
    /// The literal each variable holding a closure was bound to.
    closures: IndexMap<AstId, &'a ClosureExpr>,
}

/// What a call runs.
#[derive(Clone, Copy)]
enum Callee<'a> {
    Function(&'a Function),
    Closure(&'a ClosureExpr),
}

impl<'a> Callee<'a> {
    fn id(self) -> AstId {
        match self {
            Callee::Function(function) => function.id,
            Callee::Closure(closure) => closure.id,
        }
    }

    /// Which parameter `root` is.
    fn param(self, root: AstId) -> Option<usize> {
        match self {
            Callee::Function(function) => function.params.iter().position(|p| p.id == root),
            Callee::Closure(closure) => closure.params.iter().position(|p| p.id == root),
        }
    }

    /// Whether the defaults that a call of `given` arguments leaves to fill in
    /// certainly run nothing. A trait's method has them in the trait.
    fn defaults_run_nothing(self, given: usize) -> bool {
        let filled = match self {
            Callee::Function(function) => &function.params[given..],
            Callee::Closure(_) => &[],
        };
        (filled.iter()).all(|param| param.default.as_ref().is_some_and(runs_nothing))
    }

    fn body(self) -> Option<Body<'a>> {
        match self {
            Callee::Function(function) => function.body.as_ref().map(Body::Block),
            Callee::Closure(closure) => Some(Body::Expr(&closure.body)),
        }
    }
}

impl<'a> CertainWrites<'a> {
    pub(super) fn new(sem: &'a Semantics) -> Self {
        Self {
            sem,
            of: IndexMap::default(),
            solving: IndexMap::default(),
            closures: IndexMap::default(),
        }
    }

    /// Note the closure a `let` of `pattern` binds a variable to.
    pub(super) fn bind(&mut self, pattern: &Pattern, value: Option<&'a Expr>) {
        if let Some(Expr::Closure(closure)) = value
            && let [variable] = bindings(pattern)[..]
        {
            self.closures.insert(variable, closure);
        }
    }

    /// The closure `expr` is, or the one the variable it names was bound to.
    pub(super) fn closure_at(&self, expr: &'a Expr) -> Option<&'a ClosureExpr> {
        match expr {
            Expr::Closure(closure) => Some(closure),
            Expr::Ident(ident) => {
                let variable = self.sem.referenced_symbol(ident.name_id())?;
                self.closures.get(&variable).copied()
            }
            _ => None,
        }
    }

    /// What `call` certainly runs, where the source says.
    fn callee(&self, call: &'a Expr) -> Option<Callee<'a>> {
        if let Some(function) = self.sem.callee_body_at(call) {
            return Some(Callee::Function(function));
        }
        let Expr::Call(call) = call else {
            return None;
        };
        // A variable assigned anew may hold another closure by now.
        if let Some(Named::Variable(holder)) = named(self.sem, &call.callee)
            && !is_immutable(self.sem, holder.root)
        {
            return None;
        }
        self.closure_at(&call.callee).map(Callee::Closure)
    }

    /// The places the callee of `call` writes, as the caller names them. What it
    /// writes through a lend is not among them: lending by `&mut` is itself the
    /// write. `None` where no path returns from it.
    pub(super) fn written(&mut self, call: &'a Expr) -> Option<Vec<Place>> {
        let Some(callee) = self.callee(call) else {
            return Some(Vec::new());
        };
        let args = arguments(self.sem, call);
        let written = self.of(callee);
        let places = written.0.as_ref()?;
        let named_here = places
            .iter()
            .filter_map(|place| match callee.param(place.root) {
                Some(param) => {
                    let (arg, later) = args.get(param..)?.split_first()?;
                    let held = in_cell_given(self.sem, arg, place)?;
                    // The callee has the cell there was before what is
                    // evaluated later replaced it.
                    let same = held.stays()
                        || arg.lent.is_some()
                        || later.iter().all(|given| runs_nothing(given.expr))
                            && callee.defaults_run_nothing(args.len());
                    same.then_some(held)
                }
                None => Some(place.clone()),
            })
            .collect();
        Some(named_here)
    }

    /// What `callee` writes. While the callees it reaches are being solved,
    /// what is known so far: that none returns, until a path that does is found,
    /// and then no less than what it writes.
    fn of(&mut self, callee: Callee<'a>) -> Rc<Written> {
        if let Some(places) = self.of.get(&callee.id()) {
            return Rc::clone(places);
        }
        let outermost = self.solving.is_empty();
        let (_, known) = (self.solving)
            .entry(callee.id())
            .or_insert_with(|| (callee, Rc::new(Written(None))));
        if !outermost {
            return Rc::clone(known);
        }
        let mut found = 0;
        while found < self.solving.len() {
            self.walk(found);
            found += 1;
        }
        // A callee is mostly found after its callers, so the last go first.
        while (0..found)
            .rev()
            .fold(false, |changed, at| self.walk(at) | changed)
        {}
        let solved = std::mem::take(&mut self.solving);
        (self.of).extend(solved.into_iter().map(|(id, (_, written))| (id, written)));
        Rc::clone(&self.of[&callee.id()])
    }

    /// Read the body of the callee at `at` in `solving`, and answer whether that
    /// changes what is known of it. Each it calls is added there.
    fn walk(&mut self, at: usize) -> bool {
        let sem = self.sem;
        let callee = self.solving[at].0;
        let none = Written(Some(IndexSet::default()));
        let written = match callee.body() {
            Some(body) => {
                let mut walk = Walk {
                    own: IndexSet::default(),
                    writes: self,
                };
                handed_back(sem, &mut walk, none, body).unwrap_or(Written(None))
            }
            None => none,
        };
        let known = &mut self.solving[at].1;
        let changed = **known != written;
        *known = Rc::new(written);
        changed
    }
}

/// `place`, in the cell a parameter given `arg` leads to, as the caller names it.
fn in_cell_given(sem: &Semantics, arg: &Given<'_>, place: &Place) -> Option<Place> {
    let given = moved(arg.expr).unwrap_or(arg.expr);
    match named(sem, given)? {
        Named::Variable(base) => Some(base.in_cell(sem, given)?.holding(place)),
        // A cell inside a cell may have been replaced.
        Named::Held { .. } => None,
    }
}

/// The places every path reaching a point has written. `None` where none does,
/// as past a call that is not known to return.
#[derive(Clone, PartialEq)]
struct Written(Option<IndexSet<Place>>);

impl Fact for Written {
    fn join(self, other: Self) -> Self {
        Self(match (self.0, other.0) {
            (Some(mut places), Some(others)) => {
                places.retain(|place| others.contains(place));
                Some(places)
            }
            (places, others) => places.or(others),
        })
    }
}

struct Walk<'w, 'a> {
    /// The variables the body binds, past its parameters.
    own: IndexSet<AstId>,
    writes: &'w mut CertainWrites<'a>,
}

impl Walk<'_, '_> {
    /// Record `place`, where it outlasts the call and a caller can name it.
    fn write(&self, place: Place, at: &mut Written) {
        if place.is_reached_anywhere(self.writes.sem)
            && place.stays()
            && !self.own.contains(&place.root)
            && let Some(places) = &mut at.0
        {
            places.insert(place);
        }
    }
}

impl<'a> Check<'a> for Walk<'_, 'a> {
    type Fact = Written;

    fn place(&mut self, expr: &'a Expr, access: Access, at: &mut Written) {
        if access == Access::Read {
            return;
        }
        match named(self.writes.sem, expr) {
            Some(
                Named::Variable(place)
                | Named::Held {
                    held: Some(place), ..
                },
            ) => self.write(place, at),
            Some(Named::Held { held: None, .. }) | None => {}
        }
    }

    fn call(&mut self, call: &'a Expr, at: &mut Written) {
        if let Some(receiver) = Given::receiver(self.writes.sem, call)
            && let Some(access) = receiver.lent
        {
            self.place(receiver.expr, access, at);
        }
        match self.writes.written(call) {
            Some(written) => written.into_iter().for_each(|place| self.write(place, at)),
            None => at.0 = None,
        }
    }

    fn bind(&mut self, pattern: &'a Pattern, value: Option<&'a Expr>) {
        self.own.extend(bindings(pattern));
        self.writes.bind(pattern, value);
    }
}
