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

/// The fields a place a callee writes may lie under. Where a type holds itself,
/// a recursive call names a deeper one each time round, down each such field.
const DEEPEST: usize = 6;

pub(super) struct CertainWrites<'a> {
    sem: &'a Semantics,
    /// By callee, the places it writes, each in a `global` or in the cell that a
    /// parameter, or a variable a closure copied, leads to.
    of: IndexMap<AstId, Rc<IndexSet<Place>>>,
    /// The callees reached from the one asked about, until all are known.
    solving: IndexMap<AstId, Solving<'a>>,
    /// A callee in `solving` was read from before all it writes was known.
    recursive: bool,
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
            recursive: false,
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
    /// write.
    pub(super) fn written(&mut self, call: &'a Expr) -> Vec<Place> {
        let Some(callee) = self.callee(call) else {
            return Vec::new();
        };
        let args = arguments(self.sem, call);
        let places = self.of(callee);
        places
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
            .collect()
    }

    fn of(&mut self, callee: Callee<'a>) -> Rc<IndexSet<Place>> {
        if let Some(places) = self.of.get(&callee.id()) {
            return Rc::clone(places);
        }
        if let Some(solving) = self.solving.get(&callee.id()) {
            self.recursive |= solving.walked == Walked::Under;
            return Rc::clone(&solving.places);
        }
        let outermost = self.solving.is_empty();
        let started = Solving {
            callee,
            places: Rc::default(),
            walked: Walked::Under,
        };
        self.solving.insert(callee.id(), started);
        self.walk(callee);
        if outermost {
            self.settle();
            return Rc::clone(&self.of[&callee.id()]);
        }
        Rc::clone(&self.solving[&callee.id()].places)
    }

    /// Read the body of `callee`, and answer whether it writes more than was
    /// known.
    fn walk(&mut self, callee: Callee<'a>) -> bool {
        let sem = self.sem;
        let written = callee.body().and_then(|body| {
            let mut walk = Walk {
                own: IndexSet::default(),
                writes: self,
            };
            handed_back(sem, &mut walk, Written::default(), body)
        });
        let places = Rc::new(written.unwrap_or_default().0);
        let solving = &mut self.solving[&callee.id()];
        solving.walked = Walked::Once;
        let more = solving.places != places;
        solving.places = places;
        more
    }

    /// Make what is known of each callee being solved final. Where one called
    /// another before that one was known, read all again until none writes more.
    fn settle(&mut self) {
        while std::mem::take(&mut self.recursive) {
            let callees: Vec<_> = self.solving.values().map(|s| s.callee).collect();
            for callee in callees {
                self.recursive |= self.walk(callee);
            }
        }
        let solved = std::mem::take(&mut self.solving);
        self.of
            .extend(solved.into_iter().map(|(id, solving)| (id, solving.places)));
    }
}

/// A callee whose writes may yet turn out to be more.
struct Solving<'a> {
    callee: Callee<'a>,
    places: Rc<IndexSet<Place>>,
    walked: Walked,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Walked {
    /// Its body is being read for the first time.
    Under,
    Once,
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

/// The places every path reaching a point has written.
#[derive(Clone, Default, PartialEq)]
struct Written(IndexSet<Place>);

impl Fact for Written {
    fn join(mut self, other: Self) -> Self {
        self.0.retain(|place| other.0.contains(place));
        self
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
            && place.fields.len() <= DEEPEST
            && !self.own.contains(&place.root)
        {
            at.0.insert(place);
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
        for place in self.writes.written(call) {
            self.write(place, at);
        }
    }

    fn bind(&mut self, pattern: &'a Pattern, value: Option<&'a Expr>) {
        self.own.extend(bindings(pattern));
        self.writes.bind(pattern, value);
    }
}
