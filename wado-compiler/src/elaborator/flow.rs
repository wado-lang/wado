//! The paths through a body: what a check knows at each point, carried along
//! every path control may take.
//!
//! [`Flow`] is the one place that says in what order a statement or an
//! expression evaluates its parts, which of them may not run, when a lend starts
//! and how long it lasts, where a jump lands, and where a path ends. A [`Check`]
//! says what it learns at the points it asks about, and how two paths that meet
//! agree.
//!
//! A path ends at a `return`, at a jump, and at an expression of type `!` or a
//! newtype over it, so `show(panic("x"))` ends it as `panic("x")` does. Nothing
//! past that point is walked until another path lands there, unless the check
//! says what holds there ([`Check::unreached`]).
//!
//! A `&` or `&mut` starts nothing where it is evaluated. The construct it is
//! written for starts its lends together, once it has evaluated all it is given.

use crate::ast::{
    AssignTarget, BinaryOp, Block, ClosureExpr, Condition, ConditionElement, Expr, ForOfStmt,
    ForStmt, IdentExpr, IfExpr, Item, LetStmt, LiteralMember, MatchExpr, MethodCallExpr, Pattern,
    ReturnKeyword, Stmt, UnaryOp,
};
use crate::name::RefKind;
use crate::source_place;
use crate::token::Span;

/// What the elaborator recorded of an expression that the syntax does not say.
pub(crate) trait ExprFacts {
    /// Whether `expr` is of type `!`, or a newtype over it.
    fn is_never(&self, expr: &Expr) -> bool;

    /// Whether `for_of` runs its body where a walk yields.
    fn loops_over_walk(&self, for_of: &ForOfStmt) -> bool;

    /// Whether `for_of` advances an iterator in the place its operand names.
    fn walks_in_place(&self, for_of: &ForOfStmt) -> bool;

    /// How `expr` lends the place it names, where it calls a projection or is a
    /// name that was lent one.
    fn lends(&self, expr: &Expr) -> Option<RefKind>;

    /// How the method `call` runs is lent its receiver, or `None` where it takes
    /// the value.
    fn receiver_lend(&self, call: &MethodCallExpr) -> Option<RefKind>;

    /// Whether the defaults that the call `expr` leaves out, which evaluate after
    /// its arguments, certainly run nothing.
    fn defaults_run_nothing(&self, expr: &Expr) -> bool;
}

/// What a check knows at a point some path reaches.
pub(crate) trait Fact: Clone + PartialEq {
    /// What holds where two paths meet. A loop is walked until this changes
    /// nothing at its head, so a fact changes one way alone: it only ever grows,
    /// or only ever shrinks.
    fn join(self, other: Self) -> Self;
}

/// How a place is used.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Access {
    /// A read, or a lend by `&`.
    Read,
    /// A write, a move, or a lend by `&mut`, which counts as a write there and
    /// then.
    Write,
}

impl Access {
    pub(crate) fn of_lend(kind: RefKind) -> Self {
        match kind {
            RefKind::ImmutableReference => Self::Read,
            RefKind::Mut => Self::Write,
        }
    }
}

/// What a construct is given: an argument, a scrutinee, an iterable, a handler.
#[derive(Clone, Copy)]
pub(crate) struct Given<'a> {
    /// The place lent, or the expression whose value is taken.
    pub(crate) expr: &'a Expr,
    /// How the place is lent, or `None` where the value is taken.
    pub(crate) lent: Option<Access>,
}

impl<'a> Given<'a> {
    fn written(expr: &'a Expr) -> Self {
        match source_place::lent(expr) {
            Some((kind, place)) => Self {
                expr: place,
                lent: Some(Access::of_lend(kind)),
            },
            None => Self { expr, lent: None },
        }
    }
}

/// A call, and what it evaluates before it runs, in order.
pub(crate) struct Called<'a> {
    /// The call, past any `vouched` that marks it.
    pub(crate) expr: &'a Expr,
    /// The function value or the tag, where an expression gives one.
    pub(crate) callee: Option<&'a Expr>,
    /// The receiver first, where there is one, and then each argument or hole.
    pub(crate) given: Vec<Given<'a>>,
}

impl<'a> Called<'a> {
    /// The call `expr` is, if it is one.
    pub(crate) fn by(facts: &impl ExprFacts, expr: &'a Expr) -> Option<Self> {
        let expr = expr.past_vouched();
        let (callee, receiver, args): (_, _, Vec<&Expr>) = match expr {
            Expr::Call(call) => (Some(&call.callee), None, call.args.iter().collect()),
            Expr::MethodCall(call) => {
                // A receiver has no marker.
                let receiver = Given {
                    expr: &call.receiver,
                    lent: facts.receiver_lend(call).map(Access::of_lend),
                };
                (None, Some(receiver), call.args.iter().collect())
            }
            Expr::StaticMethodCall(call) => (None, None, call.args.iter().collect()),
            Expr::TaggedTemplate(tagged) => {
                let holes = tagged.template.interpolations().collect();
                (Some(&tagged.tag), None, holes)
            }
            _ => return None,
        };
        Some(Self {
            expr,
            callee,
            given: (receiver.into_iter())
                .chain(args.into_iter().map(Given::written))
                .collect(),
        })
    }

    /// What the call gives the callee's parameter `index`, and whether nothing
    /// evaluated after it, a default left out included, could write a place.
    /// `None` where no one expression gives it: a default does, or a tagged
    /// template gives all its holes in one value.
    pub(crate) fn param(&self, facts: &impl ExprFacts, index: usize) -> Option<(Given<'a>, bool)> {
        if matches!(self.expr, Expr::TaggedTemplate(_)) {
            return None;
        }
        let (&given, later) = self.given.get(index..)?.split_first()?;
        let last_to_run = later
            .iter()
            .all(|given| source_place::runs_nothing(given.expr))
            && facts.defaults_run_nothing(self.expr);
        Some((given, last_to_run))
    }
}

/// A construct that holds what it is lent while something else runs.
pub(crate) enum Hold<'a> {
    Arm {
        scrutinee: Given<'a>,
        pattern: &'a Pattern,
    },
    /// The guard of an arm, which the arm holds too.
    Guard {
        scrutinee: Given<'a>,
        pattern: &'a Pattern,
    },
    /// A `for-of` or a comprehension over the elements of this.
    Loop(Given<'a>),
    /// A `for-of` whose body runs where this walk yields.
    Walk(Called<'a>),
    Handlers(Vec<Given<'a>>),
}

/// What a walk asks at each point some path reaches.
pub(crate) trait Check<'a> {
    type Fact: Fact;

    /// What holds where no path reaches, for a check that judges what is written
    /// there too. `None` walks nothing there.
    fn unreached(&self) -> Option<Self::Fact> {
        None
    }

    /// A `let x: T;`.
    fn declare(&mut self, _let_stmt: &'a LetStmt, _at: &mut Self::Fact) {}

    /// `pattern` binds its variables, to `value` where a `let` gives one.
    fn bind(&mut self, _pattern: &'a Pattern, _value: Option<&'a Expr>) {}

    /// A name evaluated, for its value or for a place in it.
    fn read(&mut self, _ident: &'a IdentExpr, _at: &Self::Fact) {}

    /// A name replaced whole, its new value computed already.
    fn assign(&mut self, _ident: &'a IdentExpr, _span: Span, _at: &mut Self::Fact) {}

    /// `expr`, evaluated as far as the place it names, if any, is read, written
    /// or moved out of, or a lend of it starts.
    fn place(&mut self, _expr: &'a Expr, _access: Access, _at: &mut Self::Fact) {}

    /// `call` runs, its lends started.
    fn call(&mut self, _call: &Called<'a>, _at: &mut Self::Fact) {}

    /// What `hold` is lent stays lent until the matching [`Self::release`].
    fn hold(&mut self, _hold: Hold<'a>) {}

    fn release(&mut self) {}

    /// A projection's `yield`, which its path goes on past.
    fn yields(&mut self, _span: Span, _at: &mut Self::Fact) {}

    /// Whether to walk the body of `closure`, made at `at`. Nothing learned in
    /// it holds after it: it runs when it is called, if ever.
    fn enter_closure(&mut self, _closure: &'a ClosureExpr, _at: &Self::Fact) -> bool {
        false
    }

    fn leave_closure(&mut self, _closure: &'a ClosureExpr) {}

    /// A local item, whose bodies are bodies of their own.
    fn item(&mut self, _item: &'a Item) {}
}

/// What a walk follows the paths through.
#[derive(Clone, Copy)]
pub(crate) enum Body<'a> {
    Block(&'a Block),
    /// A body that is one expression, such as a default value.
    Expr(&'a Expr),
}

/// What holds past the end of `body`, entered with `entry`. `None` where no
/// path gets there.
pub(crate) fn past<'a, C: Check<'a>>(
    types: &impl ExprFacts,
    check: &mut C,
    entry: C::Fact,
    body: Body<'a>,
) -> Option<C::Fact> {
    walked(types, check, entry, body).at
}

/// What holds wherever `body`, entered with `entry`, hands control back to its
/// caller: past its end, at a `return` or a `?`, and at a `yield` or a `task
/// return`, after which the caller may never let it go on. `None` where it
/// never does.
pub(crate) fn handed_back<'a, C: Check<'a>>(
    types: &impl ExprFacts,
    check: &mut C,
    entry: C::Fact,
    body: Body<'a>,
) -> Option<C::Fact> {
    let flow = walked(types, check, entry, body);
    meet(flow.at, flow.handed)
}

fn walked<'a, 'c, T: ExprFacts, C: Check<'a>>(
    types: &'c T,
    check: &'c mut C,
    entry: C::Fact,
    body: Body<'a>,
) -> Flow<'a, 'c, T, C> {
    let mut flow = Flow {
        types,
        check,
        at: Some(entry),
        handed: None,
        targets: Vec::new(),
        held: 0,
    };
    match body {
        Body::Block(block) => flow.block(block),
        Body::Expr(expr) => flow.expr(expr),
    }
    flow
}

/// Whether every path through `block` ends before reaching its end.
pub(super) fn block_always_exits(types: &impl ExprFacts, block: &Block) -> bool {
    past(types, &mut Reachability, (), Body::Block(block)).is_none()
}

/// Asks only whether a point is reached.
struct Reachability;

impl Check<'_> for Reachability {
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

struct Flow<'a, 'c, T, C: Check<'a>> {
    types: &'c T,
    check: &'c mut C,
    /// What holds here; `None` where no path reaches.
    at: Option<C::Fact>,
    /// What holds wherever control is handed back before the end.
    handed: Option<C::Fact>,
    targets: Vec<Target<'a, C::Fact>>,
    /// How many constructs hold what they are lent here.
    held: usize,
}

impl<'a, T: ExprFacts, C: Check<'a>> Flow<'a, '_, T, C> {
    fn join(&mut self, other: Option<C::Fact>) {
        self.at = meet(self.at.take(), other);
    }

    /// The check, and what it is told holds here. `None` where it hears nothing.
    fn here(&mut self) -> Option<(&mut C, &mut C::Fact)> {
        if self.at.is_none() {
            self.at = self.check.unreached();
        }
        self.at.as_mut().map(|at| (&mut *self.check, at))
    }

    fn hand_back(&mut self) {
        self.handed = meet(self.handed.take(), self.at.clone());
    }

    fn hold(&mut self, hold: Hold<'a>) {
        self.check.hold(hold);
        self.held += 1;
    }

    /// Release all but the outermost `held` holds.
    fn release_to(&mut self, held: usize) {
        for _ in held..self.held {
            self.check.release();
        }
        self.held = held;
    }

    fn block(&mut self, block: &'a Block) {
        for stmt in &block.stmts {
            self.stmt(stmt);
        }
    }

    fn stmt(&mut self, stmt: &'a Stmt) {
        if self.here().is_none() {
            return;
        }
        match stmt {
            Stmt::Let(l) => self.let_stmt(l),
            Stmt::Expr(e) => self.expr(&e.expr),
            Stmt::Return(ret) => match ret.keyword {
                ReturnKeyword::Yield => {
                    if let Some(value) = &ret.value {
                        self.given(value);
                    }
                    if let Some((check, at)) = self.here() {
                        check.yields(ret.span, at);
                    }
                    self.hand_back();
                }
                ReturnKeyword::Return | ReturnKeyword::Resume => {
                    self.exprs(&ret.value);
                    self.hand_back();
                    self.at = None;
                }
            },
            Stmt::TaskReturn(t) => {
                self.expr(&t.value);
                self.hand_back();
            }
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
                    let walk = || Called::by(self.types, &f.iterable).expect("a walk is called");
                    let call = walk();
                    self.operands(&call);
                    self.run(&call);
                    self.turns(f, || Hold::Walk(walk()));
                    return;
                }
                let iterable = Given::written(&f.iterable);
                if iterable.lent.is_none() && self.types.walks_in_place(f) {
                    self.reach_place(iterable.expr);
                    self.place(iterable.expr, Access::Write);
                } else {
                    self.given(&f.iterable);
                }
                self.turns(f, || Hold::Loop(iterable));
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
            Stmt::Item(item) => self.check.item(item),
            Stmt::Error(_) => {}
        }
    }

    /// The turns of `for_of`, each of which holds `hold`.
    fn turns(&mut self, for_of: &'a ForOfStmt, hold: impl Fn() -> Hold<'a>) {
        self.repeat(None, |s| {
            let ended = s.at.clone();
            s.check.bind(&for_of.binding, None);
            s.hold(hold());
            s.block(&for_of.body);
            ended
        });
    }

    fn let_stmt(&mut self, let_stmt: &'a LetStmt) {
        if let Some(value) = &let_stmt.value {
            self.expr(value);
        } else if let Some(at) = &mut self.at {
            self.check.declare(let_stmt, at);
        }
        if let Some(else_block) = &let_stmt.else_block {
            let matched = self.at.clone();
            // An `else` that reaches its end is refused where the `let` is
            // resolved, so what it leaves reaches nothing.
            self.block(else_block);
            self.at = matched;
        }
        self.check.bind(&let_stmt.pattern, let_stmt.value.as_ref());
    }

    fn branches(&mut self, branch: &'a IfExpr) {
        let held = self.held;
        let fails = self.condition(&branch.condition);
        self.block(&branch.then_block);
        self.release_to(held);
        let then = std::mem::replace(&mut self.at, fails);
        if let Some(else_block) = &branch.else_block {
            self.block(else_block);
        }
        self.join(then);
    }

    /// An arm is tried where every one before it failed, its guard included.
    /// With no arm the scrutinee has no value, so nothing follows.
    fn arms(&mut self, m: &'a MatchExpr) {
        let scrutinee = self.given(&m.expr);
        let mut unmatched = self.at.take();
        let mut past = None;
        for arm in &m.arms {
            self.at.clone_from(&unmatched);
            let held = self.held;
            self.enter_arm(scrutinee, &arm.pattern);
            if let Some(guard) = &arm.guard {
                let fails = self.guard(scrutinee, &arm.pattern, guard);
                unmatched = meet(unmatched, fails);
            }
            self.expr(&arm.body);
            self.release_to(held);
            past = meet(past, self.at.take());
        }
        self.at = past;
    }

    /// Enter the arm of `pattern` over `scrutinee`, already evaluated. The caller
    /// releases what the arm holds.
    fn enter_arm(&mut self, scrutinee: Given<'a>, pattern: &'a Pattern) {
        self.check.bind(pattern, None);
        self.hold(Hold::Arm { scrutinee, pattern });
    }

    /// [`Self::test`], of the guard of the arm entered last.
    fn guard(
        &mut self,
        scrutinee: Given<'a>,
        pattern: &'a Pattern,
        guard: &'a Expr,
    ) -> Option<C::Fact> {
        let held = self.held;
        self.hold(Hold::Guard { scrutinee, pattern });
        let fails = self.test(guard);
        self.release_to(held);
        fails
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
    /// the loop's, as one in the body is. What a turn holds, it holds past the
    /// update.
    fn repeat(
        &mut self,
        update: Option<&'a Expr>,
        mut turn: impl FnMut(&mut Self) -> Option<C::Fact>,
    ) {
        self.until_settled(|s| {
            s.targets.push(Target::new(None));
            let held = s.held;
            let ended = turn(s);
            let continued = s.targets.last_mut().expect("the loop's own");
            let continued = continued.continued.take();
            s.join(continued);
            s.exprs(update);
            s.release_to(held);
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
    /// first, and the caller releases what its arms hold.
    fn condition(&mut self, condition: &'a Condition) -> Option<C::Fact> {
        let elements = match condition {
            Condition::Expr(expr) => return self.test(expr),
            Condition::LetChain { elements, .. } => elements,
        };
        let mut fails = None;
        for element in elements {
            let failed = match element {
                ConditionElement::Let { pattern, expr, .. } => {
                    let scrutinee = self.given(expr);
                    self.enter_arm(scrutinee, pattern);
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

    /// Evaluate `written`, all a construct is given, and start the lend it is, if
    /// any.
    fn given(&mut self, written: &'a Expr) -> Given<'a> {
        let given = Given::written(written);
        self.evaluate(&[given]);
        self.lend(&[given]);
        given
    }

    /// Evaluate `given`, each lend among it as far as its place.
    fn evaluate(&mut self, given: &[Given<'a>]) {
        for given in given {
            match given.lent {
                Some(_) => self.reach_place(given.expr),
                None => self.expr(given.expr),
            }
        }
    }

    /// Start the lends among `given`, all of it evaluated already.
    fn lend(&mut self, given: &[Given<'a>]) {
        for given in given {
            if let Some(access) = given.lent {
                self.place(given.expr, access);
            }
        }
    }

    /// Use the place `expr`, which [`Self::reach_place`] evaluated.
    fn place(&mut self, expr: &'a Expr, access: Access) {
        self.project(expr);
        if let Some((check, at)) = self.here() {
            check.place(expr, access, at);
        }
    }

    /// Evaluate `expr` for its value.
    fn expr(&mut self, expr: &'a Expr) {
        self.reached(expr, Self::parts);
    }

    /// Run the projection that lends the place `expr` is in, if any. It is lent
    /// its own operands, so it runs where the place is lent, and not where the
    /// operands are evaluated.
    fn project(&mut self, expr: &'a Expr) {
        if let Some(call) = self.projection(source_place::innermost(expr)) {
            self.run(&call);
        }
    }

    /// The call of a projection `expr` is, if it is one.
    fn projection(&self, expr: &'a Expr) -> Option<Called<'a>> {
        self.types.lends(expr)?;
        Called::by(self.types, expr)
    }

    /// Evaluate the operands of `call`, without running it.
    fn operands(&mut self, call: &Called<'a>) {
        self.exprs(call.callee);
        self.evaluate(&call.given);
    }

    /// Run `call`, whose [`Self::operands`] are evaluated.
    fn run(&mut self, call: &Called<'a>) {
        self.lend(&call.given);
        if let Some((check, at)) = self.here() {
            check.call(call, at);
        }
    }

    /// Evaluate `expr` as far as the place it names, without using that.
    fn reach_place(&mut self, expr: &'a Expr) {
        self.reached(expr, Self::place_parts);
    }

    fn reached(&mut self, expr: &'a Expr, parts: impl FnOnce(&mut Self, &'a Expr)) {
        if self.here().is_none() {
            return;
        }
        parts(self, expr);
        if self.types.is_never(expr) {
            self.at = None;
        }
    }

    fn place_parts(&mut self, expr: &'a Expr) {
        match expr {
            Expr::Ident(ident) => {
                if let Some((check, at)) = self.here() {
                    check.read(ident, at);
                }
            }
            Expr::FieldAccess(field) => self.reach_place(&field.expr),
            Expr::Index(index) => {
                self.reach_place(&index.expr);
                self.expr(&index.index);
            }
            _ => match self.projection(expr) {
                Some(call) => self.operands(&call),
                None => self.parts(expr),
            },
        }
    }

    /// [`Self::expr`], its own type aside.
    fn parts(&mut self, expr: &'a Expr) {
        match expr {
            Expr::Ident(_) | Expr::FieldAccess(_) | Expr::Index(_) => {
                self.place_parts(expr);
                self.place(expr, Access::Read);
            }
            // A place evaluates before the value it receives; a name only
            // takes the value once it is computed.
            Expr::Assign(assign) => match &assign.target {
                AssignTarget::Place(place) => {
                    if !matches!(place, Expr::Ident(_)) {
                        self.reach_place(place);
                    }
                    self.expr(&assign.value);
                    self.write(place, assign.span);
                }
                // A destructuring assignment computes the whole value first,
                // then writes each place in turn.
                AssignTarget::Destructuring { places, .. } => {
                    self.expr(&assign.value);
                    for place in places {
                        if !matches!(place, Expr::Ident(_)) {
                            self.reach_place(place);
                        }
                        self.write(place, place.span());
                    }
                }
            },
            Expr::CompoundAssign(compound) => {
                self.reach_place(&compound.target);
                self.expr(&compound.value);
                self.write(&compound.target, compound.span);
            }
            Expr::Binary(binary) if binary.op.is_short_circuit() => {
                let fails = self.test(expr);
                self.join(fails);
            }
            Expr::Binary(binary) => self.exprs([&binary.left, &binary.right]),
            Expr::Unary(unary) => match unary.op {
                UnaryOp::Ref | UnaryOp::MutRef => {
                    self.reach_place(&unary.expr);
                    self.project(&unary.expr);
                }
                UnaryOp::Move => {
                    self.reach_place(&unary.expr);
                    self.place(&unary.expr, Access::Write);
                }
                UnaryOp::Neg | UnaryOp::Not | UnaryOp::BitNot | UnaryOp::Vouched => {
                    self.expr(&unary.expr);
                }
            },
            Expr::Cast(cast) => self.expr(&cast.expr),
            Expr::TryOp(tried) => {
                self.expr(&tried.expr);
                self.hand_back();
            }
            Expr::Spread(inner, _) => self.expr(inner),
            Expr::Range(range) => self.exprs([&range.start, &range.end]),
            Expr::Call(_)
            | Expr::MethodCall(_)
            | Expr::StaticMethodCall(_)
            | Expr::TaggedTemplate(_) => {
                let call = Called::by(self.types, expr).expect("each of these is a call");
                self.operands(&call);
                self.run(&call);
            }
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
            // The body runs once per element, and a tuple may have none. It
            // catches no jump: one in it is one of the code around.
            Expr::TupleComprehension(c) => {
                let iterable = self.given(&c.iterable);
                self.until_settled(|s| {
                    let ended = s.at.clone();
                    let held = s.held;
                    s.check.bind(&c.binding, None);
                    s.hold(Hold::Loop(iterable));
                    s.expr(&c.body);
                    s.release_to(held);
                    ended
                });
            }
            Expr::Block(block) => self.block(block),
            Expr::LabeledBlock(lb) => self.labeled(&lb.label.name, &lb.block),
            Expr::If(branch) => self.branches(branch),
            Expr::Match(m) => self.arms(m),
            Expr::Matches(m) => {
                let scrutinee = self.given(&m.expr);
                if let Some(guard) = &m.guard {
                    let unmatched = self.at.clone();
                    let held = self.held;
                    self.enter_arm(scrutinee, &m.pattern);
                    let fails = self.guard(scrutinee, &m.pattern, guard);
                    self.release_to(held);
                    self.join(fails);
                    self.join(unmatched);
                }
            }
            Expr::WithHandler(with) => {
                let handlers: Vec<Given<'a>> = (with.handlers.iter())
                    .map(|binding| Given::written(&binding.handler))
                    .collect();
                self.evaluate(&handlers);
                self.lend(&handlers);
                let held = self.held;
                self.hold(Hold::Handlers(handlers));
                self.block(&with.body);
                self.release_to(held);
            }
            Expr::Closure(closure) => self.closure(closure),
            Expr::Literal(_) | Expr::Error(_) => {}
        }
    }

    /// Write `place`, its new value computed already.
    fn write(&mut self, place: &'a Expr, span: Span) {
        if let Expr::Ident(ident) = place
            && let Some((check, at)) = self.here()
        {
            check.assign(ident, span, at);
        }
        self.place(place, Access::Write);
    }

    /// A closure's body is a body of its own, which no jump leaves.
    fn closure(&mut self, closure: &'a ClosureExpr) {
        let Some((check, at)) = self.here() else {
            return;
        };
        let made = at.clone();
        if check.enter_closure(closure, &made) {
            let targets = std::mem::take(&mut self.targets);
            let handed = self.handed.take();
            self.expr(&closure.body);
            self.targets = targets;
            self.handed = handed;
            self.check.leave_closure(closure);
            self.at = Some(made);
        }
    }
}
