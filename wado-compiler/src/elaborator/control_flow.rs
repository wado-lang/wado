//! Control-flow analyses for missing-return diagnosis (WEP 2026-05-26): walks
//! over the parsed AST reading types from `TypeAnnotations::expression_types`,
//! so the body walk answers them without a `TirBlock` to read.
//! Both the diagnostic point and reify's closure return-type derivation build a
//! [`CtrlFlowCtx`] and dispatch to the same free functions, arm for arm. Whether
//! control reaches past a construct is [`super::flow`]'s to answer.

use std::cell::RefCell;

use crate::ast::{self, AstVisitor};
use crate::tir::TypeId;
use crate::token::Span;
use crate::type_table::TypeTable;

use super::flow::{ExprTypes, block_always_exits};
use super::sem::types::TypeAnnotations;
use super::types::LoopJump;
use crate::ast::AstId;
use crate::tir::agree_branch_types;

/// Lookup context for AST control-flow walks. Holds the recorded types;
/// `expression_types` is keyed by globally-unique `AstId`, so no module
/// qualifier is needed. `type_table` backs the definite-type
/// filter the missing-return walk applies, since `expression_types` records
/// indefinite types too.
#[derive(Clone, Copy)]
pub(super) struct CtrlFlowCtx<'a> {
    pub(super) types: &'a TypeAnnotations,
    pub(super) type_table: &'a RefCell<TypeTable>,
}

impl CtrlFlowCtx<'_> {
    fn type_of(&self, expr: &ast::Expr) -> Option<TypeId> {
        self.type_of_id(expr.id())
    }

    fn type_of_id(&self, id: AstId) -> Option<TypeId> {
        self.types.expression_types.get(&id).copied()
    }

    /// `type_of`, but an indefinite recorded type counts as "no definite type"
    /// (`None`), so an unresolved-`null` return value does not masquerade as a
    /// concrete return type in the missing-return walk.
    fn definite_type_of(&self, expr: &ast::Expr) -> Option<TypeId> {
        self.type_of(expr)
            .filter(|t| !self.type_table.borrow().is_indefinite(*t))
    }
}

impl ExprTypes for CtrlFlowCtx<'_> {
    /// Once a tuple `for-of` is walked, its body's types are in its elements'
    /// overlays. The body is one text, so it diverges there only where it
    /// does for every element.
    fn is_never(&self, expr: &ast::Expr) -> bool {
        let table = self.type_table.borrow();
        if let Some(type_id) = self.type_of(expr) {
            return table.is_never(type_id);
        }
        let mut elements = (self.types)
            .all(|facts| &facts.expression_types, expr.id())
            .peekable();
        elements.peek().is_some() && elements.all(|&type_id| table.is_never(type_id))
    }
}

/// Result type of `block` — its trailing expression's type, or `Unit`, or
/// `Never` where it yields no value and no path reaches its end. The AST
/// mirror of [`crate::tir::block_result_type`], reading
/// `expression_types[(module, id)]` so a block's value type needs no body TIR.
/// Unlike the missing-return walk it does *not* filter an indefinite type: an
/// unresolved-`null` tail stays `Option<!>`, which its caller must see to type
/// the branch.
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
                agree_branch_types(&ctx.type_table.borrow(), then_type, else_type)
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
                .is_some_and(|t| ctx.type_table.borrow().is_indefinite(t))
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

/// Every return statement's value type in `block`, in source order.
pub(super) fn return_types_in_block(ctx: CtrlFlowCtx<'_>, block: &ast::Block) -> Vec<TypeId> {
    let mut out = Vec::new();
    collect_return_types_in_block(ctx, block, &mut out);
    out
}

fn collect_return_types_in_block(ctx: CtrlFlowCtx<'_>, block: &ast::Block, out: &mut Vec<TypeId>) {
    for stmt in &block.stmts {
        collect_return_types_in_stmt(ctx, stmt, out);
    }
}

fn collect_return_types_in_stmt(ctx: CtrlFlowCtx<'_>, stmt: &ast::Stmt, out: &mut Vec<TypeId>) {
    match stmt {
        ast::Stmt::Return(r) => out.extend(match &r.value {
            // The value's type comes from `expression_types`; an ERROR /
            // UNKNOWN-containing type counts as "not recorded" (via
            // `definite_type_of`), so the caller treats this arm as "no
            // return type found" rather than silently fabricating `Unit` and
            // producing a misleading missing-return diagnostic.
            Some(expr) => ctx.definite_type_of(expr),
            None => Some(TypeTable::UNIT),
        }),
        ast::Stmt::If(if_stmt) => {
            collect_return_types_in_block(ctx, &if_stmt.then_block, out);
            if let Some(else_block) = &if_stmt.else_block {
                collect_return_types_in_block(ctx, else_block, out);
            }
        }
        ast::Stmt::Loop(loop_stmt) => collect_return_types_in_block(ctx, &loop_stmt.body, out),
        ast::Stmt::LabeledBlock(lb) => collect_return_types_in_block(ctx, &lb.block, out),
        ast::Stmt::Expr(e) => collect_return_types_in_expr(ctx, &e.expr, out),
        // Top-level `match` statement — recurse through arms like the
        // expression form; `Stmt::Match` is just an AST surface that
        // lowers to the same TIR shape.
        ast::Stmt::Match(m) => {
            for arm in &m.arms {
                collect_return_types_in_expr(ctx, &arm.body, out);
            }
        }
        ast::Stmt::Let(l) => {
            if let Some(b) = &l.else_block {
                collect_return_types_in_block(ctx, b, out);
            }
        }
        _ => {}
    }
}

fn collect_return_types_in_expr(ctx: CtrlFlowCtx<'_>, expr: &ast::Expr, out: &mut Vec<TypeId>) {
    match expr {
        ast::Expr::Match(m) => {
            for arm in &m.arms {
                collect_return_types_in_expr(ctx, &arm.body, out);
            }
        }
        ast::Expr::Block(block) => collect_return_types_in_block(ctx, block, out),
        ast::Expr::If(if_expr) => {
            collect_return_types_in_block(ctx, &if_expr.then_block, out);
            if let Some(else_block) = &if_expr.else_block {
                collect_return_types_in_block(ctx, else_block, out);
            }
        }
        ast::Expr::LabeledBlock(lb) => collect_return_types_in_block(ctx, &lb.block, out),
        ast::Expr::WithHandler(wh) => collect_return_types_in_block(ctx, &wh.body, out),
        _ => {}
    }
}

/// Spans of `break <label>: null` values inside `block` that cannot fit the
/// labeled block's resolved non-`Option` result type: the `null` tails of each
/// break value whose recorded type is still unresolved.
pub(super) fn collect_unresolved_null_breaks(
    ctx: CtrlFlowCtx<'_>,
    block: &ast::Block,
    label: &str,
) -> Vec<Span> {
    let mut spans = Vec::new();
    for value in break_values(block, label) {
        collect_unresolved_null_tails(ctx, value, &mut spans);
    }
    spans
}

/// The values every `break <label>: <value>` inside `block` yields, one nested
/// in another's value included, an inner labeled block reusing the name
/// shadowing it.
pub(super) fn break_values<'t>(block: &'t ast::Block, label: &str) -> Vec<&'t ast::Expr> {
    let mut probe = BreakValues {
        label,
        values: Vec::new(),
    };
    any_in_tree(block, &mut probe);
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

/// Whether `probe` matches anywhere in `block`. The walk stops at a closure
/// body and at a local item, which have control flow of their own.
fn any_in_tree<'t, P: AstTreeProbe<'t>>(block: &'t ast::Block, probe: &mut P) -> bool {
    let mut search = Search {
        probe,
        found: false,
    };
    search.visit_block(block);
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
    any_in_tree(block, &mut TaskReturnPresent)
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

/// Kind and span of the first `break` / `continue` in `block` that no enclosing
/// loop binds. WIR panics on one, so it has to be rejected here.
pub(super) fn find_unbound_loop_jump(block: &ast::Block) -> Option<(LoopJump, Span)> {
    let mut probe = UnboundLoopJump { found: None };
    any_in_tree(block, &mut probe);
    probe.found
}
