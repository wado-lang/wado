//! The modes of a body's TIR: whether each expression it evaluates takes
//! ownership of its value. Reify spells every receiver adjustment, reborrow
//! and synthesized operand, so a position here is the node's own rather than a
//! sugar's reading of it.

use super::OperandMode;
use crate::hashmap::IndexSet;
use crate::name::is_compiler_minted;
use crate::tir::{
    CallArg, TirBlock, TirExpr, TirExprKind, TirMatchArm, TirStmt, TirStmtKind, TirUnaryOp, TypeId,
};
use crate::tir_visitor::TirMutVisitor;
use crate::token::Span;

/// What the modes of a body read from its types.
pub(crate) trait TirFacts {
    /// Whether a value of `ty` is move-only.
    fn is_affine(&self, ty: TypeId) -> bool;
    /// Whether `ty` is a `&mut`.
    fn is_mut_ref(&self, ty: TypeId) -> bool;
    /// Whether `ty` is a `&`.
    fn is_shared_ref(&self, ty: TypeId) -> bool;
    /// Whether `ty` is a template's value, which reads its holes in place.
    fn is_template(&self, ty: TypeId) -> bool;
}

/// Whether `expr` names a place: a local, a capture, a global, or a field of
/// one.
pub(crate) fn is_place(expr: &TirExpr) -> bool {
    match &expr.kind {
        TirExprKind::Local { .. }
        | TirExprKind::Capture { .. }
        | TirExprKind::GlobalVarGet { .. } => true,
        TirExprKind::FieldAccess { expr, .. } => is_place(expr),
        _ => false,
    }
}

/// Whether `expr` reads a place and computes nothing else: a place, or a cast,
/// field or dereference of such a read, an `assert` capture around any of
/// these included. [`read_again`] repeats it.
pub(crate) fn reads_place(expr: &TirExpr) -> bool {
    match &expr.kind {
        TirExprKind::Cast { expr, .. }
        | TirExprKind::FieldAccess { expr, .. }
        | TirExprKind::Unary {
            op: TirUnaryOp::Deref,
            expr,
        } => reads_place(expr),
        TirExprKind::Block(block) if expr.marks().transparent => reads_place(captured(block)),
        _ => is_place(expr),
    }
}

/// A read [`reads_place`] accepts, with each `assert` capture in it replaced by
/// what it captured, so that reading it again records nothing.
pub(crate) fn read_again(expr: &TirExpr) -> TirExpr {
    let mut read = match &expr.kind {
        TirExprKind::Block(block) if expr.marks().transparent => {
            return read_again(captured(block));
        }
        _ => expr.clone(),
    };
    match read_through_mut(&mut read) {
        Some(inner) => *inner = read_again(inner),
        None => assert!(is_place(&read), "only a read of a place is read again"),
    }
    read
}

/// What `read`, a cast, field or dereference, reads from.
pub(crate) fn read_through_mut(read: &mut TirExpr) -> Option<&mut TirExpr> {
    match &mut read.kind {
        TirExprKind::Cast { expr, .. }
        | TirExprKind::FieldAccess { expr, .. }
        | TirExprKind::Unary {
            op: TirUnaryOp::Deref,
            expr,
        } => Some(expr),
        _ => None,
    }
}

/// The value an `assert` capture block yields: its tail.
fn captured(block: &TirBlock) -> &TirExpr {
    match block.stmts.last().map(|stmt| &stmt.kind) {
        Some(TirStmtKind::Expr(value)) => value,
        _ => unreachable!("a capture ends in its value"),
    }
}

/// Whether evaluating `expr` in `mode` moves an affine value out of the place
/// it names. A `&mut` read through a `&` reads as a `&`, which copies.
fn moves(expr: &TirExpr, mode: OperandMode, facts: &impl TirFacts) -> bool {
    mode == OperandMode::Consume
        && is_place(expr)
        && facts.is_affine(expr.type_id)
        && !(facts.is_mut_ref(expr.type_id) && read_through_shared(expr, facts))
}

fn read_through_shared(expr: &TirExpr, facts: &impl TirFacts) -> bool {
    match &expr.kind {
        TirExprKind::FieldAccess { expr: base, .. } => {
            facts.is_shared_ref(base.type_id) || read_through_shared(base, facts)
        }
        _ => false,
    }
}

/// Whether `expr` reads what the source spells as a place: a place, or a field
/// or dereference reify spells on the way to one. A local reify minted stands
/// for an operand, and binding it took the operand already.
fn names_place(expr: &TirExpr) -> bool {
    match &expr.kind {
        TirExprKind::FieldAccess { expr, .. }
        | TirExprKind::Unary {
            op: TirUnaryOp::Deref,
            expr,
        } => names_place(expr),
        TirExprKind::Local { name, .. } => !is_compiler_minted(name),
        _ => is_place(expr),
    }
}

/// Whether `expr` is a borrow reify spells around the expression the source
/// wrote, at its span: a receiver's `&`. The source's expression is its
/// operand, which the borrow does not take.
fn is_adjustment(expr: &TirExpr) -> bool {
    matches!(&expr.kind, TirExprKind::Unary {
        op: TirUnaryOp::Ref | TirUnaryOp::MutRef,
        expr: operand,
    } if operand.span == expr.span)
}

/// The source positions bodies evaluate where the value is taken, by the span
/// of what is evaluated there: what the move check reads, so that it moves
/// exactly where drop elaboration does.
#[derive(Default)]
pub(crate) struct Consumed {
    /// What [`names_place`] accepts.
    places: IndexSet<Span>,
    /// Every expression, places included.
    values: IndexSet<Span>,
}

impl Consumed {
    /// Whether the place the source spells at `span` is taken.
    pub(crate) fn takes_place(&self, span: Span) -> bool {
        self.places.contains(&span)
    }

    /// Whether the value the source computes at `span` is taken.
    pub(crate) fn takes_value(&self, span: Span) -> bool {
        self.values.contains(&span)
    }

    pub(crate) fn extend(&mut self, other: Consumed) {
        self.places.extend(other.places);
        self.values.extend(other.values);
    }
}

/// Wrap in a [`TirExprKind::Move`] each affine place `body` consumes, where
/// reify spelled none: what drop elaboration reads. Answers where `body`
/// takes a value.
pub(crate) fn mark_moves(body: &mut TirBlock, facts: &impl TirFacts) -> Consumed {
    let mut walk = TirModeWalk::new(facts);
    walk.valued_block(body, OperandMode::Consume);
    let mut wrap = Wrap(walk.wrapped);
    if !wrap.0.is_empty() {
        wrap.walk_block(body);
    }
    walk.taken
}

/// [`mark_moves`] for an expression evaluated where no body is: a default or
/// a global's initializer.
pub(crate) fn mark_value_moves(value: &mut TirExpr, facts: &impl TirFacts) {
    let mut walk = TirModeWalk::new(facts);
    walk.expr(value, OperandMode::Consume);
    let mut wrap = Wrap(walk.wrapped);
    if !wrap.0.is_empty() {
        wrap.visit_expr(value);
    }
}

/// The places a walk found consumed, by identity: the walk holds the body by
/// reference, and these are wrapped once it lets go.
struct Wrap(IndexSet<*const TirExpr>);

impl TirMutVisitor for Wrap {
    fn visit_expr(&mut self, expr: &mut TirExpr) {
        if self.0.contains(&(&raw const *expr)) {
            let place = std::mem::replace(
                expr,
                TirExpr::new(TirExprKind::Unit, expr.type_id, expr.span),
            );
            *expr = place.moved();
        } else {
            self.walk_expr(expr);
        }
    }
}

#[derive(Clone, Copy)]
enum Position {
    Is(OperandMode),
    Inherit,
    Projection,
    Expected,
}

struct TirModeWalk<'f, F> {
    facts: &'f F,
    /// The affine places consumed where reify spelled no `Move`.
    wrapped: IndexSet<*const TirExpr>,
    taken: Consumed,
    labels: Vec<(String, OperandMode)>,
}

impl<'f, F: TirFacts> TirModeWalk<'f, F> {
    fn new(facts: &'f F) -> Self {
        Self {
            facts,
            wrapped: IndexSet::default(),
            taken: Consumed::default(),
            labels: Vec::new(),
        }
    }

    /// Record `expr` as taken. Taking a field takes from the aggregate holding
    /// it, at the aggregate's own span: a spread reifies to its operand's
    /// fields.
    fn take(&mut self, expr: &TirExpr) {
        if is_place(expr) && !names_place(expr) {
            return;
        }
        if names_place(expr) {
            let mut place = expr;
            loop {
                self.taken.places.insert(place.span);
                let TirExprKind::FieldAccess { expr: base, .. } = &place.kind else {
                    break;
                };
                place = base;
            }
        }
        self.taken.values.insert(expr.span);
    }

    fn labeled(&mut self, label: &str, block: &TirBlock, mode: OperandMode) {
        self.labels.push((label.to_string(), mode));
        self.valued_block(block, mode);
        self.labels.pop();
    }

    fn valued_block(&mut self, block: &TirBlock, mode: OperandMode) {
        let Some((tail, init)) = block.stmts.split_last() else {
            return;
        };
        for stmt in init {
            self.stmt(stmt);
        }
        match &tail.kind {
            TirStmtKind::Expr(e) if !e.marks().discarded => self.expr(e, self.tail(e, mode)),
            TirStmtKind::If {
                condition,
                then_block,
                else_block,
            } => self.branches(condition, then_block, else_block.as_deref(), mode),
            TirStmtKind::LabeledBlock { label, block } => self.labeled(label, block, mode),
            _ => self.stmt(tail),
        }
    }

    fn tail(&self, value: &TirExpr, mode: OperandMode) -> OperandMode {
        match mode {
            OperandMode::Borrow => self.expected(value),
            OperandMode::Consume => OperandMode::Consume,
        }
    }

    fn stmt(&mut self, stmt: &TirStmt) {
        use OperandMode::Consume;
        match &stmt.kind {
            TirStmtKind::Let { value, .. } => {
                if let Some(value) = value {
                    self.expr(value, Consume);
                }
            }
            TirStmtKind::LetDestructure { value, .. } => self.expr(value, self.expected(value)),
            TirStmtKind::Expr(e) if e.marks().discarded => self.expr(e, OperandMode::Borrow),
            TirStmtKind::Expr(e) | TirStmtKind::TaskReturn { value: e } => self.expr(e, Consume),
            TirStmtKind::Return { value } => {
                if let Some(value) = value {
                    self.expr(value, self.expected(value));
                }
            }
            TirStmtKind::Break { label, value } => {
                if let Some(value) = value {
                    let target = self
                        .labels
                        .iter()
                        .rev()
                        .find(|(l, _)| Some(l) == label.as_ref())
                        .map_or(Consume, |&(_, mode)| mode);
                    self.expr(value, self.tail(value, target));
                }
            }
            TirStmtKind::If {
                condition,
                then_block,
                else_block,
            } => self.branches(condition, then_block, else_block.as_deref(), Consume),
            TirStmtKind::Loop { body } => self.valued_block(body, Consume),
            TirStmtKind::LabeledBlock { label, block } => self.labeled(label, block, Consume),
            TirStmtKind::VariadicForOf { iterable, body, .. } => {
                self.expr(iterable, self.expected(iterable));
                self.valued_block(body, Consume);
            }
            TirStmtKind::Continue => {}
        }
    }

    fn branches(
        &mut self,
        condition: &TirExpr,
        then_block: &TirBlock,
        else_block: Option<&TirBlock>,
        mode: OperandMode,
    ) {
        self.expr(condition, OperandMode::Borrow);
        self.valued_block(then_block, mode);
        if let Some(eb) = else_block {
            self.valued_block(eb, mode);
        }
    }

    /// The scrutinee is consumed as an arm that consumes it is entered; where
    /// none does, as in a `matches`, it is only read.
    fn match_arms(&mut self, scrutinee: &TirExpr, arms: &[TirMatchArm], mode: OperandMode) {
        let scrutinee_mode = if arms.iter().any(|arm| arm.consumes) {
            self.expected(scrutinee)
        } else {
            OperandMode::Borrow
        };
        self.expr(scrutinee, scrutinee_mode);
        for arm in arms {
            if let Some(guard) = &arm.guard {
                self.expr(guard, OperandMode::Borrow);
            }
            self.expr(&arm.body, self.tail(&arm.body, mode));
        }
    }

    fn expected(&self, operand: &TirExpr) -> OperandMode {
        if self.facts.is_mut_ref(operand.type_id) {
            OperandMode::Borrow
        } else {
            OperandMode::Consume
        }
    }

    fn expr(&mut self, expr: &TirExpr, mode: OperandMode) {
        let (inner, mode) = match &expr.kind {
            // A `Move` spells a sugar's consumption where the position alone
            // would borrow: a `for` hands its iterable to an `into_iter(&self)`.
            TirExprKind::Move { expr: inner } => (&**inner, OperandMode::Consume),
            _ if expr.marks().reborrows && self.facts.is_mut_ref(expr.type_id) => {
                (expr, OperandMode::Borrow)
            }
            _ => (expr, mode),
        };
        // Reify spells nodes of their own at the source's spans; one that holds
        // no affine value takes nothing the move check reads.
        if mode == OperandMode::Consume
            && self.facts.is_affine(inner.type_id)
            && !is_adjustment(inner)
        {
            self.take(inner);
        }
        if let TirExprKind::TupleZip { expr: receiver } = &inner.kind
            && names_place(receiver)
            && self.facts.is_affine(receiver.type_id)
        {
            self.take(receiver);
        }
        if is_place(inner) {
            let spelled = matches!(expr.kind, TirExprKind::Move { .. });
            if !spelled && moves(inner, mode, self.facts) {
                self.wrapped.insert(inner);
            }
            return;
        }
        match &inner.kind {
            TirExprKind::Block(block) if inner.marks().transparent => {
                let (tail, init) = block.stmts.split_last().expect("a capture yields a value");
                for stmt in init {
                    self.stmt(stmt);
                }
                let TirStmtKind::Expr(value) = &tail.kind else {
                    unreachable!("a capture ends in its value");
                };
                self.expr(value, mode);
            }
            TirExprKind::Block(block) => self.valued_block(block, mode),
            TirExprKind::LabeledBlock { label, block, .. } => self.labeled(label, block, mode),
            TirExprKind::If {
                condition,
                then_branch,
                else_branch,
            } => self.branches(condition, then_branch, else_branch.as_deref(), mode),
            TirExprKind::Match {
                expr: scrutinee,
                arms,
            } => self.match_arms(scrutinee, arms, mode),
            TirExprKind::Closure { body, .. } => self.expr(body, OperandMode::Consume),
            TirExprKind::WithHandler { bindings, body, .. } => {
                for binding in bindings {
                    self.expr(&binding.handler, self.expected(&binding.handler));
                }
                self.valued_block(body, OperandMode::Consume);
            }
            TirExprKind::VariadicTupleComprehension {
                iterable,
                destructure,
                body,
                ..
            } => {
                self.expr(iterable, OperandMode::Consume);
                for stmt in destructure {
                    self.stmt(stmt);
                }
                self.expr(body, OperandMode::Consume);
            }
            _ => self.operands(inner, mode),
        }
    }

    fn operands(&mut self, expr: &TirExpr, mode: OperandMode) {
        for (operand, position) in positions(expr, self.facts) {
            let operand_mode = match position {
                Position::Is(m) => m,
                Position::Inherit => mode,
                Position::Projection
                    if mode == OperandMode::Consume && self.facts.is_affine(expr.type_id) =>
                {
                    OperandMode::Consume
                }
                Position::Projection => OperandMode::Borrow,
                Position::Expected => self.expected(operand),
            };
            self.expr(operand, operand_mode);
        }
    }
}

fn positions<'e>(expr: &'e TirExpr, facts: &impl TirFacts) -> Vec<(&'e TirExpr, Position)> {
    use OperandMode::{Borrow, Consume};
    let borrow = Position::Is(Borrow);
    let expected = Position::Expected;
    match &expr.kind {
        TirExprKind::GlobalVarSet { value, .. } => vec![(&**value, expected)],
        TirExprKind::Binary { left, right, .. } => vec![(&**left, borrow), (&**right, borrow)],
        TirExprKind::Unary { op, expr } => {
            let position = match op {
                TirUnaryOp::Neg
                | TirUnaryOp::Not
                | TirUnaryOp::BitNot
                | TirUnaryOp::Ref
                | TirUnaryOp::MutRef
                | TirUnaryOp::Deref => borrow,
            };
            vec![(&**expr, position)]
        }
        TirExprKind::Assign { target, value } => vec![(&**target, borrow), (&**value, expected)],
        TirExprKind::Cast { expr, .. }
        | TirExprKind::TupleSpread { expr }
        | TirExprKind::Widen { value: expr } => vec![(&**expr, Position::Inherit)],
        // The view stands where its value would, and reads a `&mut` through.
        TirExprKind::ListViewOf { value, .. } => vec![(&**value, expected)],
        TirExprKind::Call { func, args, .. } => {
            // `is_moved` tests the place it reads; taking it would empty it.
            let position = if func.is_builtin_named("is_moved") {
                borrow
            } else {
                expected
            };
            args.iter()
                .map(|CallArg { expr, .. }| (expr, position))
                .collect()
        }
        TirExprKind::CmRawCall { args, .. } => args.iter().map(|arg| (arg, expected)).collect(),
        TirExprKind::IndirectCall { callee, args } => std::iter::once((&**callee, borrow))
            .chain(args.iter().map(|arg| (arg, expected)))
            .collect(),
        TirExprKind::FieldAccess { expr, .. } | TirExprKind::VariantPayload { expr, .. } => {
            vec![(&**expr, Position::Projection)]
        }
        TirExprKind::Index { expr, index } => vec![(&**expr, borrow), (&**index, borrow)],
        TirExprKind::StructLiteral { fields, .. } => {
            let position = if facts.is_template(expr.type_id) {
                borrow
            } else {
                expected
            };
            fields
                .iter()
                .map(|field| (&field.value, position))
                .collect()
        }
        TirExprKind::TupleLiteral { elements } | TirExprKind::ArrayLiteral { elements } => {
            elements.iter().map(|el| (el, expected)).collect()
        }
        // Its expansion moves each cell out of the receiver itself, which
        // [`TirModeWalk::expr`] records as taken.
        TirExprKind::TupleZip { expr } => vec![(&**expr, borrow)],
        TirExprKind::TupleLen { expr }
        | TirExprKind::VariantTag { expr }
        | TirExprKind::VariantTest { expr, .. } => vec![(&**expr, borrow)],
        TirExprKind::TypePackExpansion { call_expr, .. } => {
            vec![(&**call_expr, Position::Is(Consume))]
        }
        TirExprKind::VariantConstruct { payload, .. } => {
            payload.iter().map(|p| (&**p, expected)).collect()
        }
        TirExprKind::IntLiteral { .. }
        | TirExprKind::FloatLiteral { .. }
        | TirExprKind::BoolLiteral(_)
        | TirExprKind::CharLiteral(_)
        | TirExprKind::StringLiteral(_)
        | TirExprKind::BytesLiteral(_)
        | TirExprKind::Null
        | TirExprKind::Unit
        | TirExprKind::Local { .. }
        | TirExprKind::Capture { .. }
        | TirExprKind::FuncRef { .. }
        | TirExprKind::GlobalVarGet { .. }
        | TirExprKind::EnumConstruct { .. }
        | TirExprKind::Move { .. }
        | TirExprKind::Block(_)
        | TirExprKind::If { .. }
        | TirExprKind::Match { .. }
        | TirExprKind::LabeledBlock { .. }
        | TirExprKind::Closure { .. }
        | TirExprKind::WithHandler { .. }
        | TirExprKind::VariadicTupleComprehension { .. } => Vec::new(),
    }
}
