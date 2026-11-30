//! Split `if a && b { … }` with no `else` into `if a { if b { … } }`.
//!
//! `&&` stays one `Binary` node through NIR, and WIR lowers it to a value,
//! `if (if a { b } else { 0 }) { … }`. Cranelift does not thread a branch on a
//! value built from constants, so the `false` of `a` is materialized and tested
//! again. With no `else` the nested form duplicates nothing. A `b` that is pure,
//! cannot trap and is no larger than WIR speculates is left alone: WIR turns
//! that `&&` into a branchless `a & b`.

use crate::nir::NirBinaryOp;
use crate::nir_arena::{BlockId, ExprId, ExprKind, NodeRef, Operand, StmtKind};
use crate::nir_engine::{Engine, Rule, visit_every_body};
use crate::nir_package::NirPackage;
use crate::parallel::Executor;
use crate::token::Span;
use crate::wir_optimize::SPECULATED_ARM_NODES;

use super::arena_query::is_pure_nontrapping_operand_typed;

pub fn split_and_conditions(project: &mut NirPackage, exec: &Executor) -> bool {
    visit_every_body(project, exec, |engine| {
        engine.run(&[&SplitAndConditionRule])
    })
}

struct SplitAndConditionRule;

/// The operands of `condition` when it is an `a && b` worth branching on.
fn split(engine: &Engine, condition: Operand) -> Option<(Operand, Operand)> {
    let ExprKind::Binary {
        op: NirBinaryOp::And,
        left,
        right,
    } = engine.body.exprs[condition.as_expr()?].kind
    else {
        return None;
    };
    let branchless =
        is_pure_nontrapping_operand_typed(engine.body, right, Some(engine.type_table()))
            && nodes_within(engine, right, SPECULATED_ARM_NODES);
    (!branchless).then_some((left, right))
}

/// Whether `op` holds at most `budget` expressions and values.
fn nodes_within(engine: &Engine, op: Operand, budget: u32) -> bool {
    let Some(root) = op.as_expr() else {
        return true;
    };
    let mut count = 0;
    engine
        .body
        .for_each_node_under(NodeRef::Expr(root), |node| {
            count += 1;
            engine.body.for_each_operand(node, |o| {
                if o.as_value().is_some() {
                    count += 1;
                }
            });
        });
    count <= budget
}

/// `{ if right { then } }`, the block the outer `if` on `left` takes.
fn inner_if(engine: &mut Engine, right: Operand, then_block: BlockId, span: Span) -> BlockId {
    let inner = engine.alloc_stmt(
        StmtKind::If {
            condition: right,
            then_block,
            else_block: None,
        },
        span,
    );
    engine.alloc_block(vec![inner], span)
}

impl Rule for SplitAndConditionRule {
    fn apply_expr(&self, engine: &mut Engine, id: ExprId) -> bool {
        let ExprKind::If {
            condition,
            then_branch,
            else_branch: None,
        } = engine.body.exprs[id].kind
        else {
            return false;
        };
        let Some((left, right)) = split(engine, condition) else {
            return false;
        };
        let span = engine.body.exprs[id].span;
        let then_branch = inner_if(engine, right, then_branch, span);
        engine.replace_expr_kind(
            id,
            ExprKind::If {
                condition: left,
                then_branch,
                else_branch: None,
            },
        );
        true
    }

    fn apply_block(&self, engine: &mut Engine, block: BlockId) -> bool {
        let mut stmts = engine.body.blocks[block].stmts.clone();
        let mut changed = false;
        for s in &mut stmts {
            let StmtKind::If {
                condition,
                then_block,
                else_block: None,
            } = engine.body.stmts[*s].kind
            else {
                continue;
            };
            let Some((left, right)) = split(engine, condition) else {
                continue;
            };
            let span = engine.body.stmts[*s].span;
            let then_block = inner_if(engine, right, then_block, span);
            *s = engine.alloc_stmt(
                StmtKind::If {
                    condition: left,
                    then_block,
                    else_block: None,
                },
                span,
            );
            changed = true;
        }
        if changed {
            engine.set_block_stmts(block, stmts);
        }
        changed
    }
}
