//! A narrowing cast widened again, `x as u16 as u64`, is `x as u64` where a
//! guard holds `x` inside the narrow type's range: the narrowing changes no
//! value, and the mask it lowers to is wasted. The guards are the condition of
//! an enclosing `if` (its negation in the `else`), and an early exit ahead of
//! the cast. Typed serialization narrows a value to the width it writes right
//! after testing that it fits (`if arg <= 0xffff { buf.push_be(arg as u16) }`),
//! and the mask, inlined, can cost the writer its own inlining.
//!
//! `x` is a local bound at most once and written nowhere else, so every guard
//! on the way up read the value the cast reads.

use crate::const_eval::{self, Value};
use crate::nir::{NirBinaryOp, NirUnaryOp};
use crate::nir_arena::{ExprId, ExprKind, NodeRef, Operand, PatKind, StmtId, StmtKind};
use crate::nir_engine::{Engine, Rule};
use crate::nir_value_graph::ValueKind;
use crate::primitive::PrimitiveType;
use crate::tir::TypeId;

use super::arena_query::{
    ancestors, binary_parts, def_dominates, is_loop, local_read, operand_local,
};
use super::condition_implication::{Binds, collect_and_operands, early_exit_condition};
use super::writes::modifies_any_root;

pub(super) struct GuardedNarrowingRule;

impl Rule for GuardedNarrowingRule {
    fn apply_expr(&self, e: &mut Engine, id: ExprId) -> bool {
        let ExprKind::Cast {
            expr: narrowed,
            target_type,
        } = e.body.exprs[id].kind
        else {
            return false;
        };
        let Some(Narrowing { x, narrow, at }) = narrowing(e, narrowed, id) else {
            return false;
        };
        let (Some(local), Some(prim), Some(_)) = (
            operand_local(e.body, x),
            int_prim(e, e.body.operand_type(x)),
            int_prim(e, target_type),
        ) else {
            return false;
        };
        let (Some(fits), Some(holds)) = (narrow.int_range(), prim.int_range()) else {
            return false;
        };
        if fits.0 <= holds.0 && holds.1 <= fits.1 {
            // Not narrowing: a rule of its own.
            return false;
        }
        let Some(Fixed { binding_loop }) = single_assignment(e, local) else {
            return false;
        };
        // Read through a binding, `x` must hold there what it held at the
        // binding: bound before it, so not again between the two.
        if let Some(binding) = at
            && !e.is_param(local)
            && e.local_def(local)
                .is_none_or(|def| !def_dominates(e, def, binding))
        {
            return false;
        }
        let (lo, hi) = guarded_range(e, NodeRef::Expr(id), local, prim, holds, binding_loop);
        if lo < fits.0 || fits.1 < hi {
            return false;
        }
        let x = match (at, x) {
            (Some(_), Operand::Expr(read)) => local_read(e, local, e.body.exprs[read].span),
            (_, x) => x,
        };
        e.replace_expr_kind(
            id,
            ExprKind::Cast {
                expr: x,
                target_type,
            },
        );
        true
    }
}

/// `x as N`, with `N` an integer type.
struct Narrowing {
    x: Operand,
    narrow: PrimitiveType,
    /// The `let` that bound the cast to a local, which `op` reads.
    at: Option<StmtId>,
}

/// `op` as `x as N`, skeleton or promoted, or as a read of a local bound once,
/// ahead of `cast`, to one: an inlined callee takes the narrowed value as a
/// parameter and widens it statements later.
fn narrowing(e: &Engine, op: Operand, cast: ExprId) -> Option<Narrowing> {
    if let Some(local) = operand_local(e.body, op) {
        let def = e.local_def(local)?;
        let StmtKind::Let {
            value: Some(value), ..
        } = e.body.stmts[def].kind
        else {
            return None;
        };
        let cast_stmt = ancestors(e, NodeRef::Expr(cast)).find_map(|n| match n {
            NodeRef::Stmt(s) => Some(s),
            _ => None,
        })?;
        if single_assignment(e, local).is_none() || !def_dominates(e, def, cast_stmt) {
            return None;
        }
        let (x, narrow) = cast_parts(e, value)?;
        return Some(Narrowing {
            x,
            narrow,
            at: Some(def),
        });
    }
    let (x, narrow) = cast_parts(e, op)?;
    Some(Narrowing {
        x,
        narrow,
        at: None,
    })
}

fn cast_parts(e: &Engine, op: Operand) -> Option<(Operand, PrimitiveType)> {
    let (x, target) = match op {
        Operand::Expr(inner) => match e.body.exprs[inner].kind {
            ExprKind::Cast { expr, target_type } => (expr, target_type),
            _ => return None,
        },
        Operand::Value(v) => match *e.body.values.kind(v) {
            ValueKind::Cast { operand, target } => (Operand::Value(operand), target),
            _ => return None,
        },
    };
    Some((x, int_prim(e, target)?))
}

fn int_prim(e: &Engine, ty: TypeId) -> Option<PrimitiveType> {
    const_eval::prim_of(ty, e.type_table()).filter(|p| p.int_range().is_some())
}

/// A local bound at most once and written nowhere else.
struct Fixed {
    /// The loop around its binding, past which a guard may have read an
    /// earlier iteration's value.
    binding_loop: Option<NodeRef>,
}

fn single_assignment(e: &Engine, local: u32) -> Option<Fixed> {
    let body = &*e.body;
    let mut bindings: Vec<NodeRef> = Vec::new();
    body.for_each_reachable_node(|n| {
        let binds = match n {
            NodeRef::Stmt(s) => {
                matches!(body.stmts[s].kind, StmtKind::Let { local_index, .. } if local_index == local)
            }
            NodeRef::Pat(p) => {
                matches!(body.pats[p].kind, PatKind::Binding { local_index, .. } if local_index == local)
            }
            NodeRef::Expr(_) | NodeRef::Block(_) => false,
        };
        if binds {
            bindings.push(n);
        }
    });
    let binding = match (e.is_param(local), bindings.as_slice()) {
        (true, []) => None,
        (false, &[b]) => Some(b),
        _ => return None,
    };
    if modifies_any_root(e, NodeRef::Block(body.root()), &[local]) {
        return None;
    }
    Some(Fixed {
        binding_loop: binding.and_then(|b| ancestors(e, b).skip(1).find(|&n| is_loop(body, n))),
    })
}

/// The range of `local` at `at` that the guards dominating it leave, starting
/// from `holds`, its type's. The walk ends at `stop`.
fn guarded_range(
    e: &Engine,
    at: NodeRef,
    local: u32,
    prim: PrimitiveType,
    holds: (i128, i128),
    stop: Option<NodeRef>,
) -> (i128, i128) {
    let mut range = holds;
    // Only a condition that held splits: where `a && b` failed, neither did.
    let mut learn = |cond: Operand, held: bool| {
        let mut parts = Vec::new();
        if held {
            collect_and_operands(e, &Binds::default(), cond, &mut parts);
        } else {
            parts.push(cond);
        }
        for part in parts {
            if let Some((lo, hi)) = comparison_range(e, part, local, prim, held) {
                range = (range.0.max(lo), range.1.min(hi));
            }
        }
    };
    let mut child = at;
    for parent in ancestors(e, at).skip(1) {
        if Some(parent) == stop {
            break;
        }
        match parent {
            NodeRef::Stmt(s) => {
                if let StmtKind::If {
                    condition,
                    then_block,
                    else_block,
                } = e.body.stmts[s].kind
                {
                    if child == NodeRef::Block(then_block) {
                        learn(condition, true);
                    } else if else_block.is_some_and(|b| child == NodeRef::Block(b)) {
                        learn(condition, false);
                    }
                }
            }
            NodeRef::Expr(x) => {
                if let ExprKind::If {
                    condition,
                    then_branch,
                    else_branch,
                } = e.body.exprs[x].kind
                {
                    if child == NodeRef::Block(then_branch) {
                        learn(condition, true);
                    } else if else_branch.is_some_and(|b| child == NodeRef::Block(b)) {
                        learn(condition, false);
                    }
                }
            }
            NodeRef::Block(b) => {
                for &s in &e.body.blocks[b].stmts {
                    if NodeRef::Stmt(s) == child {
                        break;
                    }
                    if let Some(cond) = early_exit_condition(e, s) {
                        learn(cond, false);
                    }
                }
            }
            NodeRef::Pat(_) => {}
        }
        child = parent;
    }
    range
}

/// The range `local` is in where the comparison `op` evaluates to `holds`:
/// `local` against a constant, either side, possibly under a `!`.
fn comparison_range(
    e: &Engine,
    op: Operand,
    local: u32,
    prim: PrimitiveType,
    holds: bool,
) -> Option<(i128, i128)> {
    if let Some(inner) = negated(e, op) {
        return comparison_range(e, inner, local, prim, !holds);
    }
    let (left, cmp, right) = binary_parts(e.body, op)?;
    let (cmp, c) = if operand_local(e.body, left) == Some(local) {
        (cmp, int_const(e, right, prim)?)
    } else if operand_local(e.body, right) == Some(local) {
        (mirrored(cmp)?, int_const(e, left, prim)?)
    } else {
        return None;
    };
    let cmp = if holds { cmp } else { negation(cmp)? };
    let (min, max) = prim.int_range()?;
    Some(match cmp {
        NirBinaryOp::Lt => (min, c - 1),
        NirBinaryOp::LtEq => (min, c),
        NirBinaryOp::Gt => (c + 1, max),
        NirBinaryOp::GtEq => (c, max),
        NirBinaryOp::Eq => (c, c),
        _ => return None,
    })
}

fn negated(e: &Engine, op: Operand) -> Option<Operand> {
    match op {
        Operand::Expr(x) => match e.body.exprs[x].kind {
            ExprKind::Unary {
                op: NirUnaryOp::Not,
                expr,
            } => Some(expr),
            _ => None,
        },
        Operand::Value(v) => match *e.body.values.kind(v) {
            ValueKind::Unary {
                op: NirUnaryOp::Not,
                operand,
                ..
            } => Some(Operand::Value(operand)),
            _ => None,
        },
    }
}

/// `op` as a constant of the compared type `prim`, read by its signedness.
fn int_const(e: &Engine, op: Operand, prim: PrimitiveType) -> Option<i128> {
    let Operand::Value(v) = op else {
        return None;
    };
    let Some(Value::Int { value, prim: p }) = e.body.values.const_of(v, e.type_table()) else {
        return None;
    };
    if p != prim {
        return None;
    }
    let (min, _) = prim.int_range()?;
    Some(if min < 0 {
        i128::from(value.cast_signed())
    } else {
        i128::from(value)
    })
}

/// `b op a` for `a op' b`.
fn mirrored(op: NirBinaryOp) -> Option<NirBinaryOp> {
    Some(match op {
        NirBinaryOp::Lt => NirBinaryOp::Gt,
        NirBinaryOp::LtEq => NirBinaryOp::GtEq,
        NirBinaryOp::Gt => NirBinaryOp::Lt,
        NirBinaryOp::GtEq => NirBinaryOp::LtEq,
        NirBinaryOp::Eq => NirBinaryOp::Eq,
        NirBinaryOp::NotEq => NirBinaryOp::NotEq,
        _ => return None,
    })
}

/// The comparison that holds where `op` fails.
fn negation(op: NirBinaryOp) -> Option<NirBinaryOp> {
    Some(match op {
        NirBinaryOp::Lt => NirBinaryOp::GtEq,
        NirBinaryOp::LtEq => NirBinaryOp::Gt,
        NirBinaryOp::Gt => NirBinaryOp::LtEq,
        NirBinaryOp::GtEq => NirBinaryOp::Lt,
        NirBinaryOp::Eq => NirBinaryOp::NotEq,
        NirBinaryOp::NotEq => NirBinaryOp::Eq,
        _ => return None,
    })
}
