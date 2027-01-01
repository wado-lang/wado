//! What a variable may be used for while a place in it is lent. A lend copies
//! nothing, so while one by `&mut` lasts, nothing else uses the place, a part
//! of it or what holds it, and while one by `&` lasts, nothing writes one of
//! them. A variable is reached by its name alone, so the source decides.
//! What a `Shared` or a `global` holds is reached from anywhere, and only a
//! write that certainly reaches what is lent is judged. See
//! `docs/wep-2026-12-22-second-class-references.md`.

mod certain_writes;
mod place;

use self::certain_writes::CertainWrites;
use self::place::{Named, Place, named};
use crate::ast::{
    AstId, AstVisitor, Block, ClosureExpr, Condition, ConditionElement, Expr, IfExpr, MatchExpr,
    Pattern, SelfKind, Stmt, UnaryOp, walk_expr, walk_pattern, walk_stmt,
};
use crate::compiler_host::{Code, Diagnostic, DiagnosticSpan, Severity};
use crate::hashmap::{IndexMap, IndexSet};
use crate::intrinsic::Intrinsic;
use crate::module_source::ModuleSource;
use crate::name::RefKind;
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

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Access {
    /// A read, or a lend by `&`.
    Read,
    /// A lend by `&mut`, which may write or not.
    LendMut,
    /// A write, or a move.
    Write,
}

impl Access {
    /// Whether the place is the user's alone meanwhile.
    fn is_exclusive(self) -> bool {
        match self {
            Access::Read => false,
            Access::LendMut | Access::Write => true,
        }
    }

    fn lend(self) -> &'static str {
        match self {
            Access::Read => "&",
            Access::LendMut => "&mut ",
            Access::Write => unreachable!("a write lends nothing"),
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
    /// Whether the source alone refuses the two at once. What is reached from
    /// anywhere takes a write that certainly reaches it, and whether a lend by
    /// `&mut` makes one is the callee's to say.
    fn conflicts(&self, other: &Self, sem: &Semantics) -> bool {
        let accesses = [self.access, other.access];
        if self.place.is_reached_anywhere(sem) {
            accesses.contains(&Access::Write) && self.place.certainly_overlaps(&other.place)
        } else {
            accesses.iter().any(|access| access.is_exclusive()) && self.place.overlaps(&other.place)
        }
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
    /// it is a part of. Which part a projection lends, if any, the source does
    /// not say, so none of what is reached from anywhere is among them.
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
            .filter(|lent| !lent.place.is_reached_anywhere(self.sem))
            .collect()
    }

    /// What the call `expr` holds while it runs.
    fn operands(&self, expr: &'a Expr) -> Vec<Operand<'a>> {
        let mut out = Vec::new();
        let args = match expr {
            Expr::Call(call) => {
                self.closure_operands(&call.callee, &mut out);
                &call.args
            }
            Expr::StaticMethodCall(call) => &call.args,
            Expr::MethodCall(call) => {
                match self.receiver_access(call.id) {
                    Some(access) if lend(&call.receiver).is_none() => {
                        out.push(Operand {
                            held: Held::Lent,
                            uses: self.lent(&call.receiver, access),
                        });
                    }
                    _ => self.operand(&call.receiver, &mut out),
                }
                &call.args
            }
            _ => return out,
        };
        for arg in args {
            self.operand(arg, &mut out);
        }
        out
    }

    fn operand(&self, arg: &'a Expr, out: &mut Vec<Operand<'a>>) {
        if let Some((access, named)) = lend(arg) {
            out.push(Operand {
                held: Held::Lent,
                uses: self.lent(named, access),
            });
        } else if let Some(given) = moved(arg)
            && let Some(Named::Variable(place)) = named(self.sem, given)
            && !place.element
        {
            let used = Use {
                place,
                access: Access::Write,
                named: given,
            };
            out.push(Operand {
                held: Held::Moved,
                uses: vec![used],
            });
        }
        self.closure_operands(arg, out);
    }

    fn closure_operands(&self, arg: &'a Expr, out: &mut Vec<Operand<'a>>) {
        out.push(Operand {
            held: Held::Closure,
            uses: self.closure_uses(arg).to_vec(),
        });
    }

    /// What calling or lending the closure `expr` is, or names, uses.
    fn closure_uses(&self, expr: &Expr) -> &[Use<'a>] {
        let expr = lend(expr).map_or(expr, |(_, named)| named);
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

    /// How the method call at `id` is lent its receiver, or `None` where it
    /// takes the value.
    fn receiver_access(&self, id: AstId) -> Option<Access> {
        if self.sem.method_call_takes_mut_receiver(id) {
            return Some(Access::LendMut);
        }
        self.sem
            .method_dispatches_at(id)
            .any(|dispatch| dispatch.self_kind == SelfKind::Ref)
            .then_some(Access::Read)
    }

    /// `expr`, a place, used by `access`, and what evaluating it reads.
    fn use_place(&mut self, expr: &'a Expr, access: Access) {
        if (!self.lasting.is_empty() || !self.closures.is_empty() || !self.guarded.is_empty())
            && let Some(named) = named(self.sem, expr)
        {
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
        self.evaluate(expr);
    }

    /// What `named` evaluates on the way to the place it names.
    fn evaluate(&mut self, named: &'a Expr) {
        match named {
            Expr::Ident(_) => {}
            Expr::FieldAccess(access) => self.evaluate(&access.expr),
            Expr::Index(index) => {
                self.evaluate(&index.expr);
                self.visit_expr(&index.index);
            }
            _ => self.visit_expr(named),
        }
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
        if used.access.is_exclusive() && self.guarded.contains(&used.place.root) {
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
            (!anywhere || lasting.depth == depth) && lasting.lent.conflicts(used, self.sem)
        });
        if let Some(Lasting { lent, until, .. }) = found {
            let done = match used.access {
                Access::Read => "used",
                Access::LendMut | Access::Write => "written",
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
        if matches!(
            lend(expr).map_or(expr, |(_, named)| named),
            Expr::Closure(_)
        ) {
            return;
        }
        for used in self.closure_uses(expr).to_vec() {
            self.used(&used, span);
        }
    }

    /// The call `expr`, its operands evaluated: no two of what it holds while
    /// it runs may conflict.
    fn call(&mut self, expr: &'a Expr) {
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

    /// What the call `expr` of `operands` certainly writes is lent neither to
    /// it, save by the lend it writes through, nor by what encloses it.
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
            (written.iter()).any(|written| {
                written.through != Some(lent.named.id())
                    && written.place.certainly_overlaps(&lent.place)
            })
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

    fn argument(&mut self, arg: &'a Expr) {
        self.visit_expr(arg);
        if lend(arg).is_some() {
            self.use_closure(arg, arg.span());
        }
    }

    /// Hold what `lent` lends, a scrutinee, an iterable or a handler, from
    /// here on.
    fn hold(&mut self, lent: &'a Expr, until: Until) {
        if let Some((access, named)) = lend(lent) {
            let uses = self.lent(named, access);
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

    /// Hold what the arm of `pattern` is lent of `scrutinee`: nothing where the
    /// pattern binds nothing.
    fn hold_arm(&mut self, scrutinee: &'a Expr, pattern: &Pattern) {
        if !bindings(pattern).is_empty() {
            self.hold(scrutinee, Until::ArmEnds);
        }
    }

    /// `body`, which runs where `condition` holds, and a `for`'s `update` after
    /// it, both within the arms the condition's `let`s open.
    fn conditional(
        &mut self,
        condition: Option<&'a Condition>,
        body: &'a Block,
        update: Option<&'a Expr>,
        else_block: Option<&'a Block>,
    ) {
        let lasting = self.lasting.len();
        match condition {
            None => {}
            Some(Condition::Expr(expr)) => self.visit_expr(expr),
            Some(Condition::LetChain { elements, .. }) => {
                for element in elements {
                    match element {
                        ConditionElement::Let { pattern, expr, .. } => {
                            self.visit_expr(expr);
                            self.visit_pattern(pattern);
                            self.hold_arm(expr, pattern);
                        }
                        ConditionElement::Expr(expr) => self.visit_expr(expr),
                    }
                }
            }
        }
        self.visit_block(body);
        if let Some(update) = update {
            self.visit_expr(update);
        }
        self.lasting.truncate(lasting);
        if let Some(else_block) = else_block {
            self.visit_block(else_block);
        }
    }

    fn if_expr(&mut self, e: &'a IfExpr) {
        self.conditional(
            Some(&e.condition),
            &e.then_block,
            None,
            e.else_block.as_ref(),
        );
    }

    /// One arm over `scrutinee`, already walked: a `match` arm, or the one
    /// arm of `matches`, which has no body.
    fn arm(
        &mut self,
        scrutinee: &'a Expr,
        pattern: &'a Pattern,
        guard: Option<&'a Expr>,
        body: Option<&'a Expr>,
    ) {
        self.visit_pattern(pattern);
        let lasting = self.lasting.len();
        self.hold_arm(scrutinee, pattern);
        if let Some(guard) = guard {
            // A guard may nest in an enclosing arm's guard, whose bindings
            // stay guarded inside it.
            let enclosing = self.guarded.len();
            if matches!(lend(scrutinee), Some((Access::LendMut, _))) {
                self.guarded.extend(bindings(pattern));
            }
            self.visit_expr(guard);
            self.guarded.truncate(enclosing);
        }
        if let Some(body) = body {
            self.visit_expr(body);
        }
        self.lasting.truncate(lasting);
    }

    fn closure(&mut self, closure: &'a ClosureExpr) {
        self.closures.push(Frame {
            own: closure.params.iter().map(|param| param.id).collect(),
            outer: Vec::new(),
        });
        self.visit_expr(&closure.body);
        let frame = self.closures.pop().expect("pushed above");
        let written: IndexSet<AstId> = (frame.outer.iter())
            .filter(|used| used.access.is_exclusive())
            .map(|used| used.place.root)
            .collect();
        // What it only reads, it copied where it is written.
        let mut uses = frame.outer;
        uses.retain(|used| written.contains(&used.place.root));
        // What it writes, it is lent by `&mut`.
        for used in &mut uses {
            if used.access.is_exclusive() {
                used.access = Access::LendMut;
            }
        }
        let mut seen = IndexSet::<(Place, Access)>::default();
        uses.retain(|used| seen.insert((used.place.clone(), used.access)));
        if !uses.is_empty() {
            self.lent_to_closures.insert(closure.id, uses);
        }
    }
}

/// The place `expr` lends, and how.
fn lend(expr: &Expr) -> Option<(Access, &Expr)> {
    let (kind, place) = source_place::lent(expr)?;
    let access = match kind {
        RefKind::ImmutableReference => Access::Read,
        RefKind::Mut => Access::LendMut,
    };
    Some((access, place))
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
    fn visit_pattern(&mut self, pattern: &'a Pattern) {
        if let Some(closure) = self.closures.last_mut() {
            closure.own.extend(bindings(pattern));
        }
    }

    fn visit_stmt(&mut self, stmt: &'a Stmt) {
        match stmt {
            Stmt::If(e) => self.if_expr(e),
            Stmt::While(s) => self.conditional(Some(&s.condition), &s.body, None, None),
            Stmt::For(s) => {
                if let Some(init) = &s.init {
                    self.visit_stmt(init);
                }
                self.conditional(s.condition.as_ref(), &s.body, s.update.as_ref(), None);
            }
            Stmt::ForOf(s) => {
                self.visit_expr(&s.iterable);
                self.visit_pattern(&s.binding);
                let lasting = self.lasting.len();
                if self.sem.loops_over_walk(s.id) {
                    self.hold_walk(s.iterable.past_vouched());
                } else {
                    self.hold(&s.iterable, Until::LoopEnds);
                }
                self.visit_block(&s.body);
                self.lasting.truncate(lasting);
            }
            _ => {
                walk_stmt(self, stmt);
                if let Stmt::Let(s) = stmt
                    && let Some(Expr::Closure(closure)) = &s.value
                    && let [variable] = bindings(&s.pattern)[..]
                {
                    self.bound_closures.insert(variable, closure.id);
                }
            }
        }
    }

    fn visit_match_expr(&mut self, m: &'a MatchExpr) {
        self.visit_expr(&m.expr);
        for arm in &m.arms {
            self.arm(&m.expr, &arm.pattern, arm.guard.as_ref(), Some(&arm.body));
        }
    }

    fn visit_expr(&mut self, expr: &'a Expr) {
        match expr {
            Expr::Ident(_) | Expr::FieldAccess(_) | Expr::Index(_) => {
                self.use_place(expr, Access::Read);
            }
            Expr::Unary(unary) if matches!(unary.op, UnaryOp::Ref) => {
                self.use_place(&unary.expr, Access::Read);
            }
            Expr::Unary(unary) if matches!(unary.op, UnaryOp::MutRef) => {
                self.use_place(&unary.expr, Access::LendMut);
            }
            Expr::Unary(unary) if matches!(unary.op, UnaryOp::Move) => {
                self.use_place(&unary.expr, Access::Write);
            }
            Expr::If(e) => self.if_expr(e),
            Expr::Matches(m) => {
                self.visit_expr(&m.expr);
                self.arm(&m.expr, &m.pattern, m.guard.as_ref(), None);
            }
            Expr::Closure(closure) => self.closure(closure),
            Expr::Assign(assign) => {
                self.visit_expr(&assign.value);
                for target in expr.assigned_places() {
                    self.use_place(target, Access::Write);
                }
            }
            Expr::CompoundAssign(assign) => {
                self.visit_expr(&assign.value);
                for target in expr.assigned_places() {
                    self.use_place(target, Access::Write);
                }
            }
            Expr::Call(call) => {
                self.visit_expr(&call.callee);
                for arg in &call.args {
                    self.argument(arg);
                }
                self.use_closure(&call.callee, call.span);
                // These two copy as if through a buffer, so one array may be both.
                let buffered = call.calls_builtin(Intrinsic::ArrayCopy)
                    || call.calls_builtin(Intrinsic::ArrayMove);
                if !buffered {
                    self.call(expr);
                }
            }
            Expr::StaticMethodCall(call) => {
                for arg in &call.args {
                    self.argument(arg);
                }
                self.call(expr);
            }
            Expr::MethodCall(call) => {
                match self.receiver_access(call.id) {
                    Some(access) if lend(&call.receiver).is_none() => {
                        self.use_place(&call.receiver, access);
                    }
                    _ => self.visit_expr(&call.receiver),
                }
                for arg in &call.args {
                    self.argument(arg);
                }
                self.call(expr);
            }
            Expr::TupleComprehension(c) => {
                self.visit_expr(&c.iterable);
                self.visit_pattern(&c.binding);
                let lasting = self.lasting.len();
                self.hold(&c.iterable, Until::LoopEnds);
                self.visit_expr(&c.body);
                self.lasting.truncate(lasting);
            }
            Expr::WithHandler(w) => {
                let lasting = self.lasting.len();
                for binding in &w.handlers {
                    self.visit_expr(&binding.handler);
                }
                for binding in &w.handlers {
                    self.hold(&binding.handler, Until::HandlerLeaves);
                }
                self.visit_block(&w.body);
                self.lasting.truncate(lasting);
            }
            _ => walk_expr(self, expr),
        }
    }
}
