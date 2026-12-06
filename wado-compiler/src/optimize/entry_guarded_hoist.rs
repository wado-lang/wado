//! A loop that tests its exit first and then, before it does anything that can
//! be seen, reads an element of an array at an index the loop never changes,
//! reads that same element on every iteration where nothing in the loop
//! replaces the slot. The read moves ahead of the loop behind a copy of the
//! entry test:
//!
//! ```text
//! if C { } else { let t = a[i]; loop { if C { break; } … t … } }
//! ```
//!
//! A loop that runs reads the element once, and one that does not never reads
//! it. The read can trap, which is why plain LICM leaves it: hoisted
//! unconditionally it would trap where a loop that never runs does not. Behind
//! the entry test it traps exactly where the first iteration would have, with
//! nothing observable done before it.
//!
//! It runs after loop versioning, whose fast arm has dropped the index checks
//! that would otherwise come first and leave the read nothing to move past.

use std::ops::ControlFlow;
use std::sync::Arc;

use crate::name::{LICM_HOIST, minted_what};
use crate::nir::{FuncId, NirUnaryOp};
use crate::nir_arena::{BlockId, Body, ExprId, ExprKind, NodeRef, Operand, StmtId, StmtKind};
use crate::nir_engine::{Engine, visit_every_body};
use crate::nir_package::NirPackage;
use crate::parallel::Executor;
use crate::tir::{ResolvedType, TypeId};
use crate::type_table::TypeTable;

use super::arena_query::{
    field_receiver_nonnull, is_pure_nontrapping_operand_typed, local_available_at, operand_local,
    unary_may_trap,
};
use super::heap_effect::{HeapEffects, HeapEffectsCache};
use super::loop_version_bce::collect_loops;

/// The builtins that read an element where it lies.
#[derive(Clone, Copy)]
struct ElementReads {
    value: Option<FuncId>,
    ref_mut: Option<FuncId>,
}

/// An element read: the local holding the array and the one holding the index.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Slot {
    array: u32,
    index: u32,
}

pub(super) fn hoist_entry_guarded_reads(
    project: &NirPackage,
    exec: &Arc<Executor>,
    heap: &mut HeapEffectsCache,
) -> bool {
    let reads = ElementReads {
        value: project.builtin_func_id("array_get_value"),
        ref_mut: project.builtin_func_id("array_get_ref_mut"),
    };
    if reads.value.is_none() {
        return false;
    }
    let type_table = project.type_table.borrow();
    let effects = heap.effects(project, &type_table, exec);
    visit_every_body(project, exec, |engine| {
        let mut loops = Vec::new();
        collect_loops(engine.body, engine.body.root(), &mut loops);
        let mut changed = false;
        for (parent, loop_stmt, loop_body) in loops {
            changed |= hoist_from_loop(engine, &effects, reads, parent, loop_stmt, loop_body);
        }
        changed
    })
}

fn hoist_from_loop(
    engine: &mut Engine,
    effects: &HeapEffects,
    reads: ElementReads,
    parent: BlockId,
    loop_stmt: StmtId,
    loop_body: BlockId,
) -> bool {
    let types = engine.type_table();
    let body = &*engine.body;
    let Some((&test, rest)) = body.blocks[loop_body].stmts.split_first() else {
        return false;
    };
    let Some(exit_when) = entry_test(body, test, types) else {
        return false;
    };
    let Some(slot) = first_effect(body, rest, reads, types) else {
        return false;
    };
    if !fixed_at(engine, reads, slot.array, loop_stmt)
        || !fixed_at(engine, reads, slot.index, loop_stmt)
    {
        return false;
    }
    let body = &*engine.body;
    let Some(array_key) = types.heap_object_key(engine.locals()[slot.array as usize].type_id)
    else {
        return false;
    };
    if slot_may_change(body, effects, reads, types, loop_body, array_key) {
        return false;
    }

    let mut value_reads = Vec::new();
    let mut ref_mut_reads = Vec::new();
    body.walk_nodes_under::<()>(NodeRef::Block(loop_body), |node| {
        if let NodeRef::Expr(e) = node
            && element_read(body, e, reads) == Some(slot)
        {
            let ExprKind::Call { func_id, .. } = body.exprs[e].kind else {
                unreachable!("an element read is a call");
            };
            if Some(func_id) == reads.ref_mut {
                ref_mut_reads.push(e);
            } else {
                value_reads.push(e);
            }
        }
        ControlFlow::Continue(true)
    });
    // A reference to a struct element is the element itself, so it serves the
    // value reads too; any other element is held by value.
    let by_ref = ref_mut_reads
        .first()
        .copied()
        .filter(|&e| heap_element(types, body.exprs[e].type_id));
    // A slot nothing replaces is read by value or through a struct element's
    // reference; a reference to any other element would be a store.
    assert!(
        by_ref.is_some() || ref_mut_reads.is_empty(),
        "a reference to a slot nothing replaces is to a struct element"
    );
    let model = by_ref.unwrap_or_else(|| value_reads[0]);
    let held_type = body.exprs[model].type_id;
    let span = body.exprs[model].span;

    let hoisted = engine.clone_expr(model);
    let held = engine.alloc_minted_local(&minted_what(LICM_HOIST, "entry"), held_type, false);
    let name = engine.local_name(held);
    let read_held = || ExprKind::Local {
        index: held,
        name: name.clone(),
    };
    for e in value_reads {
        let kind = if by_ref.is_some() {
            let reference = engine.alloc_expr(read_held(), held_type, span);
            ExprKind::Unary {
                op: NirUnaryOp::Deref,
                expr: reference.into(),
            }
        } else {
            read_held()
        };
        engine.replace_expr_kind(e, kind);
    }
    for e in ref_mut_reads {
        engine.replace_expr_kind(e, read_held());
    }

    let hold = engine.alloc_stmt(
        StmtKind::Let {
            name,
            local_index: held,
            is_mut: false,
            type_id: held_type,
            value: Some(hoisted.into()),
            skip_value_copy: true,
        },
        span,
    );
    let exit_when = match exit_when {
        Operand::Value(_) => exit_when,
        Operand::Expr(e) => engine.clone_expr(e).into(),
    };
    let skipped = engine.alloc_block(Vec::new(), span);
    let runs = engine.alloc_block(Vec::new(), span);
    let guard = engine.alloc_stmt(
        StmtKind::If {
            condition: exit_when,
            then_block: skipped,
            else_block: Some(runs),
        },
        span,
    );
    // The loop leaves its block before it joins the guard's, which would
    // otherwise detach it again.
    let stmts = engine.body.blocks[parent]
        .stmts
        .iter()
        .map(|&s| if s == loop_stmt { guard } else { s })
        .collect();
    engine.set_block_stmts(parent, stmts);
    engine.set_block_stmts(runs, vec![hold, loop_stmt]);
    true
}

/// Whether `local` holds one value from before `loop_stmt` on: bound once ahead
/// of it, never assigned, and lent `&mut` only to an element read, which writes
/// the array it holds but not the local.
fn fixed_at(engine: &Engine, reads: ElementReads, local: u32, loop_stmt: StmtId) -> bool {
    let bound_once = match engine.local_bindings(local) {
        0 => engine.is_param(local) && !engine.locals()[local as usize].is_mut,
        1 => true,
        _ => false,
    };
    let body = &*engine.body;
    let writable = |mention: ExprId| match engine.parent_of(NodeRef::Expr(mention)) {
        Some(NodeRef::Expr(parent)) => match body.exprs[parent].kind {
            ExprKind::Assign { target, .. } => target == mention,
            ExprKind::Unary {
                op: NirUnaryOp::MutRef,
                ..
            } => !matches!(
                engine.parent_of(NodeRef::Expr(parent)),
                Some(NodeRef::Expr(call)) if element_read(body, call, reads)
                    .is_some_and(|slot| slot.array == local)
            ),
            _ => false,
        },
        _ => false,
    };
    bound_once
        && local_available_at(engine, local, loop_stmt)
        && !engine.local_reads(local).iter().any(|&m| writable(m))
}

/// The condition of `if C { break; }`, the loop's exit test, where evaluating
/// it once more ahead of the loop is unobservable.
fn entry_test(body: &Body, test: StmtId, types: &TypeTable) -> Option<Operand> {
    let StmtKind::If {
        condition,
        then_block,
        else_block: None,
    } = body.stmts[test].kind
    else {
        return None;
    };
    let [exit] = body.blocks[then_block].stmts[..] else {
        return None;
    };
    let StmtKind::Break {
        label: None,
        value: None,
    } = body.stmts[exit].kind
    else {
        return None;
    };
    is_pure_nontrapping_operand_typed(body, condition, Some(types)).then_some(condition)
}

/// What a walk in evaluation order meets.
enum Step {
    /// Nothing that can be seen or can trap.
    Clear,
    /// An element read, before anything that can be seen or can trap.
    Read(Slot),
    /// Something that can be seen or can trap.
    Effect,
}

impl Step {
    /// This step, or `next` after it where this one is clear.
    fn then(self, next: impl FnOnce() -> Step) -> Step {
        match self {
            Step::Clear => next(),
            Step::Read(_) | Step::Effect => self,
        }
    }
}

/// The element read `stmts` perform first, when they perform it before
/// anything that can be seen or can trap.
fn first_effect(
    body: &Body,
    stmts: &[StmtId],
    reads: ElementReads,
    types: &TypeTable,
) -> Option<Slot> {
    for &s in stmts {
        let step = match body.stmts[s].kind {
            StmtKind::Let { value: None, .. } => Step::Clear,
            StmtKind::Let {
                value: Some(op), ..
            }
            | StmtKind::Expr(op) => walk(body, op, reads, types),
            _ => Step::Effect,
        };
        match step {
            Step::Clear => {}
            Step::Read(slot) => return Some(slot),
            Step::Effect => return None,
        }
    }
    None
}

fn walk(body: &Body, op: Operand, reads: ElementReads, types: &TypeTable) -> Step {
    let e = match op {
        Operand::Value(v) if body.values.may_trap(v) => return Step::Effect,
        Operand::Value(_) => return Step::Clear,
        Operand::Expr(e) => e,
    };
    if let Some(slot) = element_read(body, e, reads) {
        return Step::Read(slot);
    }
    let effect_if = |traps: bool| if traps { Step::Effect } else { Step::Clear };
    match body.exprs[e].kind {
        ExprKind::Local { .. } => Step::Clear,
        ExprKind::Binary { left, op, right } => walk(body, left, reads, types)
            .then(|| walk(body, right, reads, types))
            .then(|| effect_if(op.may_trap())),
        ExprKind::Unary { op, expr } => {
            walk(body, expr, reads, types).then(|| effect_if(unary_may_trap(body, op, expr)))
        }
        ExprKind::Cast { expr, .. } => walk(body, expr, reads, types),
        ExprKind::FieldAccess { expr, .. } => walk(body, expr, reads, types)
            .then(|| effect_if(!field_receiver_nonnull(body, Some(types), expr))),
        ExprKind::Assign { target, value }
            if matches!(body.exprs[target].kind, ExprKind::Local { .. }) =>
        {
            walk(body, value, reads, types)
        }
        _ => Step::Effect,
    }
}

/// The slot `e` reads, where it is an element read of a local array at a
/// local index.
fn element_read(body: &Body, e: ExprId, reads: ElementReads) -> Option<Slot> {
    let ExprKind::Call { func_id, args, .. } = &body.exprs[e].kind else {
        return None;
    };
    if Some(*func_id) != reads.value && Some(*func_id) != reads.ref_mut {
        return None;
    }
    let [array, index] = &args[..] else {
        return None;
    };
    let ExprKind::Unary {
        op: NirUnaryOp::Ref | NirUnaryOp::MutRef,
        expr: array,
    } = body.exprs[array.expr.as_expr()?].kind
    else {
        return None;
    };
    Some(Slot {
        array: operand_local(body, array)?,
        index: operand_local(body, index.expr)?,
    })
}

/// Whether an element of `ty`, a reference to one, is a heap object: a write
/// through such a reference changes the element and never the slot.
fn heap_element(types: &TypeTable, ty: TypeId) -> bool {
    matches!(
        types.get_pruned(types.peel_refs(ty)),
        Some(ResolvedType::Struct { .. } | ResolvedType::Tuple(_))
    )
}

/// Whether anything in the loop may store into an array of `array_key`.
fn slot_may_change(
    body: &Body,
    effects: &HeapEffects,
    reads: ElementReads,
    types: &TypeTable,
    loop_body: BlockId,
    array_key: TypeId,
) -> bool {
    body.walk_nodes_under(NodeRef::Block(loop_body), |node| {
        let NodeRef::Expr(e) = node else {
            return ControlFlow::Continue(true);
        };
        let stores = match &body.exprs[e].kind {
            ExprKind::Call { func_id, .. }
                if Some(*func_id) == reads.ref_mut
                    && heap_element(types, body.exprs[e].type_id) =>
            {
                false
            }
            ExprKind::Call { .. } | ExprKind::IndirectCall { .. } => {
                effects.call_may_write(body, e, array_key)
            }
            ExprKind::CmRawCall { .. } => true,
            ExprKind::Assign { target, .. } => {
                matches!(body.exprs[*target].kind, ExprKind::Index { .. })
            }
            _ => false,
        };
        if stores {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(true)
        }
    })
    .is_some()
}
