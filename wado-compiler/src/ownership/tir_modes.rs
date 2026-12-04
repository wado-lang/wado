//! The modes of a body's TIR: whether each expression it evaluates takes
//! ownership of its value. Reify spells every receiver adjustment, reborrow
//! and synthesized operand, so a position here is the node's own rather than a
//! sugar's reading of it.

use super::OperandMode;
use crate::tir::{
    CallArg, TirBlock, TirExpr, TirExprKind, TirMatchArm, TirStmt, TirStmtKind, TirUnaryOp, TypeId,
};

/// What the modes of a body read from its types.
pub(crate) trait TirFacts {
    /// Whether a value of `ty` is move-only.
    fn is_affine(&self, ty: TypeId) -> bool;
    /// Whether `ty` is a `&mut`.
    fn is_mut_ref(&self, ty: TypeId) -> bool;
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

/// A node whose mode the walk decided.
pub(crate) trait ModeVisitor {
    /// `expr` is evaluated in `mode`; `moved` says whether reify wrapped it in
    /// a [`TirExprKind::Move`].
    fn decided(&mut self, expr: &TirExpr, mode: OperandMode, moved: bool);
}

#[derive(Clone, Copy)]
enum Position {
    Is(OperandMode),
    Inherit,
    Projection,
    Expected,
}

pub(crate) struct TirModeWalk<'f, F, V> {
    facts: &'f F,
    visitor: V,
    labels: Vec<(String, OperandMode)>,
    stack: Vec<String>,
}

impl<'f, F: TirFacts, V: ModeVisitor> TirModeWalk<'f, F, V> {
    pub(crate) fn new(facts: &'f F, visitor: V) -> Self {
        Self {
            facts,
            visitor,
            labels: Vec::new(),
            stack: Vec::new(),
        }
    }

    pub(crate) fn into_visitor(self) -> V {
        self.visitor
    }

    pub(crate) fn body(&mut self, body: &TirBlock) {
        self.valued_block(body, OperandMode::Consume);
    }

    pub(crate) fn value(&mut self, expr: &TirExpr) {
        self.expr(expr, OperandMode::Consume);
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
            TirStmtKind::Expr(e) => self.expr(e, self.tail(e, mode)),
            TirStmtKind::If {
                condition,
                then_block,
                else_block,
            } => self.branches(condition, then_block, else_block.as_ref(), mode),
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
                    let mode = if value.marks().stated {
                        self.expected(value)
                    } else {
                        Consume
                    };
                    self.expr(value, mode);
                }
            }
            TirStmtKind::LetDestructure { value, .. } => self.expr(value, self.expected(value)),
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
            } => self.branches(condition, then_block, else_block.as_ref(), Consume),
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
        // A `Move` spells a sugar's consumption where the position alone would
        // borrow: a `for` hands its iterable to an `into_iter(&self)`.
        if matches!(expr.kind, TirExprKind::Move { .. }) && mode == OperandMode::Borrow {
            crate::compiler_trace!(
                "tir_modes",
                "sugar-move {}:{} {:?}",
                expr.span.line,
                expr.span.column,
                self.stack
            );
        }
        let (inner, moved, mode) = match &expr.kind {
            TirExprKind::Move { expr: inner } => (&**inner, true, OperandMode::Consume),
            _ => (expr, false, mode),
        };
        self.visitor.decided(inner, mode, moved);
        if is_place(inner) {
            return;
        }
        self.stack.push(format!(
            "{:?}/{mode:?}/{}",
            std::mem::discriminant(&inner.kind),
            match &inner.kind {
                TirExprKind::Unary { op, .. } => format!("{op:?}"),
                TirExprKind::Call { func, .. } => func.name.clone(),
                _ => String::new(),
            }
        ));
        self.expr_inner(inner, mode);
        self.stack.pop();
    }

    fn expr_inner(&mut self, inner: &TirExpr, mode: OperandMode) {
        match &inner.kind {
            TirExprKind::Block(block) => self.valued_block(block, mode),
            TirExprKind::LabeledBlock { label, block, .. } => self.labeled(label, block, mode),
            TirExprKind::If {
                condition,
                then_branch,
                else_branch,
            } => self.branches(condition, then_branch, else_branch.as_ref(), mode),
            TirExprKind::Match { expr: scrutinee, arms } => self.match_arms(scrutinee, arms, mode),
            TirExprKind::Closure { body, .. } => self.expr(body, OperandMode::Consume),
            TirExprKind::WithHandler { bindings, body, .. } => {
                for binding in bindings {
                    self.expr(&binding.handler, OperandMode::Consume);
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
        | TirExprKind::ListViewOf { value: expr, .. }
        | TirExprKind::Widen { value: expr } => vec![(&**expr, Position::Inherit)],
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
            fields.iter().map(|field| (&field.value, position)).collect()
        }
        TirExprKind::TupleLiteral { elements } | TirExprKind::ArrayLiteral { elements } => {
            elements.iter().map(|el| (el, expected)).collect()
        }
        TirExprKind::TupleZip { expr } => vec![(&**expr, Position::Is(Consume))],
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
