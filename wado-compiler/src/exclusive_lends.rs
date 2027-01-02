//! What a variable may be used for while a place in it is lent. A lend copies
//! nothing, so while one by `&mut` lasts, nothing else uses the place, a part
//! of it or what holds it, and while one by `&` lasts, nothing writes one of
//! them. A variable is reached by its name alone, so the source decides.
//! What a `Shared` or a `global` holds is reached from anywhere, and only a
//! write that certainly reaches what is lent is judged. See
//! `docs/wep-2026-12-22-second-class-references.md`.

mod certain_writes;
mod evaluation;
mod place;

use self::certain_writes::CertainWrites;
use self::evaluation::{Access, Given, Hold, Rest, Run, arguments};
use self::place::{Named, Place, named};
use crate::ast::{
    AstId, AstVisitor, Block, ClosureExpr, Expr, Item, Pattern, UnaryOp, walk_pattern,
};
use crate::compiler_host::{Code, Diagnostic, DiagnosticSpan, Severity};
use crate::hashmap::{IndexMap, IndexSet};
use crate::intrinsic::Intrinsic;
use crate::module_source::ModuleSource;
use crate::semantics::Semantics;
use crate::source_place;
use crate::token::Span;
use crate::unparse::unparse_expr_source;

pub(crate) fn exclusive_lend_diagnostics(sem: &Semantics) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    let mut writes = CertainWrites::new(sem);
    for (src, module) in sem.judged_modules() {
        let mut checker = Checker {
            sem,
            src,
            writes: &mut writes,
            lasting: Vec::new(),
            guarded: Vec::new(),
            closures: Vec::new(),
            lent_to_closures: IndexMap::default(),
            bound_closures: IndexMap::default(),
            out: &mut out,
        };
        for item in &module.items {
            checker.visit_item(item);
        }
    }
    out
}

impl Access {
    fn lend(self) -> &'static str {
        match self {
            Access::Read => "&",
            Access::Write => "&mut ",
        }
    }
}

/// A place in use, as `named` spells it.
#[derive(Clone)]
struct Use<'a> {
    place: Place,
    access: Access,
    named: &'a Expr,
}

impl Use<'_> {
    /// Whether the two may not start at once.
    fn conflicts(&self, other: &Self, sem: &Semantics) -> bool {
        [self.access, other.access].contains(&Access::Write)
            && if self.place.is_reached_anywhere(sem) {
                self.place.certainly_overlaps(&other.place)
            } else {
                self.place.overlaps(&other.place)
            }
    }

    /// Whether this may not start while `lent` lasts. A read of what is reached
    /// from anywhere may, since it writes nothing that is lent.
    fn breaks(&self, lent: &Self, sem: &Semantics) -> bool {
        let harmless = self.access == Access::Read && self.place.is_reached_anywhere(sem);
        !harmless && self.conflicts(lent, sem)
    }

    fn spelled(&self) -> String {
        unparse_expr_source(self.named)
    }
}

/// What a lend lasts for, past the expression that writes it.
#[derive(Clone, Copy)]
enum Until {
    ArmEnds,
    LoopEnds,
    HandlerLeaves,
}

impl Until {
    fn described(self) -> &'static str {
        match self {
            Until::ArmEnds => "until the arm ends",
            Until::LoopEnds => "until the loop ends",
            Until::HandlerLeaves => "while the handler is installed",
        }
    }
}

/// A lend that lasts past the expression that writes it.
struct Lasting<'a> {
    lent: Use<'a>,
    until: Until,
    /// How many closure bodies enclose what wrote it.
    depth: usize,
}

/// How an operand of a call comes to use a place while the call runs.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Held {
    Lent,
    /// It is a closure, lent the place.
    Closure,
    Moved,
}

impl Held {
    fn described(self, used: &Use<'_>) -> String {
        let spelled = used.spelled();
        match self {
            Held::Lent => format!("`{}{spelled}`", used.access.lend()),
            Held::Closure => format!("a closure lent `{spelled}`"),
            Held::Moved => format!("`move {spelled}`"),
        }
    }
}

/// What one operand of a call uses while the call runs. Its own uses do not
/// conflict: a closure's follow one another, and a projection's were judged at
/// its own call.
struct Operand<'a> {
    held: Held,
    uses: Vec<Use<'a>>,
}

impl<'a> Operand<'a> {
    /// The use of `other` that one of this operand's conflicts with, and that
    /// one.
    fn conflict<'o>(
        &'o self,
        other: &'o Self,
        sem: &Semantics,
    ) -> Option<(&'o Use<'a>, &'o Use<'a>)> {
        if self.held == Held::Moved && other.held == Held::Moved {
            return None;
        }
        self.uses.iter().find_map(|used| {
            let against = (other.uses.iter()).find(|against| used.conflicts(against, sem))?;
            Some((against, used))
        })
    }
}

/// A closure whose body encloses the walk.
#[derive(Default)]
struct Frame<'a> {
    /// The variables the closure declares.
    own: IndexSet<AstId>,
    /// What its body uses of the variables around it.
    outer: Vec<Use<'a>>,
}

struct Checker<'w, 'a> {
    sem: &'a Semantics,
    src: &'a ModuleSource,
    writes: &'w mut CertainWrites<'a>,
    lasting: Vec<Lasting<'a>>,
    /// The variables bound by each arm whose guard encloses the walk, where
    /// the arm is lent what it matches by `&mut`.
    guarded: Vec<AstId>,
    closures: Vec<Frame<'a>>,
    /// By closure literal, the uses it makes of the variables it is lent.
    lent_to_closures: IndexMap<AstId, Vec<Use<'a>>>,
    /// The literal each variable holding a closure was bound to.
    bound_closures: IndexMap<AstId, AstId>,
    out: &'w mut Vec<Diagnostic>,
}

impl<'a> Checker<'_, 'a> {
    fn error(&mut self, message: String, span: Span) {
        self.out.push(Diagnostic {
            severity: Severity::Error,
            code: Code::LentPlaceUse,
            message,
            span: Some(DiagnosticSpan::from_span(
                &span,
                Some(self.src.source_path().as_str()),
            )),
        });
    }

    /// The places `expr` is lent from: its own, or those lent to the projection
    /// it is a part of.
    fn lent(&self, expr: &'a Expr, access: Access) -> Vec<Use<'a>> {
        if let Some(named) = named(self.sem, expr) {
            let place = match named {
                Named::Variable(place) => Some(place),
                Named::Held { held, .. } => held,
            };
            let lent = place.map(|place| Use {
                place,
                access,
                named: expr,
            });
            return lent.into_iter().collect();
        }
        let call = source_place::innermost(expr);
        if self.sem.lends(call).is_none() {
            return Vec::new();
        }
        self.operands(call)
            .into_iter()
            .filter(|operand| operand.held == Held::Lent)
            .flat_map(|operand| operand.uses)
            .collect()
    }

    /// What the call `expr` holds while it runs.
    fn operands(&self, expr: &'a Expr) -> Vec<Operand<'a>> {
        let mut out = Vec::new();
        if let Expr::Call(call) = expr {
            out.push(self.closure_operand(&call.callee));
        }
        for given in arguments(self.sem, expr) {
            if let Some(access) = given.lent {
                out.push(Operand {
                    held: Held::Lent,
                    uses: self.lent(given.expr, access),
                });
            } else if let Some(from) = moved(given.expr)
                && let Some(Named::Variable(place)) = named(self.sem, from)
                && !place.element
            {
                let used = Use {
                    place,
                    access: Access::Write,
                    named: from,
                };
                out.push(Operand {
                    held: Held::Moved,
                    uses: vec![used],
                });
            }
            out.push(self.closure_operand(given.expr));
        }
        out
    }

    fn closure_operand(&self, expr: &Expr) -> Operand<'a> {
        Operand {
            held: Held::Closure,
            uses: self.closure_uses(expr).to_vec(),
        }
    }

    /// What calling or lending the closure `expr` is, or names, uses.
    fn closure_uses(&self, expr: &Expr) -> &[Use<'a>] {
        let literal = match moved(expr).unwrap_or(expr) {
            Expr::Closure(closure) => Some(closure.id),
            Expr::Ident(ident) => self
                .sem
                .referenced_symbol(ident.name_id())
                .and_then(|variable| self.bound_closures.get(&variable).copied()),
            _ => None,
        };
        literal
            .and_then(|id| self.lent_to_closures.get(&id))
            .map_or(&[], Vec::as_slice)
    }

    fn used(&mut self, used: &Use<'a>, span: Span) {
        // A closure is lent neither a `global` nor what a cell holds. It names
        // the one for itself, and copies the cell.
        let anywhere = used.place.is_reached_anywhere(self.sem);
        if !anywhere {
            for closure in self.closures.iter_mut().rev() {
                if closure.own.contains(&used.place.root) {
                    break;
                }
                closure.outer.push(used.clone());
            }
        }
        if used.access == Access::Write && self.guarded.contains(&used.place.root) {
            let message = format!(
                "`{}` is written in a guard, which only tests the arm; write it in the arm's body",
                used.spelled()
            );
            self.error(message, span);
            return;
        }
        // A closure that may be kept may run once the lend has ended.
        let depth = self.closures.len();
        let found = (self.lasting.iter().rev()).find(|lasting| {
            (!anywhere || lasting.depth == depth) && used.breaks(&lasting.lent, self.sem)
        });
        if let Some(Lasting { lent, until, .. }) = found {
            let done = match used.access {
                Access::Read => "used",
                Access::Write => "written",
            };
            let message = format!(
                "`{}` is {done} while `{}{}` is lent, {}",
                used.spelled(),
                lent.access.lend(),
                lent.spelled(),
                until.described()
            );
            self.error(message, span);
        }
    }

    /// The closure `expr` is, or names, called or lent at `span`.
    fn use_closure(&mut self, expr: &'a Expr, span: Span) {
        // A literal's body was judged where it is written.
        if matches!(expr, Expr::Closure(_)) {
            return;
        }
        for used in self.closure_uses(expr).to_vec() {
            self.used(&used, span);
        }
    }

    /// No two of what the call `expr` holds while it runs may conflict.
    fn apart(&mut self, expr: &'a Expr) {
        let operands = self.operands(expr);
        for (i, operand) in operands.iter().enumerate() {
            let conflict = operands[..i].iter().find_map(|other| {
                let (against, used) = operand.conflict(other, self.sem)?;
                Some((other.held.described(against), used))
            });
            if let Some((other, used)) = conflict {
                let message = format!(
                    "{other} and {} are of one place, and this call holds both at once",
                    operand.held.described(used)
                );
                self.error(message, used.named.span());
                return;
            }
        }
        self.callee(expr, &operands);
    }

    /// What the call `expr` of `operands` certainly writes by a route of the
    /// callee's own is lent neither to it nor by what encloses it.
    fn callee(&mut self, expr: &'a Expr, operands: &[Operand<'a>]) {
        let depth = self.closures.len();
        let to_call = (operands.iter())
            .filter(|operand| operand.held == Held::Lent)
            .flat_map(|operand| &operand.uses)
            .map(|lent| (lent, None));
        let around = (self.lasting.iter())
            .filter(|lasting| lasting.depth == depth)
            .map(|lasting| (&lasting.lent, Some(lasting.until)));
        let mut lends = (to_call.chain(around))
            .filter(|(lent, _)| lent.place.is_reached_anywhere(self.sem))
            .peekable();
        if lends.peek().is_none() {
            return;
        }
        let written = self.writes.written(expr);
        let found = lends.find(|(lent, _)| {
            (written.iter()).any(|written| written.certainly_overlaps(&lent.place))
        });
        let Some((lent, until)) = found else {
            return;
        };
        let lend = format!("{}{}", lent.access.lend(), lent.spelled());
        let message = match until {
            None => format!("this call is lent `{lend}`, and writes there by another route"),
            Some(until) => format!(
                "this call writes what `{lend}` lends, {}",
                until.described()
            ),
        };
        self.error(message, expr.span());
    }

    /// Hold what `written`, a scrutinee, an iterable or a handler, lends from
    /// here on.
    fn hold_lent(&mut self, written: &'a Expr, until: Until) {
        let given = Given::of(written);
        if let Some(access) = given.lent {
            let uses = self.lent(given.expr, access);
            self.hold_uses(uses, until);
        }
    }

    fn hold_uses(&mut self, uses: Vec<Use<'a>>, until: Until) {
        let depth = self.closures.len();
        self.lasting
            .extend((uses.into_iter()).map(|lent| Lasting { lent, until, depth }));
    }

    /// Hold what `call`, of a walk, is lent, a closure's variables among it: the
    /// walk runs until the loop ends.
    fn hold_walk(&mut self, call: &'a Expr) {
        for operand in self.operands(call) {
            match operand.held {
                Held::Lent | Held::Closure => self.hold_uses(operand.uses, Until::LoopEnds),
                // The walk has the value, and the variable is free.
                Held::Moved => {}
            }
        }
    }

}

impl<'a> Run<'a> for Checker<'_, 'a> {
    fn sem(&self) -> &'a Semantics {
        self.sem
    }

    fn place(&mut self, expr: &'a Expr, access: Access) {
        if self.lasting.is_empty() && self.closures.is_empty() && self.guarded.is_empty() {
            return;
        }
        let Some(named) = named(self.sem, expr) else {
            return;
        };
        let mut used = |place, access| {
            let used = Use {
                place,
                access,
                named: expr,
            };
            self.used(&used, expr.span());
        };
        match named {
            Named::Variable(place) => used(place, access),
            Named::Held { holder, held } => {
                // A write into a cell reads the variable that names it.
                used(holder, Access::Read);
                if let Some(held) = held {
                    used(held, access);
                }
            }
        }
    }

    fn call(&mut self, call: &'a Expr) {
        for given in arguments(self.sem, call) {
            if given.lent.is_some() {
                self.use_closure(given.expr, given.expr.span());
            }
        }
        if let Expr::Call(called) = call {
            self.use_closure(&called.callee, called.span);
            // These two copy as if through a buffer, so one array may be both.
            if called.calls_builtin(Intrinsic::ArrayCopy)
                || called.calls_builtin(Intrinsic::ArrayMove)
            {
                return;
            }
        }
        self.apart(call);
    }

    fn hold(&mut self, hold: Hold<'a>, rest: Rest<'_, Self>) {
        let enclosing = self.lasting.len();
        match hold {
            Hold::Arm { scrutinee, pattern } => {
                if !bindings(pattern).is_empty() {
                    self.hold_lent(scrutinee, Until::ArmEnds);
                }
            }
            Hold::Loop(s) if self.sem.loops_over_walk(s.id) => {
                self.hold_walk(s.iterable.past_vouched());
            }
            Hold::Loop(s) => self.hold_lent(&s.iterable, Until::LoopEnds),
            Hold::Comprehension { iterable } => self.hold_lent(iterable, Until::LoopEnds),
            Hold::Handlers(handlers) => {
                for binding in handlers {
                    self.hold_lent(&binding.handler, Until::HandlerLeaves);
                }
            }
        }
        rest(self);
        self.lasting.truncate(enclosing);
    }

    fn guard(&mut self, scrutinee: &'a Expr, pattern: &'a Pattern, rest: Rest<'_, Self>) {
        // A guard may nest in an enclosing arm's guard, whose bindings stay
        // guarded inside it.
        let enclosing = self.guarded.len();
        if Given::of(scrutinee).lent == Some(Access::Write) {
            self.guarded.extend(bindings(pattern));
        }
        rest(self);
        self.guarded.truncate(enclosing);
    }

    fn bind(&mut self, pattern: &'a Pattern, value: Option<&'a Expr>) {
        let bound = bindings(pattern);
        if let (Some(Expr::Closure(closure)), &[variable]) = (value, &bound[..]) {
            self.bound_closures.insert(variable, closure.id);
        }
        if let Some(closure) = self.closures.last_mut() {
            closure.own.extend(bound);
        }
    }

    fn item(&mut self, item: &'a Item) {
        self.visit_item(item);
    }

    fn closure(&mut self, closure: &'a ClosureExpr) {
        self.closures.push(Frame {
            own: closure.params.iter().map(|param| param.id).collect(),
            outer: Vec::new(),
        });
        evaluation::value(self, &closure.body);
        let frame = self.closures.pop().expect("pushed above");
        let written: IndexSet<AstId> = (frame.outer.iter())
            .filter(|used| used.access == Access::Write)
            .map(|used| used.place.root)
            .collect();
        // What it only reads, it copied where it is written.
        let mut uses = frame.outer;
        uses.retain(|used| written.contains(&used.place.root));
        let mut seen = IndexSet::<(Place, Access)>::default();
        uses.retain(|used| seen.insert((used.place.clone(), used.access)));
        if !uses.is_empty() {
            self.lent_to_closures.insert(closure.id, uses);
        }
    }
}

/// The place `expr` moves out of.
fn moved(expr: &Expr) -> Option<&Expr> {
    match expr {
        Expr::Unary(unary) if unary.op == UnaryOp::Move => Some(&unary.expr),
        _ => None,
    }
}

/// The variables `pattern` binds.
fn bindings(pattern: &Pattern) -> Vec<AstId> {
    struct Bindings(Vec<AstId>);
    impl AstVisitor<'_> for Bindings {
        fn visit_pattern(&mut self, pat: &Pattern) {
            if let Pattern::Ident { id, .. } | Pattern::MutIdent { id, .. } = pat {
                self.0.push(*id);
            }
            walk_pattern(self, pat);
        }
    }
    let mut found = Bindings(Vec::new());
    found.visit_pattern(pattern);
    found.0
}

impl<'a> AstVisitor<'a> for Checker<'_, 'a> {
    fn visit_block(&mut self, block: &'a Block) {
        evaluation::block(self, block);
    }

    fn visit_expr(&mut self, expr: &'a Expr) {
        evaluation::value(self, expr);
    }
}
