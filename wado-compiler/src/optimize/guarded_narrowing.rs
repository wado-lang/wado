//! A narrowing cast widened again, `x as u16 as u64`, is `x as u64` where a
//! guard holds `x` inside the narrow type's range: the narrowing changes no
//! value, and the mask it lowers to is wasted. The guards are the condition of
//! an enclosing `if` (its negation in the `else`), and an early exit or a panic
//! ahead of the cast. Typed serialization narrows a value to the width it
//! writes right after testing that it fits (`if arg <= 0xffff { buf.push_be(arg as u16) }`),
//! and the mask, inlined, can cost the writer its own inlining.
//!
//! A narrowing cast nothing widens again keeps its value under such a guard
//! too, and last, once no pass reads it as a cast any more, it becomes a
//! builtin that lowers without the mask.
//!
//! [`value_range`](super::value_range) answers what range `x` is in at the
//! cast.

use crate::call_args::CallArgs;
use crate::const_eval;
use crate::module_source::ModuleSource;
use crate::nir::{FuncId, FunctionRef};
use crate::nir_arena::{ArenaCallArg, ExprId, ExprKind, NodeRef, Operand, StmtId};
use crate::nir_engine::{Engine, Rule, visit_every_body};
use crate::nir_package::NirPackage;
use crate::nir_value_graph::ValueKind;
use crate::parallel::Executor;
use crate::primitive::PrimitiveType;
use crate::tir::TypeId;

use super::arena_query::{ancestors, bound_once, def_dominates, local_read, operand_local};
use super::select_lowering;
use super::value_range::{EngineRanges, prim_range, range_at};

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
        if int_prim(e, target_type).is_none() {
            return false;
        }
        let Some(Narrowing { x, narrow, at }) = narrowing(e, narrowed, id) else {
            return false;
        };
        // Read through a binding, `x` is read again at the cast, so it must be a
        // local that holds there what it held at the binding: one version,
        // bound before the binding.
        let local = match at {
            Some(binding) => {
                let Some(local) = operand_local(e.body, x) else {
                    return false;
                };
                if !(e.local_has_one_version(local)
                    && e.local_def(local)
                        .is_none_or(|def| def_dominates(e, def, binding)))
                {
                    return false;
                }
                Some(local)
            }
            None => None,
        };
        // Runs ahead of `select_lowering`, so no `select` guards a cast yet.
        if !kept_in_range(e, id, x, narrow, None) {
            return false;
        }
        let x = match (local, x) {
            (Some(local), Operand::Expr(read)) => local_read(e, local, e.body.exprs[read].span),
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

/// A guarded `x as N`, where `N` is narrow enough to lower to a mask or a sign
/// extension, becomes `builtin::narrow_exact(x)`, which lowers to neither. Last
/// of the NIR passes, since none of the others reads the call as a cast.
pub(super) fn lower_exact_narrowings(project: &mut NirPackage, exec: &Executor) -> bool {
    let rule = ExactNarrowingRule {
        narrow_exact: project.intern_extern(&FunctionRef {
            module_source: ModuleSource::builtin(),
            name: "narrow_exact".to_string(),
            monomorph_info: None,
            method_info: None,
        }),
        select: select_lowering::intern_select(project),
    };
    visit_every_body(project, exec, |engine| engine.run(&[&rule]))
}

struct ExactNarrowingRule {
    narrow_exact: FuncId,
    select: FuncId,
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
        if !kept_in_range(e, id, x, narrow, Some(self.select)) {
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

/// Whether `x` is in `narrow`'s range at the cast `at`, a range narrower than
/// its type's.
fn kept_in_range(
    e: &mut Engine,
    at: ExprId,
    x: Operand,
    narrow: PrimitiveType,
    select: Option<FuncId>,
) -> bool {
    let Some(holds) =
        const_eval::prim_of(e.body.operand_type(x), e.type_table()).and_then(prim_range)
    else {
        return false;
    };
    let fits = range_of(narrow);
    if fits.0 <= holds.0 && holds.1 <= fits.1 {
        // A widening `x as N` lowers to no mask.
        return false;
    }
    range_at(&mut EngineRanges::new(e, select), x, NodeRef::Expr(at))
        .is_some_and(|(lo, hi)| fits.0 <= lo && hi <= fits.1)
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
        let (def, value) = bound_once(e, local)?;
        let cast_stmt = ancestors(e, NodeRef::Expr(cast)).find_map(|n| match n {
            NodeRef::Stmt(s) => Some(s),
            _ => None,
        })?;
        if !def_dominates(e, def, cast_stmt) {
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

/// The range of `prim`, which `int_prim` admitted.
fn range_of(prim: PrimitiveType) -> (i128, i128) {
    prim.int_range().expect("`int_prim` admits only integers")
}
