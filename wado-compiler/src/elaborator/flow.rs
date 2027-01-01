//! The paths through a body: what a check knows at each point, carried along
//! every path control may take.
//!
//! [`Flow`] is the one place that says in what order a statement or an
//! expression evaluates its parts, which of them may not run, where a jump
//! lands, and where a path ends. A [`Check`] says what it learns at the points
//! it asks about, and how two paths that meet agree.
//!
//! A path ends at a `return`, at a jump, and at an expression of type `!` or a
//! newtype over it, so `show(panic("x"))` ends it as `panic("x")` does. Nothing
//! past that point is walked until another path lands there.

use crate::ast::{
    AssignTarget, BinaryOp, Block, ClosureExpr, Condition, ConditionElement, Expr, ForOfStmt,
    ForStmt, IdentExpr, IfExpr, LetStmt, LiteralMember, MatchExpr, ReturnKeyword, Stmt, UnaryOp,
};
use crate::token::Span;

/// The recorded types a walk reads divergence from.
pub(super) trait ExprTypes {
    /// Whether `expr` is of type `!`, or a newtype over it.
    fn is_never(&self, expr: &Expr) -> bool;

    /// Whether `for_of` runs its body where a walk yields.
    fn loops_over_walk(&self, for_of: &ForOfStmt) -> bool;
}

/// What a check knows at a point some path reaches.
pub(super) trait Fact: Clone + PartialEq {
    /// What holds where two paths meet. A loop is walked until this adds
    /// nothing to its head, so it only ever grows.
    fn join(self, other: Self) -> Self;
}

/// What a walk asks at each point some path reaches.
pub(super) trait Check {
    type Fact: Fact;

    /// A `let x: T;`.
    fn declare(&mut self, _let_stmt: &LetStmt, _at: &mut Self::Fact) {}

    /// A name evaluated for its value.
    fn read(&mut self, _ident: &IdentExpr, _at: &Self::Fact) {}

    /// A name replaced whole, its new value computed already.
    fn assign(&mut self, _ident: &IdentExpr, _span: Span, _at: &mut Self::Fact) {}

    /// A projection's `yield`, which its path goes on past.
    fn yields(&mut self, _span: Span, _at: &mut Self::Fact) {}

    /// Whether to walk the body of a closure made at `at`. Nothing learned in
    /// it holds after it: it runs when it is called, if ever.
    fn enter_closure(&mut self, _at: &Self::Fact) -> bool {
        false
    }

    fn leave_closure(&mut self) {}
}

/// What a walk follows the paths through.
#[derive(Clone, Copy)]
pub(super) enum Body<'a> {
    Block(&'a Block),
    /// A body that is one expression, such as a default value.
    Expr(&'a Expr),
}

/// What holds past the end of `body`, entered with `entry`. `None` where no
/// path gets there.
pub(super) fn past<C: Check>(
    types: &impl ExprTypes,
    check: &mut C,
    entry: C::Fact,
    body: Body<'_>,
) -> Option<C::Fact> {
    let mut flow = Flow {
        types,
        check,
        at: Some(entry),
        targets: Vec::new(),
    };
    match body {
        Body::Block(block) => flow.block(block),
        Body::Expr(expr) => flow.expr(expr),
    }
    flow.at
}

/// Whether every path through `block` ends before reaching its end.
pub(super) fn block_always_exits(types: &impl ExprTypes, block: &Block) -> bool {
    past(types, &mut Reachability, (), Body::Block(block)).is_none()
}

/// Asks only whether a point is reached.
struct Reachability;

impl Check for Reachability {
    type Fact = ();
}

impl Fact for () {
    fn join(self, (): Self) -> Self {}
}

/// What holds where either path gets to.
fn meet<F: Fact>(one: Option<F>, other: Option<F>) -> Option<F> {
    match (one, other) {
        (Some(one), Some(other)) => Some(one.join(other)),
        (one, other) => one.or(other),
    }
}

/// A construct a `break` or `continue` lands at, and what holds on the paths
/// that went there.
struct Target<'a, F> {
    /// `None` for a loop.
    label: Option<&'a str>,
    broken: Option<F>,
    continued: Option<F>,
}

impl<'a, F> Target<'a, F> {
    fn new(label: Option<&'a str>) -> Self {
        Self {
            label,
            broken: None,
            continued: None,
        }
    }
}

#[derive(Clone, Copy)]
enum Jump {
    Break,
    Continue,
}

struct Flow<'a, 'c, T, C: Check> {
    types: &'c T,
    check: &'c mut C,
    /// What holds here; `None` where no path reaches.
    at: Option<C::Fact>,
    targets: Vec<Target<'a, C::Fact>>,
}

impl<'a, T: ExprTypes, C: Check> Flow<'a, '_, T, C> {
    fn join(&mut self, other: Option<C::Fact>) {
        self.at = meet(self.at.take(), other);
    }

    fn block(&mut self, block: &'a Block) {
        for stmt in &block.stmts {
            self.stmt(stmt);
        }
    }

    fn stmt(&mut self, stmt: &'a Stmt) {
        if self.at.is_none() {
            return;
        }
        match stmt {
            Stmt::Let(l) => self.let_stmt(l),
            Stmt::Expr(e) => self.expr(&e.expr),
            Stmt::Return(ret) => {
                self.exprs(&ret.value);
                match ret.keyword {
                    ReturnKeyword::Yield => {
                        if let Some(at) = &mut self.at {
                            self.check.yields(ret.span, at);
                        }
                    }
                    ReturnKeyword::Return | ReturnKeyword::Resume => self.at = None,
                }
            }
            Stmt::TaskReturn(t) => self.expr(&t.value),
            Stmt::If(branch) => self.branches(branch),
            Stmt::Match(m) => self.arms(m),
            Stmt::While(w) => {
                let endless = w.condition.is_always_true();
                self.repeat(None, |s| {
                    let fails = s.condition(&w.condition);
                    s.block(&w.body);
                    fails.filter(|_| !endless)
                });
            }
            Stmt::For(f) => self.for_stmt(f),
            Stmt::ForOf(f) => {
                // The type of a call of a walk is an element's. A walk of `!`
                // yields none, and goes on past the loop.
                if self.types.loops_over_walk(f) {
                    self.parts(f.iterable.past_vouched());
                } else {
                    self.expr(&f.iterable);
                }
                self.repeat(None, |s| {
                    let ended = s.at.clone();
                    s.block(&f.body);
                    ended
                });
            }
            Stmt::Loop(l) => self.repeat(None, |s| {
                s.block(&l.body);
                None
            }),
            Stmt::Break(brk) => {
                self.exprs(brk.value.as_deref());
                self.jump(brk.label_name(), Jump::Break);
            }
            Stmt::Continue(_) => self.jump(None, Jump::Continue),
            Stmt::Assert(a) => {
                let fails = self.test(&a.condition);
                let holds = std::mem::replace(&mut self.at, fails);
                // The message is computed only for the trap.
                self.exprs(&a.message);
                self.at = holds;
            }
            Stmt::LabeledBlock(lb) => self.labeled(&lb.label.name, &lb.block),
            // A local item's bodies are bodies of their own.
            Stmt::Item(_) | Stmt::Error(_) => {}
        }
    }

    fn let_stmt(&mut self, let_stmt: &'a LetStmt) {
        let Some(value) = &let_stmt.value else {
            if let Some(at) = &mut self.at {
                self.check.declare(let_stmt, at);
            }
            return;
        };
        self.expr(value);
        if let Some(else_block) = &let_stmt.else_block {
            let matched = self.at.clone();
            // An `else` that reaches its end is refused where the `let` is
            // resolved, so what it leaves reaches nothing.
            self.block(else_block);
            self.at = matched;
        }
    }

    fn branches(&mut self, branch: &'a IfExpr) {
        let fails = self.condition(&branch.condition);
        self.block(&branch.then_block);
        let then = std::mem::replace(&mut self.at, fails);
        if let Some(else_block) = &branch.else_block {
            self.block(else_block);
        }
        self.join(then);
    }

    /// An arm is tried where every one before it failed, its guard included.
    /// With no arm the scrutinee has no value, so nothing follows.
    fn arms(&mut self, m: &'a MatchExpr) {
        self.expr(&m.expr);
        let mut unmatched = self.at.take();
        let mut past = None;
        for arm in &m.arms {
            self.at.clone_from(&unmatched);
            if let Some(guard) = &arm.guard {
                let fails = self.test(guard);
                unmatched = meet(unmatched, fails);
            }
            self.expr(&arm.body);
            past = meet(past, self.at.take());
        }
        self.at = past;
    }

    fn labeled(&mut self, label: &'a str, block: &'a Block) {
        self.targets.push(Target::new(Some(label)));
        self.block(block);
        let target = self.pop();
        self.join(target.broken);
    }

    fn for_stmt(&mut self, f: &'a ForStmt) {
        if let Some(init) = &f.init {
            self.stmt(init);
        }
        self.repeat(f.update.as_ref(), |s| {
            let ended = match &f.condition {
                Some(condition) => {
                    let fails = s.condition(condition);
                    fails.filter(|_| !condition.is_always_true())
                }
                None => None,
            };
            s.block(&f.body);
            ended
        });
    }

    /// A loop, entered here. `turn` walks one turn up to `update` and answers
    /// what holds where the loop ends by itself. A turn starts where the loop
    /// is entered or where an earlier turn ends, so one that learns something
    /// is walked again from there. A jump in the condition or the update is
    /// the loop's, as one in the body is.
    fn repeat(
        &mut self,
        update: Option<&'a Expr>,
        mut turn: impl FnMut(&mut Self) -> Option<C::Fact>,
    ) {
        self.until_settled(|s| {
            s.targets.push(Target::new(None));
            let ended = turn(s);
            let continued = s.targets.last_mut().expect("the loop's own");
            let continued = continued.continued.take();
            s.join(continued);
            s.exprs(update);
            meet(ended, s.pop().broken)
        });
    }

    /// Walk `turn` from a head that every turn goes back to. It answers what
    /// holds past the loop.
    fn until_settled(&mut self, mut turn: impl FnMut(&mut Self) -> Option<C::Fact>) {
        loop {
            let head = self.at.clone();
            let past = turn(self);
            let next = meet(head.clone(), self.at.take());
            if next == head {
                self.at = past;
                return;
            }
            self.at = next;
        }
    }

    fn pop(&mut self) -> Target<'a, C::Fact> {
        self.targets.pop().expect("each construct pops its own")
    }

    fn jump(&mut self, label: Option<&str>, jump: Jump) {
        let at = self.at.take();
        // A jump with no target here is one of the code around what is walked,
        // or is reported where it is resolved.
        if let Some(target) = self.targets.iter_mut().rev().find(|t| t.label == label) {
            let landed = match jump {
                Jump::Break => &mut target.broken,
                Jump::Continue => &mut target.continued,
            };
            *landed = meet(landed.take(), at);
        }
    }

    /// Walk a condition, leaving what holds where it does and answering what
    /// holds where it fails. A let chain fails at whichever element fails
    /// first.
    fn condition(&mut self, condition: &'a Condition) -> Option<C::Fact> {
        let elements = match condition {
            Condition::Expr(expr) => return self.test(expr),
            Condition::LetChain { elements, .. } => elements,
        };
        let mut fails = None;
        for element in elements {
            let failed = match element {
                ConditionElement::Let { expr, .. } => {
                    self.expr(expr);
                    self.at.clone()
                }
                ConditionElement::Expr(expr) => self.test(expr),
            };
            fails = meet(fails, failed);
        }
        fails
    }

    /// [`Self::condition`], of an expression. `&&`, `||` and `!` tell the two
    /// apart; any other expression holds and fails alike.
    fn test(&mut self, expr: &'a Expr) -> Option<C::Fact> {
        match expr {
            Expr::Binary(binary) if binary.op == BinaryOp::And => {
                let left_fails = self.test(&binary.left);
                let right_fails = self.test(&binary.right);
                meet(left_fails, right_fails)
            }
            Expr::Binary(binary) if binary.op == BinaryOp::Or => {
                let left_fails = self.test(&binary.left);
                let left_holds = std::mem::replace(&mut self.at, left_fails);
                let right_fails = self.test(&binary.right);
                self.join(left_holds);
                right_fails
            }
            Expr::Unary(unary) if matches!(unary.op, UnaryOp::Not) => {
                let fails = self.test(&unary.expr);
                std::mem::replace(&mut self.at, fails)
            }
            _ => {
                self.expr(expr);
                self.at.clone()
            }
        }
    }

    fn exprs(&mut self, exprs: impl IntoIterator<Item = &'a Expr>) {
        for expr in exprs {
            self.expr(expr);
        }
    }

    fn expr(&mut self, expr: &'a Expr) {
        if self.at.is_none() {
            return;
        }
        self.parts(expr);
        if self.types.is_never(expr) {
            self.at = None;
        }
    }

    /// [`Self::expr`], its own type aside.
    fn parts(&mut self, expr: &'a Expr) {
        match expr {
            Expr::Ident(ident) => {
                if let Some(at) = &self.at {
                    self.check.read(ident, at);
                }
            }
            // A place evaluates before the value it receives; a name only
            // takes the value once it is computed.
            Expr::Assign(assign) => match &assign.target {
                AssignTarget::Place(Expr::Ident(ident)) => {
                    self.expr(&assign.value);
                    self.assign(ident, assign.span);
                }
                AssignTarget::Place(place) => self.exprs([place, &assign.value]),
                // A destructuring assignment computes the whole value first,
                // then writes each place in turn.
                AssignTarget::Destructuring { places, .. } => {
                    self.expr(&assign.value);
                    for place in places {
                        match place {
                            Expr::Ident(ident) => self.assign(ident, ident.span),
                            place => self.expr(place),
                        }
                    }
                }
            },
            Expr::CompoundAssign(compound) => {
                self.exprs([&compound.target, &compound.value]);
                if let Expr::Ident(ident) = &compound.target {
                    self.assign(ident, compound.span);
                }
            }
            Expr::Binary(binary) if binary.op.is_short_circuit() => {
                let fails = self.test(expr);
                self.join(fails);
            }
            Expr::Binary(binary) => self.exprs([&binary.left, &binary.right]),
            Expr::Unary(unary) => self.expr(&unary.expr),
            Expr::Cast(cast) => self.expr(&cast.expr),
            Expr::FieldAccess(field) => self.expr(&field.expr),
            Expr::TryOp(tried) => self.expr(&tried.expr),
            Expr::Spread(inner, _) => self.expr(inner),
            Expr::Index(index) => self.exprs([&index.expr, &index.index]),
            Expr::Range(range) => self.exprs([&range.start, &range.end]),
            Expr::Call(call) => {
                self.expr(&call.callee);
                self.exprs(&call.args);
            }
            Expr::MethodCall(call) => {
                self.expr(&call.receiver);
                self.exprs(&call.args);
            }
            Expr::StaticMethodCall(call) => self.exprs(&call.args),
            Expr::ComparisonChain(chain) => {
                self.expr(&chain.first);
                self.exprs(chain.comparisons.iter().map(|c| &c.right));
            }
            Expr::StructLiteral(literal) => {
                self.exprs(literal.members().into_iter().map(|member| match member {
                    LiteralMember::Field(_, field) => &field.value,
                    LiteralMember::Spread(_, spread) => &*spread.expr,
                }));
            }
            Expr::TupleLiteral(tuple) => self.exprs(&tuple.elements),
            Expr::TemplateString(template) => self.exprs(template.interpolations()),
            Expr::TaggedTemplate(tagged) => {
                self.expr(&tagged.tag);
                self.exprs(tagged.template.interpolations());
            }
            // The body runs once per element, and a tuple may have none. It
            // catches no jump: one in it is one of the code around.
            Expr::TupleComprehension(c) => {
                self.expr(&c.iterable);
                self.until_settled(|s| {
                    let ended = s.at.clone();
                    s.expr(&c.body);
                    ended
                });
            }
            Expr::Block(block) => self.block(block),
            Expr::LabeledBlock(lb) => self.labeled(&lb.label.name, &lb.block),
            Expr::If(branch) => self.branches(branch),
            Expr::Match(m) => self.arms(m),
            Expr::Matches(m) => {
                self.expr(&m.expr);
                if let Some(guard) = &m.guard {
                    let unmatched = self.at.clone();
                    self.expr(guard);
                    self.join(unmatched);
                }
            }
            Expr::WithHandler(with) => {
                self.exprs(with.handlers.iter().map(|b| &b.handler));
                self.block(&with.body);
            }
            Expr::Closure(closure) => self.closure(closure),
            Expr::Literal(_) | Expr::Error(_) => {}
        }
    }

    fn assign(&mut self, ident: &IdentExpr, span: Span) {
        if let Some(at) = &mut self.at {
            self.check.assign(ident, span, at);
        }
    }

    /// A closure's body is a body of its own, which no jump leaves.
    fn closure(&mut self, closure: &'a ClosureExpr) {
        let Some(made) = self.at.clone() else {
            return;
        };
        if self.check.enter_closure(&made) {
            let targets = std::mem::take(&mut self.targets);
            self.expr(&closure.body);
            self.targets = targets;
            self.check.leave_closure();
            self.at = Some(made);
        }
    }
}
