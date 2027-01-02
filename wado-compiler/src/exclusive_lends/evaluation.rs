//! The order a body runs in: what each construct evaluates, when the lends it
//! takes start, how long they last, and what may not run. Every judgment about
//! lends walks a body through here, as a [`Run`].
//!
//! A `&` or `&mut` starts nothing where it is evaluated. The construct it is
//! written for starts its lends together, once it has evaluated all it is given
//! ([`start_lends`]). What leaves the function before that leaves every one of
//! them out.

use crate::ast::{
    AssignTarget, Block, ClosureExpr, Condition, ConditionElement, EffectHandlerBinding, Expr,
    ForOfStmt, IfExpr, Item, LiteralMember, MatchExpr, Pattern, ReturnKeyword, SelfKind, Stmt,
    UnaryOp,
};
use crate::name::RefKind;
use crate::semantics::Semantics;
use crate::source_place;
use crate::type_table::TypeTable;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Access {
    /// A read, or a lend by `&`.
    Read,
    /// A write, a move, or a lend by `&mut`, which counts as a write there and
    /// then.
    Write,
}

/// What a construct is given: an argument, a scrutinee, an iterable, a handler.
#[derive(Clone, Copy)]
pub(super) struct Given<'a> {
    /// The place lent, or the expression whose value is taken.
    pub(super) expr: &'a Expr,
    /// How the place is lent, or `None` where the value is taken.
    pub(super) lent: Option<Access>,
}

impl<'a> Given<'a> {
    pub(super) fn of(written: &'a Expr) -> Self {
        match source_place::lent(written) {
            Some((kind, place)) => Self {
                expr: place,
                lent: Some(match kind {
                    RefKind::ImmutableReference => Access::Read,
                    RefKind::Mut => Access::Write,
                }),
            },
            None => Self {
                expr: written,
                lent: None,
            },
        }
    }

    /// The receiver of the method call `call`, lent without a marker where the
    /// method takes it so.
    fn receiver(sem: &Semantics, call: &Expr, receiver: &'a Expr) -> Self {
        let marked = Self::of(receiver);
        if marked.lent.is_some() {
            return marked;
        }
        let lent = if sem.method_call_takes_mut_receiver(call.id()) {
            Some(Access::Write)
        } else {
            sem.method_dispatches_at(call.id())
                .any(|dispatch| dispatch.self_kind == SelfKind::Ref)
                .then_some(Access::Read)
        };
        Self { lent, ..marked }
    }
}

/// What `call` gives each parameter of its callee, the receiver first; nothing
/// where it is no call.
pub(super) fn arguments<'a>(sem: &Semantics, call: &'a Expr) -> Vec<Given<'a>> {
    let (receiver, args) = match call {
        Expr::Call(e) => (None, &e.args),
        Expr::StaticMethodCall(e) => (None, &e.args),
        Expr::MethodCall(e) => (Some(Given::receiver(sem, call, &e.receiver)), &e.args),
        _ => return Vec::new(),
    };
    (receiver.into_iter())
        .chain(args.iter().map(Given::of))
        .collect()
}

/// A construct that holds what it is lent while something else runs.
#[derive(Clone, Copy)]
pub(super) enum Hold<'a> {
    Arm {
        scrutinee: &'a Expr,
        pattern: &'a Pattern,
    },
    Loop(&'a ForOfStmt),
    Comprehension {
        iterable: &'a Expr,
    },
    Handlers(&'a [EffectHandlerBinding]),
}

/// What runs next, handed to a [`Run`] to run within what surrounds it.
pub(super) type Rest<'r, R> = &'r mut dyn FnMut(&mut R);

/// What walks a body in the order it runs.
pub(super) trait Run<'a>: Sized {
    fn sem(&self) -> &'a Semantics;

    /// `expr`, whose operands are evaluated, is read, written or moved out of,
    /// or a lend of it starts. It may name no place.
    fn place(&mut self, expr: &'a Expr, access: Access);

    /// `call` runs, its lends started.
    fn call(&mut self, call: &'a Expr);

    /// `closure` is made. Its body runs where it is called.
    fn closure(&mut self, closure: &'a ClosureExpr);

    /// `rest` may not run.
    fn branch(&mut self, rest: Rest<'_, Self>) {
        rest(self);
    }

    /// Control may leave the function here, or a labeled block in it.
    fn leave(&mut self) {}

    /// Nothing runs past here, and the function does not return.
    fn diverge(&mut self) {}

    /// `rest` runs while what `hold` is lent stays lent.
    fn hold(&mut self, _hold: Hold<'a>, rest: Rest<'_, Self>) {
        rest(self);
    }

    /// `rest` is the guard of an arm of `pattern` over `scrutinee`.
    fn guard(&mut self, _scrutinee: &'a Expr, _pattern: &'a Pattern, rest: Rest<'_, Self>) {
        rest(self);
    }

    /// `pattern` binds its variables, to `value` where a `let` gives one.
    fn bind(&mut self, _pattern: &'a Pattern, _value: Option<&'a Expr>) {}

    /// The body declares `item`.
    fn item(&mut self, _item: &'a Item) {}
}

/// Evaluate all of `given` in order, and then start the lends among it.
fn start_lends<'a, R: Run<'a>>(run: &mut R, given: &[Given<'a>]) {
    for given in given {
        match given.lent {
            Some(_) => operands(run, given.expr),
            None => value(run, given.expr),
        }
    }
    for given in given {
        if let Some(access) = given.lent {
            run.place(given.expr, access);
        }
    }
}

/// Evaluate what `place` is found by, such as a subscript, without using it.
fn operands<'a, R: Run<'a>>(run: &mut R, place: &'a Expr) {
    match place {
        Expr::Ident(_) => {}
        Expr::FieldAccess(access) => operands(run, &access.expr),
        Expr::Index(index) => {
            operands(run, &index.expr);
            value(run, &index.index);
        }
        _ => value(run, place),
    }
}

pub(super) fn block<'a, R: Run<'a>>(run: &mut R, block: &'a Block) {
    for stmt in &block.stmts {
        self::stmt(run, stmt);
    }
}

pub(super) fn stmt<'a, R: Run<'a>>(run: &mut R, stmt: &'a Stmt) {
    match stmt {
        Stmt::Let(s) => {
            if let Some(init) = &s.value {
                value(run, init);
            }
            if let Some(else_block) = &s.else_block {
                run.branch(&mut |run| block(run, else_block));
            }
            run.bind(&s.pattern, s.value.as_ref());
        }
        Stmt::Expr(s) => value(run, &s.expr),
        Stmt::Return(s) => {
            if let Some(result) = &s.value {
                match s.keyword {
                    ReturnKeyword::Yield => start_lends(run, &[Given::of(result)]),
                    ReturnKeyword::Return | ReturnKeyword::Resume => value(run, result),
                }
            }
            run.leave();
        }
        Stmt::TaskReturn(s) => {
            value(run, &s.value);
            // The caller has its result, and need not wait for the rest.
            run.leave();
        }
        Stmt::If(e) => if_expr(run, e),
        Stmt::While(s) => condition(run, &s.condition, &mut |run| block(run, &s.body)),
        Stmt::For(s) => {
            if let Some(init) = &s.init {
                self::stmt(run, init);
            }
            let turn: Rest<'_, R> = &mut |run| {
                block(run, &s.body);
                if let Some(update) = &s.update {
                    value(run, update);
                }
            };
            match &s.condition {
                Some(tested) => condition(run, tested, turn),
                None => run.branch(turn),
            }
        }
        Stmt::ForOf(s) => {
            start_lends(run, &[Given::of(&s.iterable)]);
            run.branch(&mut |run| {
                run.bind(&s.binding, None);
                run.hold(Hold::Loop(s), &mut |run| block(run, &s.body));
            });
        }
        Stmt::Loop(s) => run.branch(&mut |run| block(run, &s.body)),
        Stmt::Match(m) => match_expr(run, m),
        Stmt::Break(s) => {
            if let Some(result) = &s.value {
                value(run, result);
            }
            // An unlabeled one leaves a loop, whose body is a branch.
            if s.label.is_some() {
                run.leave();
            }
        }
        // It leaves a turn of a loop, whose body is a branch.
        Stmt::Continue(_) => {}
        Stmt::Assert(s) => {
            value(run, &s.condition);
            if let Some(message) = &s.message {
                run.branch(&mut |run| value(run, message));
            }
        }
        Stmt::LabeledBlock(s) => block(run, &s.block),
        Stmt::Item(item) => run.item(item),
        Stmt::Error(_) => {}
    }
}

/// Evaluate `expr` for its value.
pub(super) fn value<'a, R: Run<'a>>(run: &mut R, expr: &'a Expr) {
    match expr {
        Expr::Ident(_) | Expr::FieldAccess(_) | Expr::Index(_) => {
            operands(run, expr);
            run.place(expr, Access::Read);
        }
        Expr::Literal(_) | Expr::Error(_) => {}
        Expr::Binary(e) => {
            value(run, &e.left);
            if e.op.is_short_circuit() {
                run.branch(&mut |run| value(run, &e.right));
            } else {
                value(run, &e.right);
            }
        }
        Expr::Unary(e) => match e.op {
            UnaryOp::Ref | UnaryOp::MutRef => operands(run, &e.expr),
            UnaryOp::Move => {
                operands(run, &e.expr);
                run.place(&e.expr, Access::Write);
            }
            UnaryOp::Neg | UnaryOp::Not | UnaryOp::BitNot | UnaryOp::Vouched => {
                value(run, &e.expr);
            }
        },
        Expr::Assign(e) => match &e.target {
            AssignTarget::Place(place) => {
                operands(run, place);
                value(run, &e.value);
                run.place(place, Access::Write);
            }
            AssignTarget::Destructuring { places, .. } => {
                value(run, &e.value);
                for place in places {
                    operands(run, place);
                    run.place(place, Access::Write);
                }
            }
        },
        Expr::CompoundAssign(e) => {
            operands(run, &e.target);
            value(run, &e.value);
            run.place(&e.target, Access::Write);
        }
        Expr::ComparisonChain(e) => {
            value(run, &e.first);
            for comparison in &e.comparisons {
                value(run, &comparison.right);
            }
        }
        Expr::Call(e) => {
            value(run, &e.callee);
            call(run, expr);
        }
        Expr::MethodCall(_) | Expr::StaticMethodCall(_) => call(run, expr),
        Expr::Block(b) => block(run, b),
        Expr::If(e) => if_expr(run, e),
        Expr::Match(m) => match_expr(run, m),
        Expr::Matches(m) => {
            start_lends(run, &[Given::of(&m.expr)]);
            arm(run, &m.expr, &m.pattern, m.guard.as_ref(), None);
        }
        Expr::Closure(closure) => run.closure(closure),
        Expr::TemplateString(t) => {
            for hole in t.interpolations() {
                value(run, hole);
            }
        }
        Expr::TaggedTemplate(t) => {
            value(run, &t.tag);
            for hole in t.template.interpolations() {
                value(run, hole);
            }
        }
        Expr::Cast(e) => value(run, &e.expr),
        Expr::StructLiteral(e) => {
            for member in e.members() {
                match member {
                    LiteralMember::Spread(_, spread) => value(run, &spread.expr),
                    LiteralMember::Field(_, field) => value(run, &field.value),
                }
            }
        }
        Expr::TupleLiteral(e) => {
            for element in &e.elements {
                value(run, element);
            }
        }
        Expr::TupleComprehension(e) => {
            let iterable = &e.iterable;
            start_lends(run, &[Given::of(iterable)]);
            run.branch(&mut |run| {
                run.bind(&e.binding, None);
                run.hold(Hold::Comprehension { iterable }, &mut |run| {
                    value(run, &e.body);
                });
            });
        }
        Expr::LabeledBlock(e) => block(run, &e.block),
        Expr::TryOp(e) => {
            value(run, &e.expr);
            run.leave();
        }
        Expr::Spread(spread, _) => value(run, spread),
        Expr::Range(e) => {
            value(run, &e.start);
            value(run, &e.end);
        }
        Expr::WithHandler(e) => {
            let handlers: Vec<_> = (e.handlers.iter())
                .map(|binding| Given::of(&binding.handler))
                .collect();
            start_lends(run, &handlers);
            run.hold(Hold::Handlers(&e.handlers), &mut |run| block(run, &e.body));
        }
    }
}

fn call<'a, R: Run<'a>>(run: &mut R, call: &'a Expr) {
    let given = arguments(run.sem(), call);
    start_lends(run, &given);
    run.call(call);
    if run.sem().expression_type(call.id()) == Some(TypeTable::NEVER) {
        run.diverge();
    }
}

fn if_expr<'a, R: Run<'a>>(run: &mut R, e: &'a IfExpr) {
    condition(run, &e.condition, &mut |run| block(run, &e.then_block));
    if let Some(else_block) = &e.else_block {
        run.branch(&mut |run| block(run, else_block));
    }
}

/// Test `tested`, and run `then` where it holds, within the arms its `let`s
/// open.
fn condition<'a, R: Run<'a>>(run: &mut R, tested: &'a Condition, then: Rest<'_, R>) {
    match tested {
        Condition::Expr(expr) => {
            value(run, expr);
            run.branch(then);
        }
        Condition::LetChain { elements, .. } => chain(run, elements, then),
    }
}

fn chain<'a, R: Run<'a>>(run: &mut R, elements: &'a [ConditionElement], then: Rest<'_, R>) {
    let Some((first, rest)) = elements.split_first() else {
        then(run);
        return;
    };
    match first {
        ConditionElement::Let { pattern, expr, .. } => {
            start_lends(run, &[Given::of(expr)]);
            let scrutinee = expr;
            run.branch(&mut |run| {
                run.bind(pattern, None);
                run.hold(Hold::Arm { scrutinee, pattern }, &mut |run| {
                    chain(run, rest, then);
                });
            });
        }
        ConditionElement::Expr(expr) => {
            value(run, expr);
            run.branch(&mut |run| chain(run, rest, then));
        }
    }
}

fn match_expr<'a, R: Run<'a>>(run: &mut R, m: &'a MatchExpr) {
    start_lends(run, &[Given::of(&m.expr)]);
    for a in &m.arms {
        arm(run, &m.expr, &a.pattern, a.guard.as_ref(), Some(&a.body));
    }
}

/// One arm over `scrutinee`, already evaluated: a `match` arm, or the one arm
/// of `matches`, which has no body.
fn arm<'a, R: Run<'a>>(
    run: &mut R,
    scrutinee: &'a Expr,
    pattern: &'a Pattern,
    guard: Option<&'a Expr>,
    body: Option<&'a Expr>,
) {
    run.branch(&mut |run| {
        run.bind(pattern, None);
        run.hold(Hold::Arm { scrutinee, pattern }, &mut |run| {
            if let Some(guard) = guard {
                run.guard(scrutinee, pattern, &mut |run| value(run, guard));
            }
            if let Some(body) = body {
                value(run, body);
            }
        });
    });
}
