//! Whether control reaches past a TIR construct, for reify, drop elaboration
//! and the affine move check. `elaborator::flow` answers it of source.
//!
//! Evaluating an expression ends its path when the expression is of type `!`
//! (or a newtype over it), or when an operand it always evaluates does, so
//! `show(panic("x"))` and `1 + panic("x")` end it as `panic("x")` does. A loop
//! is left only by an unlabeled `break` it binds: a labeled one lands past the
//! block it names, never right after the loop. A `break` no path reaches leaves
//! nothing.

use crate::tir::{ExitScope, TirBlock, TirExpr, TirExprKind, TirStmt, TirStmtKind};
use crate::tir_visitor::TirRefVisitor;
use crate::type_table::TypeTable;

/// Whether every control path through `block` exits before reaching its end.
pub(crate) fn tir_block_always_exits(tt: &TypeTable, block: &TirBlock) -> bool {
    !Paths::new(tt).block(block)
}

/// Whether control never reaches past `stmt`.
pub(crate) fn tir_stmt_always_exits(tt: &TypeTable, stmt: &TirStmt) -> bool {
    !Paths::new(tt).stmt(stmt)
}

/// Whether evaluating `expr` never completes.
pub(crate) fn tir_expr_always_exits(tt: &TypeTable, expr: &TirExpr) -> bool {
    !Paths::new(tt).expr(expr)
}

/// Walks the paths through a region once. Each method answers whether control
/// reaches past what it is given, and walks nothing no path reaches.
struct Paths<'a> {
    tt: &'a TypeTable,
    /// The loops and labeled blocks entered, innermost last.
    targets: Vec<Target<'a>>,
    /// Whether a path reaches a `break` out of the region.
    breaks_out: bool,
}

struct Target<'a> {
    /// `None` for a loop.
    label: Option<&'a str>,
    /// Whether a path reaches a `break` to it.
    broken: bool,
}

impl<'a> Paths<'a> {
    fn new(tt: &'a TypeTable) -> Self {
        Self {
            tt,
            targets: Vec::new(),
            breaks_out: false,
        }
    }

    fn block(&mut self, block: &'a TirBlock) -> bool {
        block.stmts.iter().all(|stmt| self.stmt(stmt))
    }

    fn stmt(&mut self, stmt: &'a TirStmt) -> bool {
        match &stmt.kind {
            TirStmtKind::Let { value, .. } => self.optional(value.as_ref()),
            // A projection goes on past its `yield`.
            TirStmtKind::LetDestructure { value, .. }
            | TirStmtKind::Expr(value)
            | TirStmtKind::Yield { value, .. }
            | TirStmtKind::TaskReturn { value } => self.expr(value),
            TirStmtKind::LeaveWalk { .. } => true,
            TirStmtKind::Return { value } => {
                self.optional(value.as_ref());
                false
            }
            TirStmtKind::Break { label, value } => {
                if self.optional(value.as_ref()) {
                    self.break_to(label.as_deref());
                }
                false
            }
            TirStmtKind::Continue => false,
            TirStmtKind::If {
                condition,
                then_block,
                else_block,
            } => self.branch(condition, then_block, else_block.as_deref()),
            TirStmtKind::Loop { body } => self.within(None, body).1,
            // The call's type is an element's. A walk of `!` yields none, and
            // goes on past the loop.
            TirStmtKind::WalkLoop { call, body, .. } => self.completes(call) && self.turns(body),
            // A tuple may have no element.
            TirStmtKind::VariadicForOf { iterable, body, .. } => {
                self.expr(iterable) && self.turns(body)
            }
            TirStmtKind::LabeledBlock { label, block } => self.labeled(label, block),
        }
    }

    fn expr(&mut self, expr: &'a TirExpr) -> bool {
        self.completes(expr) && !self.tt.is_never(expr.type_id)
    }

    /// [`Self::expr`], its own type aside.
    fn completes(&mut self, expr: &'a TirExpr) -> bool {
        match &expr.kind {
            TirExprKind::GlobalVarSet { value: inner, .. }
            | TirExprKind::Unary { expr: inner, .. }
            | TirExprKind::Convert { expr: inner, .. }
            | TirExprKind::Reinterpret { expr: inner }
            | TirExprKind::Move { expr: inner }
            | TirExprKind::ListViewOf { value: inner, .. }
            | TirExprKind::Widen { value: inner }
            | TirExprKind::FieldAccess { expr: inner, .. }
            | TirExprKind::TupleSpread { expr: inner }
            | TirExprKind::TupleZip { expr: inner }
            | TirExprKind::VariantTag { expr: inner }
            | TirExprKind::VariantTest { expr: inner, .. }
            | TirExprKind::VariantPayload { expr: inner, .. } => self.expr(inner),
            TirExprKind::Binary { left, op, right } => {
                self.expr(left) && (self.expr(right) || op.is_short_circuit())
            }
            TirExprKind::Assign {
                target: left,
                value: right,
            }
            | TirExprKind::Index {
                expr: left,
                index: right,
            } => self.expr(left) && self.expr(right),
            TirExprKind::Call { args, .. } => args.iter().all(|arg| self.expr(&arg.expr)),
            TirExprKind::CmRawCall { args, .. } => args.iter().all(|arg| self.expr(arg)),
            TirExprKind::IndirectCall { callee, args } => {
                self.expr(callee) && args.iter().all(|arg| self.expr(arg))
            }
            TirExprKind::Block(block) | TirExprKind::WithContext { body: block, .. } => {
                self.block(block)
            }
            TirExprKind::LabeledBlock { label, block, .. } => self.labeled(label, block),
            TirExprKind::If {
                condition,
                then_branch,
                else_branch,
            } => self.branch(condition, then_branch, else_branch.as_deref()),
            TirExprKind::Match { expr, arms } => {
                self.expr(expr)
                    && arms.iter().fold(false, |past, arm| {
                        let taken = self.optional(arm.guard.as_ref()) && self.expr(&arm.body);
                        past || taken
                    })
            }
            TirExprKind::StructLiteral { fields, .. } => fields.iter().all(|f| self.expr(&f.value)),
            TirExprKind::TupleLiteral { elements } | TirExprKind::ArrayLiteral { elements } => {
                elements.iter().all(|element| self.expr(element))
            }
            TirExprKind::VariantConstruct { payload, .. } => self.optional(payload.as_deref()),
            TirExprKind::WithHandler { bindings, body, .. } => {
                bindings.iter().all(|b| self.expr(&b.handler)) && self.block(body)
            }
            // The body runs once per element, and a tuple may have none.
            TirExprKind::VariadicTupleComprehension { iterable, body, .. } => {
                self.expr(iterable) && {
                    self.expr(body);
                    true
                }
            }
            // A pack may expand to no call.
            TirExprKind::TypePackExpansion { call_expr, .. } => {
                self.expr(call_expr);
                true
            }
            // `len` reads only the type.
            TirExprKind::TupleLen { .. }
            // A closure's body runs when it is called, not where it is written.
            | TirExprKind::Closure { .. }
            | TirExprKind::IntLiteral { .. }
            | TirExprKind::FloatLiteral { .. }
            | TirExprKind::BoolLiteral(_)
            | TirExprKind::CharLiteral(_)
            | TirExprKind::StringLiteral(_)
            | TirExprKind::BytesLiteral(_)
            | TirExprKind::Null
            | TirExprKind::Unit
            | TirExprKind::Local { .. }
            | TirExprKind::FuncRef { .. }
            | TirExprKind::GlobalVarGet { .. }
            | TirExprKind::Capture { .. }
            | TirExprKind::ContextSlot { .. }
            | TirExprKind::EnumConstruct { .. } => true,
        }
    }

    fn optional(&mut self, expr: Option<&'a TirExpr>) -> bool {
        expr.is_none_or(|expr| self.expr(expr))
    }

    fn branch(
        &mut self,
        condition: &'a TirExpr,
        then_block: &'a TirBlock,
        else_block: Option<&'a TirBlock>,
    ) -> bool {
        if !self.expr(condition) {
            return false;
        }
        let past_then = self.block(then_block);
        let past_else = else_block.is_none_or(|block| self.block(block));
        past_then || past_else
    }

    fn labeled(&mut self, label: &'a str, block: &'a TirBlock) -> bool {
        let (end, broken) = self.within(Some(label), block);
        end || broken
    }

    /// The turns of a loop that may run none.
    fn turns(&mut self, body: &'a TirBlock) -> bool {
        self.within(None, body);
        true
    }

    /// Walks `block` as what a `break` of `label` leaves: whether control
    /// reaches its end, and whether it reaches such a `break`.
    fn within(&mut self, label: Option<&'a str>, block: &'a TirBlock) -> (bool, bool) {
        self.targets.push(Target {
            label,
            broken: false,
        });
        let end = self.block(block);
        let target = self.targets.pop().expect("pushed above");
        (end, target.broken)
    }

    fn break_to(&mut self, label: Option<&str>) {
        match (self.targets.iter_mut().rev()).find(|target| target.label == label) {
            Some(target) => target.broken = true,
            None => self.breaks_out = true,
        }
    }
}

/// Whether `block` holds a `break <label>` that an inner block of the same name
/// does not take.
pub(crate) fn tir_breaks_to(block: &TirBlock, label: &str) -> bool {
    let mut probe = TirBreakSearch {
        label,
        found: false,
    };
    probe.visit_block(block);
    probe.found
}

/// Whether evaluating `expr` may leave it otherwise than by completing or
/// trapping.
pub(crate) fn tir_expr_may_leave(tt: &TypeTable, expr: &TirExpr) -> bool {
    let mut finder = ExitFinder::new(tt);
    finder.visit_expr(expr);
    finder.found
}

/// Whether every path through the `!` statement `stmt` traps: none holds a
/// `return`, a `break` / `continue` leaving `stmt`, or a loop no `break`
/// leaves.
pub(crate) fn tir_stmt_traps(tt: &TypeTable, stmt: &TirStmt) -> bool {
    let mut finder = ExitFinder::new(tt);
    finder.visit_stmt(stmt);
    !finder.found
}

/// Searches a region for what ends it other than its own end or a trap.
struct ExitFinder<'a> {
    tt: &'a TypeTable,
    scope: ExitScope,
    found: bool,
}

impl<'a> ExitFinder<'a> {
    fn new(tt: &'a TypeTable) -> Self {
        ExitFinder {
            tt,
            scope: ExitScope::default(),
            found: false,
        }
    }

    fn within_label(&mut self, label: &str, block: &TirBlock) {
        self.scope.enter_label(label);
        self.visit_block(block);
        self.scope.leave_label();
    }

    /// Whether a `break` in the loop body `body` leaves the loop.
    fn breaks_out(&self, body: &TirBlock) -> bool {
        let mut paths = Paths::new(self.tt);
        paths.block(body);
        paths.breaks_out
    }
}

impl TirRefVisitor for ExitFinder<'_> {
    fn visit_stmt(&mut self, stmt: &TirStmt) {
        self.found |= self.scope.exits(&stmt.kind);
        match &stmt.kind {
            TirStmtKind::Loop { body } if !self.breaks_out(body) => self.found = true,
            TirStmtKind::Loop { .. }
            | TirStmtKind::WalkLoop { .. }
            | TirStmtKind::VariadicForOf { .. } => {
                let (entry, body) = stmt.kind.as_loop().expect("each is a loop");
                if let Some(entry) = entry {
                    self.visit_expr(entry);
                }
                self.scope.enter_loop();
                self.visit_block(body);
                self.scope.leave_loop();
            }
            TirStmtKind::LabeledBlock { label, block } => self.within_label(label, block),
            TirStmtKind::LeaveWalk { .. } => {
                unreachable!("only code whose drops are not elaborated yet is asked about")
            }
            TirStmtKind::Let { .. }
            | TirStmtKind::Expr(_)
            | TirStmtKind::Return { .. }
            | TirStmtKind::Yield { .. }
            | TirStmtKind::TaskReturn { .. }
            | TirStmtKind::If { .. }
            | TirStmtKind::Break { .. }
            | TirStmtKind::Continue
            | TirStmtKind::LetDestructure { .. } => self.walk_stmt(stmt),
        }
    }

    fn visit_expr(&mut self, expr: &TirExpr) {
        if let TirExprKind::LabeledBlock { label, block, .. } = &expr.kind {
            self.within_label(label, block);
        } else {
            self.walk_expr_in_frame(expr);
        }
    }
}

/// Searches for a `break` to the labeled block `label` names.
struct TirBreakSearch<'a> {
    label: &'a str,
    found: bool,
}

impl TirRefVisitor for TirBreakSearch<'_> {
    fn visit_stmt(&mut self, stmt: &TirStmt) {
        match &stmt.kind {
            TirStmtKind::Break {
                label: Some(label), ..
            } if label == self.label => self.found = true,
            TirStmtKind::LabeledBlock { label, .. } if label == self.label => {}
            _ => self.walk_stmt(stmt),
        }
    }

    fn visit_expr(&mut self, expr: &TirExpr) {
        match &expr.kind {
            TirExprKind::LabeledBlock { label, .. } if label == self.label => {}
            _ => self.walk_expr_in_frame(expr),
        }
    }
}
