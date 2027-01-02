//! Control-flow analyses for missing-return diagnosis (WEP 2026-05-26): walks
//! over the parsed AST reading types from `TypeAnnotations::expression_types`,
//! so the body walk answers them without a `TirBlock` to read.
//! Both the diagnostic point and reify's closure return-type derivation build a
//! [`CtrlFlowCtx`] and dispatch to the same free functions, arm for arm. Whether
//! control reaches past a construct is [`super::flow`]'s to answer.

use crate::ast::{self, AstVisitor};
use crate::name::RefKind;
use crate::tir::TypeId;
use crate::token::Span;
use crate::type_table::TypeTable;

use super::flow::{Body, ExprFacts, block_always_exits};
use super::sem::types::TypeAnnotations;
use super::types::LoopJump;
use super::tysys::TypeSystem;
use crate::ast::AstId;
use crate::tir::agree_branch_types;

/// Lookup context for AST control-flow walks. Holds the recorded types, and the
/// declarations they name; `expression_types` is keyed by globally-unique
/// `AstId`, so no module qualifier is needed.
#[derive(Clone, Copy)]
pub(super) struct CtrlFlowCtx<'a> {
    pub(super) types: &'a TypeAnnotations,
    pub(super) tysys: &'a TypeSystem,
}

impl CtrlFlowCtx<'_> {
    fn type_of(&self, expr: &ast::Expr) -> Option<TypeId> {
        self.type_of_id(expr.id())
    }

    /// [`TypeAnnotations::handed_on_type`].
    pub(super) fn type_of_id(&self, id: AstId) -> Option<TypeId> {
        self.types.handed_on_type(id)
    }
}

impl ExprFacts for CtrlFlowCtx<'_> {
    fn is_never(&self, expr: &ast::Expr) -> bool {
        self.types
            .is_never(&self.tysys.type_table.borrow(), expr.id())
    }

    fn loops_over_walk(&self, for_of: &ast::ForOfStmt) -> bool {
        self.types.loops_over_walk(for_of.id)
    }

    fn walks_in_place(&self, for_of: &ast::ForOfStmt) -> bool {
        self.types.walks_in_place(for_of.id)
    }

    fn lends(&self, expr: &ast::Expr) -> Option<RefKind> {
        self.tysys.lends(
            expr,
            |id| self.types.lent_names.get(&id).copied(),
            |id| self.types.method_dispatch.get(&id)?.method_def,
            |id| self.types.static_method_dispatch.get(&id)?.answer.def(),
        )
    }

    fn receiver_lend(&self, call: &ast::MethodCallExpr) -> Option<RefKind> {
        self.types.receiver_lend(call.id)
    }

    fn defaults_run_nothing(&self, expr: &ast::Expr) -> bool {
        self.types.defaults_run_nothing(expr.id())
    }
}

/// Result type of `block` — its trailing expression's type, or `Unit`, or
/// `Never` where it yields no value and no path reaches its end. The AST
/// mirror of [`crate::tir::block_result_type`], reading
/// `expression_types[(module, id)]` so a block's value type needs no body TIR.
/// An indefinite type is answered as it is: an unresolved-`null` tail stays
/// `Option<!>`, which its caller must see to type the branch.
pub(super) fn block_result_type(ctx: CtrlFlowCtx<'_>, block: &ast::Block) -> TypeId {
    let tail = block
        .stmts
        .last()
        .and_then(|s| match s {
            ast::Stmt::Expr(e) => ctx.type_of(&e.expr),
            // A trailing `match` lowers to `TirStmtKind::Expr(match)`, so its
            // recorded type is the block's value (the body walk records
            // `match.id` for both stmt-position and trailing-with-expected
            // matches). `Stmt::Match` is an AST surface for the expression
            // form, so it is read like one.
            ast::Stmt::Match(m) => ctx.type_of_id(m.id),
            // A value-position `if` records its type as a `match` does. A
            // statement's is its branches' agreement, which says whether it
            // diverges.
            ast::Stmt::If(if_stmt) => ctx.type_of_id(if_stmt.id).or_else(|| {
                let else_block = if_stmt.else_block.as_ref()?;
                let (then_type, else_type) = (
                    block_result_type(ctx, &if_stmt.then_block),
                    block_result_type(ctx, else_block),
                );
                agree_branch_types(&ctx.tysys.type_table.borrow(), then_type, else_type)
            }),
            _ => None,
        })
        .unwrap_or(TypeTable::UNIT);
    if tail == TypeTable::UNIT && block_always_exits(&ctx, block) {
        TypeTable::NEVER
    } else {
        tail
    }
}

/// Spans of unresolved-`null` tail values in `expr` whose recorded type
/// still contains UNKNOWN. AST mirror of `patch_unresolved_null` (which
/// mutated the built TIR's `null.type_id`): only the *tail* positions are
/// walked (block tails, `if`/`match` arms), and a tail `null` that cannot
/// fit a non-`Option` result type is collected for the caller to report.
/// The TIR-mutation half was dead (reify rebuilds the `null` from its
/// `expected_type`), so only the diagnostic survives.
pub(super) fn collect_unresolved_null_tails(
    ctx: CtrlFlowCtx<'_>,
    expr: &ast::Expr,
    out: &mut Vec<Span>,
) {
    match expr {
        ast::Expr::Literal(lit) if matches!(lit.value, ast::Literal::Null) => {
            if ctx
                .type_of_id(lit.id)
                .is_some_and(|t| ctx.tysys.type_table.borrow().is_indefinite(t))
            {
                out.push(lit.span);
            }
        }
        ast::Expr::Block(block) => collect_unresolved_null_tails_in_block(ctx, block, out),
        ast::Expr::If(if_expr) => {
            collect_unresolved_null_tails_in_block(ctx, &if_expr.then_block, out);
            if let Some(eb) = &if_expr.else_block {
                collect_unresolved_null_tails_in_block(ctx, eb, out);
            }
        }
        ast::Expr::Match(m) => {
            for arm in &m.arms {
                collect_unresolved_null_tails(ctx, &arm.body, out);
            }
        }
        _ => {}
    }
}

/// Tail-position helper for [`collect_unresolved_null_tails`], mirroring
/// `patch_unresolved_null_in_block`. A trailing `match` lowers to
/// `TirStmtKind::Expr(match)`, so it is descended here like the expression
/// form.
pub(super) fn collect_unresolved_null_tails_in_block(
    ctx: CtrlFlowCtx<'_>,
    block: &ast::Block,
    out: &mut Vec<Span>,
) {
    match block.stmts.last() {
        Some(ast::Stmt::Expr(e)) => collect_unresolved_null_tails(ctx, &e.expr, out),
        Some(ast::Stmt::Match(m)) => {
            for arm in &m.arms {
                collect_unresolved_null_tails(ctx, &arm.body, out);
            }
        }
        Some(ast::Stmt::If(if_stmt)) => {
            if let Some(eb) = &if_stmt.else_block {
                collect_unresolved_null_tails_in_block(ctx, &if_stmt.then_block, out);
                collect_unresolved_null_tails_in_block(ctx, eb, out);
            }
        }
        _ => {}
    }
}

/// The value of every `return` in a closure's `body`.
pub(super) fn return_values(body: &ast::Expr) -> Vec<&ast::Expr> {
    let mut returns = ReturnValues(Vec::new());
    any_in_tree(Body::Expr(body), &mut returns);
    returns.0
}

struct ReturnValues<'t>(Vec<&'t ast::Expr>);

impl<'t> AstTreeProbe<'t> for ReturnValues<'t> {
    fn check_stmt(&mut self, stmt: &'t ast::Stmt) -> Step {
        if let ast::Stmt::Return(ret) = stmt {
            self.0.extend(&ret.value);
        }
        Step::Descend
    }
}

/// The values every `break <label>: <value>` inside `block` yields, one nested
/// in another's value included, an inner labeled block reusing the name
/// shadowing it.
pub(super) fn break_values<'t>(block: &'t ast::Block, label: &str) -> Vec<&'t ast::Expr> {
    let mut probe = BreakValues {
        label,
        values: Vec::new(),
    };
    any_in_tree(Body::Block(block), &mut probe);
    probe.values
}

struct BreakValues<'l, 't> {
    label: &'l str,
    values: Vec<&'t ast::Expr>,
}

impl<'t> AstTreeProbe<'t> for BreakValues<'_, 't> {
    fn check_stmt(&mut self, stmt: &'t ast::Stmt) -> Step {
        match stmt {
            ast::Stmt::Break(b) if b.label_name() == Some(self.label) => {
                self.values.extend(b.value.as_deref());
                Step::Descend
            }
            ast::Stmt::LabeledBlock(lb) if lb.label.name == self.label => Step::Skip,
            _ => Step::Descend,
        }
    }

    fn check_expr(&mut self, expr: &'t ast::Expr) -> Step {
        match expr {
            ast::Expr::LabeledBlock(lb) if lb.label.name == self.label => Step::Skip,
            _ => Step::Descend,
        }
    }
}

/// Per-node decision for [`any_in_tree`].
#[derive(Clone, Copy)]
enum Step {
    /// Predicate matched — short-circuit and return `true`.
    Match,
    /// Not matched here, and do not descend into children.
    Skip,
    /// Not matched here; continue descending into children.
    Descend,
    /// A loop that binds what is searched for, so descend only into what it
    /// runs ahead of its first turn.
    LoopEntry,
}

/// `'t` is the tree's own lifetime, so a probe may keep what it visits.
trait AstTreeProbe<'t> {
    fn check_stmt(&mut self, stmt: &'t ast::Stmt) -> Step;
    fn check_expr(&mut self, _expr: &'t ast::Expr) -> Step {
        Step::Descend
    }
}

/// Whether `probe` matches anywhere in `body`. The walk stops at a closure
/// body and at a local item, which have control flow of their own.
fn any_in_tree<'t, P: AstTreeProbe<'t>>(body: Body<'t>, probe: &mut P) -> bool {
    let mut search = Search {
        probe,
        found: false,
    };
    match body {
        Body::Block(block) => search.visit_block(block),
        Body::Expr(expr) => search.visit_expr(expr),
    }
    search.found
}

struct Search<'p, P> {
    probe: &'p mut P,
    found: bool,
}

impl<'t, P: AstTreeProbe<'t>> AstVisitor<'t> for Search<'_, P> {
    fn visit_stmt(&mut self, stmt: &'t ast::Stmt) {
        if self.found {
            return;
        }
        match self.probe.check_stmt(stmt) {
            Step::Match => self.found = true,
            Step::Skip => {}
            Step::Descend => ast::walk_stmt(self, stmt),
            Step::LoopEntry => ast::walk_loop_entry(self, stmt),
        }
    }

    fn visit_expr(&mut self, expr: &'t ast::Expr) {
        if self.found {
            return;
        }
        match self.probe.check_expr(expr) {
            Step::Match => self.found = true,
            Step::Skip => {}
            Step::Descend if matches!(expr, ast::Expr::Closure(_)) => {}
            Step::Descend => ast::walk_expr(self, expr),
            Step::LoopEntry => unreachable!("a loop is a statement"),
        }
    }

    fn visit_item(&mut self, _item: &'t ast::Item) {}
}

/// Whether the body names its result anywhere. The walk stops at a closure
/// body, which is a function of its own and where `task return` is rejected.
pub(super) fn block_delivers(block: &ast::Block) -> bool {
    any_in_tree(Body::Block(block), &mut TaskReturnPresent)
}

struct TaskReturnPresent;

impl AstTreeProbe<'_> for TaskReturnPresent {
    fn check_stmt(&mut self, stmt: &ast::Stmt) -> Step {
        match stmt {
            ast::Stmt::TaskReturn(_) => Step::Match,
            _ => Step::Descend,
        }
    }
}

/// Searches for an unlabeled `break` / `continue` that no loop binds. A loop
/// binds every such jump in its turns.
struct UnboundLoopJump {
    found: Option<(LoopJump, Span)>,
}

impl AstTreeProbe<'_> for UnboundLoopJump {
    fn check_stmt(&mut self, stmt: &ast::Stmt) -> Step {
        match stmt {
            ast::Stmt::Break(b) if b.label.is_none() => {
                self.found = Some((LoopJump::Break, b.span));
                Step::Match
            }
            ast::Stmt::Continue(c) => {
                self.found = Some((LoopJump::Continue, c.span));
                Step::Match
            }
            ast::Stmt::Loop(_) | ast::Stmt::While(_) | ast::Stmt::For(_) | ast::Stmt::ForOf(_) => {
                Step::LoopEntry
            }
            _ => Step::Descend,
        }
    }
}

/// Kind and span of the first `break` / `continue` in `body` that no enclosing
/// loop binds. WIR panics on one, so it has to be rejected here.
pub(super) fn find_unbound_loop_jump(body: Body<'_>) -> Option<(LoopJump, Span)> {
    let mut probe = UnboundLoopJump { found: None };
    any_in_tree(body, &mut probe);
    probe.found
}
