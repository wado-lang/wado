//! A narrowing cast widened again, `x as u16 as u64`, is `x as u64` where a
//! guard holds `x` inside the narrow type's range: the narrowing changes no
//! value, and the mask it lowers to is wasted. The guards are the condition of
//! an enclosing `if` (its negation in the `else`), and an early exit or a panic
//! ahead of the cast. Typed serialization narrows a value to the width it
//! writes right after testing that it fits (`if arg <= 0xffff { buf.push_be(arg as u16) }`),
//! and the mask, inlined, can cost the writer its own inlining.
//!
//! A narrowing cast nothing widens again keeps its value under such a guard
//! too, and late, once no pass reads its range any more, it becomes a builtin
//! that lowers without the mask.
//!
//! `x` is a local with one version, so every guard on the way up read the
//! value the cast reads.

use crate::call_args::CallArgs;
use crate::const_eval::{self, Value};
use crate::module_source::ModuleSource;
use crate::nir::{FuncId, FunctionRef, NirBinaryOp};
use crate::nir_arena::{ArenaCallArg, ExprId, ExprKind, NodeRef, Operand, StmtId, StmtKind};
use crate::nir_engine::{Engine, Rule, visit_every_body};
use crate::nir_package::NirPackage;
use crate::nir_value_graph::ValueKind;
use crate::parallel::Executor;
use crate::primitive::PrimitiveType;
use crate::tir::TypeId;

use super::arena_query::{
    ancestors, binary_parts, def_dominates, is_loop, local_read, operand_local, stmt_diverges,
};
use super::condition_implication::{Binds, collect_operands_as, if_parts, negated_operand};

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
        if int_prim(e, target_type).is_none() {
            return false;
        }
        let Some(local) = kept_by_guards(e, id, x, narrow, at) else {
            return false;
        };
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

/// `x as N` that no cast widens again, where `N` is narrow enough to lower to
/// a mask or a sign extension, becomes `builtin::narrow_exact(x)`, which lowers
/// to neither. Late, after every pass that reads a cast's range.
pub(super) fn lower_exact_narrowings(project: &mut NirPackage, exec: &Executor) -> bool {
    let rule = ExactNarrowingRule {
        narrow_exact: project.intern_extern(&FunctionRef {
            module_source: ModuleSource::builtin(),
            name: "narrow_exact".to_string(),
            monomorph_info: None,
            method_info: None,
        }),
    };
    visit_every_body(project, exec, |engine| engine.run(&[&rule]))
}

struct ExactNarrowingRule {
    narrow_exact: FuncId,
}

impl Rule for ExactNarrowingRule {
    fn apply_expr(&self, e: &mut Engine, id: ExprId) -> bool {
        let ExprKind::Cast {
            expr: x,
            target_type,
        } = e.body.exprs[id].kind
        else {
            return false;
        };
        let Some(narrow) = int_prim(e, target_type).filter(|p| {
            matches!(
                p,
                PrimitiveType::I8 | PrimitiveType::U8 | PrimitiveType::I16 | PrimitiveType::U16
            )
        }) else {
            return false;
        };
        if kept_by_guards(e, id, x, narrow, None).is_none() {
            return false;
        }
        let source = e.body.operand_type(x);
        e.replace_expr_kind(
            id,
            ExprKind::call(
                self.narrow_exact,
                vec![source, target_type],
                CallArgs::free(vec![ArenaCallArg {
                    expr: x,
                    is_mut: false,
                }]),
            ),
        );
        true
    }
}

/// The local `x` reads, where it is an integer local the guards above the cast
/// `at` hold inside `narrow`'s range, and that range is narrower than its
/// type's. `through` is the `let` `x` is read at, ahead of the cast, where the
/// narrowing is read through a binding.
fn kept_by_guards(
    e: &mut Engine,
    at: ExprId,
    x: Operand,
    narrow: PrimitiveType,
    through: Option<StmtId>,
) -> Option<u32> {
    let local = operand_local(e.body, x)?;
    let prim = int_prim(e, e.body.operand_type(x))?;
    let integer = "`int_prim` admits only integers";
    let (fits, holds) = (
        narrow.int_range().expect(integer),
        prim.int_range().expect(integer),
    );
    if fits.0 <= holds.0 && holds.1 <= fits.1 {
        // A widening `x as N` lowers to no mask.
        return None;
    }
    let Fixed { def, binding_loop } = fixed(e, local)?;
    // Read through a binding, `x` must hold there what it held at the
    // binding: bound before it, so not again between the two.
    if let Some(binding) = through
        && def.is_some_and(|def| !def_dominates(e, def, binding))
    {
        return None;
    }
    let (lo, hi) = guarded_range(e, NodeRef::Expr(at), local, prim, holds, binding_loop);
    (fits.0 <= lo && hi <= fits.1).then_some(local)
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
fn narrowing(e: &mut Engine, op: Operand, cast: ExprId) -> Option<Narrowing> {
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
        if !e.local_has_one_version(local) || !def_dominates(e, def, cast_stmt) {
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

/// A local with one version: bound at most once, written nowhere else.
struct Fixed {
    /// Its binding statement; `None` for a parameter.
    def: Option<StmtId>,
    /// The loop around its binding, past which a guard may have read an
    /// earlier iteration's value.
    binding_loop: Option<NodeRef>,
}

fn fixed(e: &mut Engine, local: u32) -> Option<Fixed> {
    if !e.local_has_one_version(local) {
        return None;
    }
    // A pattern binding has no statement to place its loop by.
    let def = match e.local_def(local) {
        Some(def) => Some(def),
        None if e.local_bindings(local) == 0 => None,
        None => return None,
    };
    let binding_loop = def.and_then(|d| {
        ancestors(e, NodeRef::Stmt(d))
            .skip(1)
            .find(|&n| is_loop(e.body, n))
    });
    Some(Fixed { def, binding_loop })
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
    let mut learn = |cond: Operand, held: bool| {
        let mut parts = Vec::new();
        collect_operands_as(e, &Binds::default(), cond, held, &mut parts);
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
        if let NodeRef::Block(b) = parent {
            for &s in &e.body.blocks[b].stmts {
                if NodeRef::Stmt(s) == child {
                    break;
                }
                if let Some(cond) = exit_guard(e, s) {
                    learn(cond, false);
                }
            }
        } else if let Some((condition, then_block, else_block)) = if_parts(e, parent) {
            if child == NodeRef::Block(then_block) {
                learn(condition, true);
            } else if else_block.is_some_and(|b| child == NodeRef::Block(b)) {
                learn(condition, false);
            }
        }
        child = parent;
    }
    range
}

/// The condition of `if cond { … }` with no `else` and a `then` that never
/// falls through, so `cond` is false past it: a `return`, a `break`, a panic.
fn exit_guard(e: &Engine, s: StmtId) -> Option<Operand> {
    let (cond, then_block, None) = if_parts(e, NodeRef::Stmt(s))? else {
        return None;
    };
    e.body.blocks[then_block]
        .stmts
        .iter()
        .any(|&t| stmt_diverges(e.body, t, e.type_table()))
        .then_some(cond)
}

/// The range, unbounded on one side, `local` is in where the comparison `op`
/// evaluates to `holds`: `local` against a constant, either side, possibly
/// under a `!`.
fn comparison_range(
    e: &Engine,
    op: Operand,
    local: u32,
    prim: PrimitiveType,
    holds: bool,
) -> Option<(i128, i128)> {
    if let Some(inner) = negated_operand(e, &Binds::default(), op) {
        return comparison_range(e, inner, local, prim, !holds);
    }
    let (left, cmp, right) = binary_parts(e.body, op)?;
    let (cmp, c) = if operand_local(e.body, left) == Some(local) {
        (cmp, int_const(e, right, prim)?)
    } else if operand_local(e.body, right) == Some(local) {
        (cmp.converse()?, int_const(e, left, prim)?)
    } else {
        return None;
    };
    let cmp = if holds { cmp } else { cmp.opposite()? };
    Some(match cmp {
        NirBinaryOp::Lt => (i128::MIN, c - 1),
        NirBinaryOp::LtEq => (i128::MIN, c),
        NirBinaryOp::Gt => (c + 1, i128::MAX),
        NirBinaryOp::GtEq => (c, i128::MAX),
        NirBinaryOp::Eq => (c, c),
        _ => return None,
    })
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
    let (min, _) = prim.int_range().expect("compared as an integer");
    Some(if min < 0 {
        i128::from(value.cast_signed())
    } else {
        i128::from(value)
    })
}
