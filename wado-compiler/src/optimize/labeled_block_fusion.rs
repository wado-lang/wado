//! LabeledBlock-variant fusion: eliminate the intermediate `Option` / `Result`
//! an inlined helper leaves at a variant-discriminating consumer, as one
//! [`Rule`] with two entry points. `apply_block` fuses the value-discarding
//! `let temp = LB; if VariantTest(temp) …`; `apply_expr` threads the
//! value-producing `match LB` of `x = f()?`. Post-inline only.
//!
//! `sroa_variant_return` runs just before `inline`, so the intermediate may
//! instead be a `[tag, slots…]` tuple. Value-discarding fusion recognises that
//! too — [`FusedValue`] is the only axis the two differ on.

use crate::hashmap::{IndexMap, IndexSet};
use crate::name::{fused_block_label, merged_cases_label, serial_suffixed, threaded_block_label};
use crate::nir::{NirLiteralPattern, NirLocal};
use crate::nir_arena::{
    ArmData, BlockId, Body, ExprId, ExprKind, NodeRef, Operand, PatKind, StmtId, StmtKind,
};
use crate::nir_engine::{Engine, Rule};
use crate::nir_value_graph::ValueKind;
use crate::nir_visitor::NirRefVisitor;
use crate::tir::TypeId;
use crate::token::Span;
use crate::type_table::TypeTable;

use super::arena_query::{
    block_yields_value, has_break_to, is_local, is_local_operand,
    is_pure_nontrapping_operand_typed, promoted_read_count_at, single_payload_binding,
};
use super::sroa_variant_return::{OptionCases, Pad, zero_pad};

/// The slot `sroa_variant_return` reserves for the tag in every scalarized
/// variant return.
const TAG_SLOT: u32 = 0;

/// What [`Engine::alloc_minted_local`] says of each local the fusions mint.
const FUSED_PAYLOAD: &str = "fused_payload";
const FUSED_SLOT: &str = "fused_slot";
const SROA_SLOT: &str = "sroa_slot";
const SROA_AGG: &str = "sroa_agg";
const HOISTED_VALUE: &str = "hoisted_value";

/// Block-level fusion rule for the unified post-inline peephole session.
/// The rule keeps no per-function state: every precondition is re-derived from
/// the current body on each `apply_block`, since fusion candidates appear and
/// disappear as neighbouring rewrites land.
pub(super) struct LabeledBlockFusionRule;

/// The case an exit's value builds, with its payload.
fn exit_case(body: &Body, value: Option<Operand>) -> Option<(u32, Option<Operand>)> {
    body.built_case(value?)
}

/// The function's locals, asked whether a payload binding slot is declared
/// with a payload's type.
#[derive(Clone, Copy)]
struct BindingSlots<'a> {
    locals: &'a [NirLocal],
}

impl<'a> BindingSlots<'a> {
    fn of(engine: &'a Engine) -> Self {
        Self {
            locals: engine.locals(),
        }
    }

    fn holds(self, binding: u32, type_id: TypeId) -> bool {
        self.locals
            .get(binding as usize)
            .is_some_and(|local| local.type_id == type_id)
    }
}

impl Rule for LabeledBlockFusionRule {
    fn apply_expr(&self, engine: &mut Engine, id: ExprId) -> bool {
        let slots = BindingSlots::of(engine);
        let Some(plan) = plan_threading(engine.body, id, slots) else {
            return false;
        };
        perform_threading(engine, id, plan);
        true
    }

    fn apply_block(&self, engine: &mut Engine, block: BlockId) -> bool {
        let stmts = engine.body.blocks[block].stmts.clone();
        if stmts.len() < 2 {
            return false;
        }
        let yields = block_yields_value(engine, block);
        for i in 0..stmts.len() - 1 {
            let slots = BindingSlots::of(engine);
            let Some(info) = check_fusion_preconditions(engine.body, stmts[i], stmts[i + 1], slots)
            else {
                continue;
            };
            // `perform_fusion` deletes the `let temp = LB` binding, so the temp
            // is dead afterwards. The precondition check only inspects the
            // consumer's arms; a use of the temp anywhere else in the function
            // (a later statement, another branch) would then read a deleted
            // local. Fuse only when every mention of the temp lives inside the
            // consumer statement.
            let consumer_uses =
                count_local_uses_in_stmt(engine.body, stmts[i + 1], info.temp_local);
            if body_uses(engine, info.temp_local) != consumer_uses {
                continue;
            }
            // As the block's tail, or bound by a `let`, a `match` hands its
            // value on: each exit breaks out of the fused block with the value
            // of its arm.
            let bound = matches!(engine.body.stmts[stmts[i + 1]].kind, StmtKind::Let { .. });
            let tail = bound || (yields && i + 2 == stmts.len());
            if tail && !yields_match_value(engine.body, stmts[i + 1]) {
                continue;
            }
            let temp = info.temp_local;
            perform_fusion(engine, block, &stmts, i, info, tail);
            // `perform_fusion` deleted the binding that defined `temp`; the
            // session end audits that no read of it survived. See
            // `Engine::note_elided_local`.
            engine.note_elided_local(temp);
            return true;
        }
        (0..stmts.len() - 1).any(|i| {
            break_merged_cases(engine, stmts[i], stmts[i + 1])
                || thread_bound_block(engine, block, &stmts, i)
        })
    }
}

/// `let t = if c { A } else { B }; if t is Some …` → `let t = L: { if c {
/// break L: A; } break L: B; }`, where every value the `if` hands over is a
/// built case or an inlined callee's labeled block: one helper's `Option`
/// picked by a condition. `break_block_splice` then splices each callee into
/// `L`, and fusion reads the cases the callees build, which a merge hides.
fn break_merged_cases(engine: &mut Engine, let_s: StmtId, consumer: StmtId) -> bool {
    let body = &*engine.body;
    let StmtKind::Let {
        local_index: temp,
        value: Some(Operand::Expr(merge)),
        ..
    } = body.stmts[let_s].kind
    else {
        return false;
    };
    let Some((condition, then_block, else_block)) = merged_if(body, merge) else {
        return false;
    };
    if !tests_case_of(body, consumer, temp) || !hands_over_cases(body, merge) {
        return false;
    }
    let span = body.exprs[merge].span;
    let result_type = body.exprs[merge].type_id;
    let label = fresh_label(
        body,
        merged_cases_label(),
        &[NodeRef::Block(then_block), NodeRef::Block(else_block)],
    );
    let labeled = engine.alloc_block(Vec::new(), span);
    engine.replace_expr_kind(
        merge,
        ExprKind::LabeledBlock {
            label: label.clone(),
            block: labeled,
            result_type,
        },
    );
    let stmts = break_arms(engine, condition, then_block, else_block, &label, span);
    engine.set_block_stmts(labeled, stmts);
    true
}

/// The condition and arms of an `if` with an `else`.
fn merged_if(body: &Body, e: ExprId) -> Option<(Operand, BlockId, BlockId)> {
    match body.exprs[e].kind {
        ExprKind::If {
            condition,
            then_branch,
            else_branch: Some(else_branch),
        } => Some((condition, then_branch, else_branch)),
        _ => None,
    }
}

/// Whether `consumer` dispatches on the case of `temp`.
fn tests_case_of(body: &Body, consumer: StmtId, temp: u32) -> bool {
    let tested = match &body.stmts[consumer].kind {
        StmtKind::If { condition, .. } => match condition.as_expr().map(|c| &body.exprs[c].kind) {
            Some(ExprKind::VariantTest { expr, .. }) => *expr,
            _ => return false,
        },
        _ => match consumer_match(body, consumer).map(|m| &body.exprs[m].kind) {
            Some(ExprKind::Match { expr, .. }) => *expr,
            _ => return false,
        },
    };
    is_local_operand(body, tested, temp)
}

/// Whether every value `merge` and the merges in its arms hand over is a built
/// case or a labeled block that never falls through.
fn hands_over_cases(body: &Body, merge: ExprId) -> bool {
    let Some((_, then_block, else_block)) = merged_if(body, merge) else {
        return false;
    };
    [then_block, else_block].into_iter().all(|arm| {
        let Some(&last) = body.blocks[arm].stmts.last() else {
            return false;
        };
        match body.stmts[last].kind {
            StmtKind::Expr(Operand::Expr(e)) if merged_if(body, e).is_some() => {
                hands_over_cases(body, e)
            }
            StmtKind::Expr(value) => {
                body.built_case(value).is_some()
                    || value.as_expr().is_some_and(|e| {
                        matches!(body.exprs[e].kind, ExprKind::LabeledBlock { block, .. }
                            if !body.falls_through(block))
                    })
            }
            _ => body.terminates(last),
        }
    })
}

/// The statements of `if condition { then } else { else }` once each value it
/// hands over breaks `label` instead: the `if` with no `else`, whose arm no
/// longer falls through, and the else arm's statements after it.
fn break_arms(
    engine: &mut Engine,
    condition: Operand,
    then_block: BlockId,
    else_block: BlockId,
    label: &str,
    span: Span,
) -> Vec<StmtId> {
    break_tail(engine, then_block, label);
    break_tail(engine, else_block, label);
    let mut stmts = vec![engine.alloc_stmt(
        StmtKind::If {
            condition,
            then_block,
            else_block: None,
        },
        span,
    )];
    stmts.extend(take_stmts(engine, else_block));
    stmts
}

/// End `block` in a `break label` with the value it hands over, a nested merge
/// broken the same way.
fn break_tail(engine: &mut Engine, block: BlockId, label: &str) {
    let &last = engine.body.blocks[block]
        .stmts
        .last()
        .expect("a merge arm hands over a value");
    let StmtKind::Expr(value) = engine.body.stmts[last].kind else {
        return;
    };
    let span = engine.body.stmts[last].span;
    let with = match value
        .as_expr()
        .and_then(|e| Some((e, merged_if(engine.body, e)?)))
    {
        Some((nested, (condition, then_block, else_block))) => {
            engine.replace_expr_kind(nested, ExprKind::Dead);
            break_arms(engine, condition, then_block, else_block, label, span)
        }
        None => vec![engine.alloc_stmt(
            StmtKind::Break {
                label: Some(label.to_owned()),
                value: Some(value),
            },
            span,
        )],
    };
    replace_stmt(engine, last, with);
}

/// `let t = LB; let v = match t { … };` → `let v = match LB { … };`, threaded:
/// the shape an inlined `unwrap` leaves, whose arms the value-discarding fusion
/// above does not take. The consumer is the next statement, its whole value is
/// the match, and the match evaluates `t` first, so `LB` runs where the `let`
/// did.
fn thread_bound_block(engine: &mut Engine, block: BlockId, stmts: &[StmtId], i: usize) -> bool {
    let StmtKind::Let {
        local_index: temp,
        value: Some(Operand::Expr(lb)),
        ..
    } = engine.body.stmts[stmts[i]].kind
    else {
        return false;
    };
    let Some(match_id) = consumer_match(engine.body, stmts[i + 1]) else {
        return false;
    };
    let ExprKind::Match {
        expr: Operand::Expr(scrut),
        ..
    } = engine.body.exprs[match_id].kind
    else {
        return false;
    };
    if !is_local(engine.body, scrut, temp) || body_uses(engine, temp) != 1 {
        return false;
    }
    let slots = BindingSlots::of(engine);
    let Some(plan) = plan_threading_of(engine.body, match_id, lb, slots) else {
        return false;
    };
    assert!(engine.redirect_expr(scrut, Operand::Expr(lb)));
    let mut kept = stmts.to_vec();
    kept.remove(i);
    engine.set_block_stmts(block, kept);
    engine.note_elided_local(temp);
    perform_threading(engine, match_id, plan);
    true
}

/// Whether `consumer` is a `match` with a value of its own. A unit one, or an
/// `if`, leaves the block's value to the block.
fn yields_match_value(body: &Body, consumer: StmtId) -> bool {
    consumer_match(body, consumer).is_some_and(|e| body.exprs[e].type_id != TypeTable::UNIT)
}

/// The `match` a consumer statement evaluates, as a statement of its own or as
/// the value a `let` binds: `let_block_flatten` hoists `let t = LB` out of the
/// block `let x = { let t = LB; match t.0 { … } }` before a later inline round
/// can give `LB` its exits.
fn consumer_match(body: &Body, consumer: StmtId) -> Option<ExprId> {
    let (StmtKind::Expr(Operand::Expr(e))
    | StmtKind::Let {
        value: Some(Operand::Expr(e)),
        ..
    }) = body.stmts[consumer].kind
    else {
        return None;
    };
    matches!(body.exprs[e].kind, ExprKind::Match { .. }).then_some(e)
}

// ---------------------------------------------------------------------------
// Fusion driver
// ---------------------------------------------------------------------------

/// Information extracted from the two statements during the precondition check.
struct FusionInfo {
    temp_local: u32,
    label: String,
    value: FusedValue,
    exits: Vec<Exit>,
}

/// How the labeled block discriminates its break values, and what the consumer
/// reads out of them.
enum FusedValue {
    /// `break L: VariantConstruct` read back as `VariantPayload(temp, case)`.
    Variant {
        case_index: u32,
        payload_type: TypeId,
        pattern_payload_binding: Option<u32>,
    },
    /// `break L: [tag, …]` — the shape `sroa_variant_return` leaves behind —
    /// read back as `temp.k`, discriminated by the constant in slot 0.
    /// `slots` is every slot some arm reads; `arm_reads` what each arm reads.
    Slots {
        tags: Vec<Option<i128>>,
        arm_reads: Vec<IndexSet<u32>>,
        slots: Vec<SlotRead>,
    },
}

/// One tuple slot the consumer reads, as `temp.field_index`.
#[derive(Clone, Copy)]
struct SlotRead {
    field_index: u32,
    type_id: TypeId,
}

fn check_fusion_preconditions(
    body: &Body,
    let_s: StmtId,
    if_s: StmtId,
    slots: BindingSlots<'_>,
) -> Option<FusionInfo> {
    check_fusion_preconditions_if_variant_test(body, let_s, if_s)
        .or_else(|| check_fusion_preconditions_match(body, let_s, if_s, slots))
        .or_else(|| check_fusion_preconditions_slot_match(body, let_s, if_s))
}

fn check_fusion_preconditions_if_variant_test(
    body: &Body,
    let_s: StmtId,
    if_s: StmtId,
) -> Option<FusionInfo> {
    // --- Stmt 1: Let { value: LabeledBlock { label, block } } ---
    let StmtKind::Let {
        local_index: temp_local,
        value: Some(let_value),
        ..
    } = &body.stmts[let_s].kind
    else {
        return None;
    };
    let temp_local = *temp_local;
    let lv = let_value.as_expr()?;
    let ExprKind::LabeledBlock {
        label,
        block: lb_block,
        ..
    } = &body.exprs[lv].kind
    else {
        return None;
    };
    let label = label.clone();
    let lb_block = *lb_block;
    if body.falls_through(lb_block) {
        return None;
    }

    // --- Stmt 2: If { condition: VariantTest(Local(X), case=C), then, else } ---
    let StmtKind::If {
        condition,
        then_block,
        else_block,
    } = &body.stmts[if_s].kind
    else {
        return None;
    };
    let condition = *condition;
    let then_block = *then_block;
    let else_block = *else_block;
    let ExprKind::VariantTest {
        expr: vt_expr,
        case_index,
        ..
    } = &body.exprs[condition.as_expr()?].kind
    else {
        return None;
    };
    let case_index = *case_index;
    let ExprKind::Local {
        index: tested_idx, ..
    } = &body.exprs[vt_expr.as_expr()?].kind
    else {
        return None;
    };
    if *tested_idx != temp_local {
        return None;
    }

    // --- Every break to L builds a case ---
    let (payload_type, exits) =
        check_lb_breaks_and_get_payload(body, lb_block, &label, case_index)?;

    // --- temp is only used as VariantPayload(Local(X), C) in then_block,
    //     and not at all in else_block ---
    let then_uses = count_local_uses_in_block(body, then_block, temp_local);
    let payload_uses =
        count_variant_payload_uses_in_block(body, then_block, temp_local, case_index);
    if then_uses != payload_uses {
        return None;
    }
    if let Some(eb) = else_block
        && count_local_uses_in_block(body, eb, temp_local) > 0
    {
        return None;
    }

    let else_escapes =
        else_block.map_or_else(Escapes::default, |eb| Escapes::of(body, NodeRef::Block(eb)));
    if !arms_stay_free(
        body,
        &exits,
        ArmSelector::Case(case_index),
        &[Escapes::of(body, NodeRef::Block(then_block)), else_escapes],
    ) {
        return None;
    }

    Some(FusionInfo {
        temp_local,
        label,
        value: FusedValue::Variant {
            case_index,
            payload_type,
            pattern_payload_binding: None,
        },
        exits,
    })
}

fn check_fusion_preconditions_match(
    body: &Body,
    let_s: StmtId,
    if_s: StmtId,
    slots: BindingSlots<'_>,
) -> Option<FusionInfo> {
    // --- Stmt 1: Let { value: LabeledBlock { label, block } } ---
    let StmtKind::Let {
        local_index: temp_local,
        value: Some(let_value),
        ..
    } = &body.stmts[let_s].kind
    else {
        return None;
    };
    let temp_local = *temp_local;
    let lv = let_value.as_expr()?;
    let ExprKind::LabeledBlock {
        label,
        block: lb_block,
        ..
    } = &body.exprs[lv].kind
    else {
        return None;
    };
    let label = label.clone();
    let lb_block = *lb_block;
    if body.falls_through(lb_block) {
        return None;
    }

    // --- Stmt 2: Expr(Match { scrut: Local(temp), arms: [Variant, Wildcard] }) ---
    let ExprKind::Match { expr: scrut, arms } = &body.exprs[consumer_match(body, if_s)?].kind
    else {
        return None;
    };
    if arms.len() != 2 {
        return None;
    }
    let scrut_e = scrut.as_expr()?;
    let ExprKind::Local {
        index: tested_idx, ..
    } = &body.exprs[scrut_e].kind
    else {
        return None;
    };
    if *tested_idx != temp_local {
        return None;
    }

    let arm0 = &arms[0];
    let arm1 = &arms[1];
    // Both arms must be guard-free; arm0 Variant, arm1 Wildcard.
    let arm0_is_variant = matches!(&body.pats[arm0.pattern].kind, PatKind::Variant { .. });
    let arm1_is_wildcard = matches!(&body.pats[arm1.pattern].kind, PatKind::Wildcard);
    if !(arm0_is_variant && arm1_is_wildcard && arm0.guard.is_none() && arm1.guard.is_none()) {
        return None;
    }
    let variant_arm_body = arm0.body;
    let else_arm_body = arm1.body;

    let PatKind::Variant {
        case_index,
        bindings,
        ..
    } = &body.pats[arm0.pattern].kind
    else {
        return None;
    };
    let case_index = *case_index;

    // At most one payload binding slot.
    let pattern_payload_binding = single_payload_binding(body, bindings)?;

    // --- Every break to L builds a case ---
    let (payload_type, exits) =
        check_lb_breaks_and_get_payload(body, lb_block, &label, case_index)?;

    // --- The reused binding slot must already be declared with payload type. ---
    if let Some(binding) = pattern_payload_binding
        && !slots.holds(binding, payload_type)
    {
        return None;
    }

    // --- temp must not be read outside the Match scrutinee position. ---
    if count_local_uses_in_operand(body, variant_arm_body, temp_local) > 0 {
        return None;
    }
    if count_local_uses_in_operand(body, else_arm_body, temp_local) > 0 {
        return None;
    }

    if !arms_stay_free(
        body,
        &exits,
        ArmSelector::Case(case_index),
        &[
            Escapes::of_operand(body, variant_arm_body),
            Escapes::of_operand(body, else_arm_body),
        ],
    ) {
        return None;
    }

    Some(FusionInfo {
        temp_local,
        label,
        value: FusedValue::Variant {
            case_index,
            payload_type,
            pattern_payload_binding,
        },
        exits,
    })
}

/// `let t = L: { … break L: [tag, …] … }; match t.0 { K => A, … }` — the
/// consumer `sroa_variant_return` leaves once the helper returns its variant as
/// a tuple: the variant recogniser above with the tag in slot 0 and the
/// payloads in slots 1…N. Each arm is a tag or a wildcard, and any of them may
/// read the payloads, as the `Err` arm of a `?` does.
fn check_fusion_preconditions_slot_match(
    body: &Body,
    let_s: StmtId,
    if_s: StmtId,
) -> Option<FusionInfo> {
    let StmtKind::Let {
        local_index: temp_local,
        value: Some(let_value),
        ..
    } = &body.stmts[let_s].kind
    else {
        return None;
    };
    let temp_local = *temp_local;
    let ExprKind::LabeledBlock {
        label,
        block: lb_block,
        ..
    } = &body.exprs[let_value.as_expr()?].kind
    else {
        return None;
    };
    let (label, lb_block) = (label.clone(), *lb_block);
    if body.falls_through(lb_block) {
        return None;
    }

    let ExprKind::Match { expr: scrut, arms } = &body.exprs[consumer_match(body, if_s)?].kind
    else {
        return None;
    };
    if tag_slot_of(body, scrut.as_expr()?) != Some((temp_local, TAG_SLOT)) {
        return None;
    }

    let mut tags = Vec::with_capacity(arms.len());
    let mut arm_reads = Vec::with_capacity(arms.len());
    let mut slots: Vec<SlotRead> = Vec::new();
    for arm in arms {
        if arm.guard.is_some() {
            return None;
        }
        tags.push(match &body.pats[arm.pattern].kind {
            PatKind::Literal(NirLiteralPattern::I128(tag)) => Some(*tag),
            PatKind::Wildcard => None,
            _ => return None,
        });
        // Each arm reads the temp only as `temp.k`.
        let reads = slot_reads_in_operand(body, arm.body, temp_local)?;
        arm_reads.push(reads.iter().map(|s| s.field_index).collect());
        for read in reads {
            if !slots.iter().any(|s| s.field_index == read.field_index) {
                slots.push(read);
            }
        }
    }
    slots.sort_by_key(|s| s.field_index);

    // Every exit must carry a tuple literal whose tag slot is a constant some
    // arm takes, so each one selects an arm at fusion time, and whose elements
    // that arm does not read are pure — fusion drops those.
    let exits = check_lb_breaks_are_tagged_tuples(body, lb_block, &label, &tags, &arm_reads)?;

    let escapes: Vec<Escapes> = arms
        .iter()
        .map(|arm| Escapes::of_operand(body, arm.body))
        .collect();
    if !arms_stay_free(body, &exits, ArmSelector::Tags(&tags), &escapes) {
        return None;
    }

    Some(FusionInfo {
        temp_local,
        label,
        value: FusedValue::Slots {
            tags,
            arm_reads,
            slots,
        },
        exits,
    })
}

/// `Local(temp).k` → `(temp, k)`.
fn tag_slot_of(body: &Body, e: ExprId) -> Option<(u32, u32)> {
    let ExprKind::FieldAccess {
        expr, field_index, ..
    } = &body.exprs[e].kind
    else {
        return None;
    };
    let ExprKind::Local { index, .. } = &body.exprs[expr.as_expr()?].kind else {
        return None;
    };
    Some((*index, *field_index))
}

/// Which of the consumer's arms an exit's value sends it to.
#[derive(Clone, Copy)]
enum ArmSelector<'a> {
    /// The first arm when the exit builds this case, the second otherwise.
    Case(u32),
    /// The first arm whose tag is the constant in the tag slot of the exit's
    /// tuple, a `None` tag being a wildcard.
    Tags(&'a [Option<i128>]),
}

impl ArmSelector<'_> {
    fn select(self, body: &Body, value: Option<Operand>) -> Option<usize> {
        match self {
            Self::Case(case) => {
                let (built, _) = exit_case(body, value)?;
                Some(usize::from(built != case))
            }
            Self::Tags(tags) => {
                let ExprKind::TupleLiteral { elements } = &body.exprs[value?.as_expr()?].kind
                else {
                    return None;
                };
                let tag = break_tag_value(body, elements)?;
                tags.iter().position(|t| t.is_none_or(|t| t == tag))
            }
        }
    }
}

/// The value an exit carries.
fn exit_value(body: &Body, exit: StmtId) -> Option<Operand> {
    let StmtKind::Break { value, .. } = body.stmts[exit].kind else {
        unreachable!("an exit is a break")
    };
    value
}

/// Whether the arm each exit selects, cloned in place of the exit, keeps every
/// jump out of it.
fn arms_stay_free(body: &Body, exits: &[Exit], selector: ArmSelector, arms: &[Escapes]) -> bool {
    exits.iter().all(|exit| {
        selector
            .select(body, exit_value(body, exit.stmt))
            .is_some_and(|arm| !arms[arm].captured_at(&exit.scope))
    })
}

/// A Match arm body wrapped in a one-statement block the fusion can re-parent.
/// The arm's own block would drop the labeled node its breaks name.
fn arm_body_into_block(engine: &mut Engine, arm_body: ExprId, fallback_span: Span) -> BlockId {
    let stmt = engine.alloc_stmt(StmtKind::Expr(arm_body.into()), fallback_span);
    engine.alloc_block(vec![stmt], fallback_span)
}

/// Like [`arm_body_into_block`] but accepts an `Operand`: a promoted pure value
/// (e.g. a unit arm body) has no skeleton node, so wrap it as a single-statement
/// block carrying the value operand.
fn arm_body_operand_into_block(
    engine: &mut Engine,
    arm_body: Operand,
    fallback_span: Span,
) -> BlockId {
    if let Some(e) = arm_body.as_expr() {
        arm_body_into_block(engine, e, fallback_span)
    } else {
        let stmt = engine.alloc_stmt(StmtKind::Expr(arm_body), fallback_span);
        engine.alloc_block(vec![stmt], fallback_span)
    }
}

// The rewrites take the exits the one shared walk records rather than walking
// again, so no rewrite reaches an exit its check did not see.

/// Per-exit policy for the shared [`walk_exits`] traversal.
trait ExitSink {
    /// Handle one `break <label>: value` exit. Returning `false` aborts the
    /// walk with an overall `false`.
    fn visit(&mut self, body: &Body, value: Option<Operand>) -> bool;
}

/// One `break label` exit, with what encloses it inside the labeled block.
struct Exit {
    stmt: StmtId,
    scope: ExitScope,
}

/// The blocks and loops between an exit and its labeled block: what a consumer
/// arm cloned in place of the exit would sit inside.
#[derive(Clone, Default)]
struct ExitScope {
    labels: Vec<String>,
    loops: u32,
}

/// Every `break label` exit of `block`, once `sink` has accepted each.
fn walk_exits<S: ExitSink>(
    body: &Body,
    block: BlockId,
    label: &str,
    sink: &mut S,
) -> Option<Vec<Exit>> {
    let mut walk = ExitWalk {
        label,
        sink,
        scope: ExitScope::default(),
        exits: Vec::new(),
    };
    walk.block(body, block).then_some(walk.exits)
}

struct ExitWalk<'s, S> {
    label: &'s str,
    sink: &'s mut S,
    scope: ExitScope,
    exits: Vec<Exit>,
}

impl<S: ExitSink> ExitWalk<'_, S> {
    fn block(&mut self, body: &Body, block: BlockId) -> bool {
        body.blocks[block].stmts.iter().all(|s| self.stmt(body, *s))
    }

    fn labeled(&mut self, body: &Body, label: &str, block: BlockId) -> bool {
        self.scope.labels.push(label.to_owned());
        let ok = self.block(body, block);
        self.scope.labels.pop();
        ok
    }

    /// Every rewrite replaces an exit in the block holding it, so an exit under
    /// any expression is one it reaches. `Ok(f()?)` inlined puts the `?` exit
    /// inside the other exit's payload.
    fn stmt(&mut self, body: &Body, s: StmtId) -> bool {
        match &body.stmts[s].kind {
            StmtKind::Break {
                label: Some(l),
                value,
            } if l == self.label => {
                self.exits.push(Exit {
                    stmt: s,
                    scope: self.scope.clone(),
                });
                self.sink.visit(body, *value) && self.children(body, NodeRef::Stmt(s))
            }
            StmtKind::LabeledBlock { label: l, .. } if l == self.label => true,
            StmtKind::Loop { body: b } => {
                self.scope.loops += 1;
                let ok = self.block(body, *b);
                self.scope.loops -= 1;
                ok
            }
            StmtKind::LabeledBlock { label, block, .. } => self.labeled(body, label, *block),
            StmtKind::If { .. }
            | StmtKind::Let { .. }
            | StmtKind::LetDestructure { .. }
            | StmtKind::Expr(_)
            | StmtKind::Return { .. }
            | StmtKind::Break { .. }
            | StmtKind::Continue => self.children(body, NodeRef::Stmt(s)),
        }
    }

    fn expr(&mut self, body: &Body, e: ExprId) -> bool {
        match &body.exprs[e].kind {
            ExprKind::LabeledBlock {
                label: l, block, ..
            } => l == self.label || self.labeled(body, l, *block),
            ExprKind::Dead
            | ExprKind::PackedArray(_)
            | ExprKind::Local { .. }
            | ExprKind::GlobalVarGet { .. }
            | ExprKind::GlobalVarSet { .. }
            | ExprKind::Binary { .. }
            | ExprKind::Unary { .. }
            | ExprKind::Assign { .. }
            | ExprKind::Cast { .. }
            | ExprKind::Call { .. }
            | ExprKind::CmRawCall { .. }
            | ExprKind::FieldAccess { .. }
            | ExprKind::Index { .. }
            | ExprKind::If { .. }
            | ExprKind::Match { .. }
            | ExprKind::StructLiteral { .. }
            | ExprKind::TupleLiteral { .. }
            | ExprKind::ArrayLiteral { .. }
            | ExprKind::IndirectCall { .. }
            | ExprKind::ClosureToCanonical { .. }
            | ExprKind::VariantConstruct { .. }
            | ExprKind::EnumConstruct { .. }
            | ExprKind::VariantTag { .. }
            | ExprKind::VariantTest { .. }
            | ExprKind::VariantPayload { .. }
            | ExprKind::Switch { .. } => self.children(body, NodeRef::Expr(e)),
        }
    }

    fn children(&mut self, body: &Body, node: NodeRef) -> bool {
        let mut ok = true;
        body.for_each_child(node, |c| ok = ok && self.node(body, c));
        ok
    }

    fn node(&mut self, body: &Body, node: NodeRef) -> bool {
        match node {
            NodeRef::Expr(e) => self.expr(body, e),
            NodeRef::Block(b) => self.block(body, b),
            NodeRef::Stmt(s) => self.stmt(body, s),
            NodeRef::Pat(_) => true,
        }
    }
}

/// The jumps a consumer arm makes out of itself: the labels its breaks name
/// past its own blocks, and whether an unlabeled `break` or `continue` leaves it.
#[derive(Default)]
struct Escapes {
    labels: IndexSet<String>,
    loop_exit: bool,
}

impl Escapes {
    fn of_operand(body: &Body, op: Operand) -> Self {
        op.as_expr()
            .map_or_else(Self::default, |e| Self::of(body, NodeRef::Expr(e)))
    }

    fn of(body: &Body, node: NodeRef) -> Self {
        let mut escapes = Self::default();
        escapes.collect(body, node, &mut Vec::new(), 0);
        escapes
    }

    fn collect(&mut self, body: &Body, node: NodeRef, bound: &mut Vec<String>, loops: u32) {
        let mut binds: Option<&str> = None;
        let mut inner_loops = loops;
        match node {
            NodeRef::Stmt(s) => match &body.stmts[s].kind {
                StmtKind::Break { label: Some(l), .. } => {
                    if !bound.contains(l) {
                        self.labels.insert(l.clone());
                    }
                }
                StmtKind::Break { label: None, .. } | StmtKind::Continue => {
                    self.loop_exit |= loops == 0;
                }
                StmtKind::LabeledBlock { label, .. } => binds = Some(label),
                StmtKind::Loop { .. } => inner_loops += 1,
                StmtKind::Let { .. }
                | StmtKind::LetDestructure { .. }
                | StmtKind::Expr(_)
                | StmtKind::Return { .. }
                | StmtKind::If { .. } => {}
            },
            NodeRef::Expr(e) => {
                if let ExprKind::LabeledBlock { label, .. } = &body.exprs[e].kind {
                    binds = Some(label);
                }
            }
            NodeRef::Block(_) | NodeRef::Pat(_) => {}
        }
        if let Some(label) = binds {
            bound.push(label.to_owned());
        }
        body.for_each_child(node, |c| self.collect(body, c, bound, inner_loops));
        if binds.is_some() {
            bound.pop();
        }
    }

    /// Whether a clone placed at an exit would have one of these jumps taken
    /// by a block or loop enclosing the exit.
    fn captured_at(&self, scope: &ExitScope) -> bool {
        (self.loop_exit && scope.loops > 0) || scope.labels.iter().any(|l| self.labels.contains(l))
    }
}

/// `stem`, or `stem` with the first suffix no break under `regions` names, so
/// a block taking the label captures none of their jumps.
fn fresh_label(body: &Body, stem: String, regions: &[NodeRef]) -> String {
    let free = |label: &str| regions.iter().all(|&r| !has_break_to(body, r, label));
    if free(&stem) {
        return stem;
    }
    let mut serial = 1u32;
    loop {
        let label = serial_suffixed(&stem, serial);
        if free(&label) {
            return label;
        }
        serial += 1;
    }
}

/// The statements of `block`, which is left empty. A statement two blocks claim
/// is seen twice by later rules, which can erase live work.
fn take_stmts(engine: &mut Engine, block: BlockId) -> Vec<StmtId> {
    std::mem::take(&mut engine.body.blocks[block].stmts)
}

/// Replace each exit, in the block holding it, with what `rewrite` makes of it.
fn replace_exits(
    engine: &mut Engine,
    exits: &[Exit],
    mut rewrite: impl FnMut(&mut Engine, StmtId) -> Vec<StmtId>,
) {
    for exit in exits {
        let with = rewrite(engine, exit.stmt);
        replace_stmt(engine, exit.stmt, with);
    }
}

/// Replace `s`, in the block holding it, with `with`.
fn replace_stmt(engine: &mut Engine, s: StmtId, with: Vec<StmtId>) {
    let Some(NodeRef::Block(parent)) = engine.parent_of(NodeRef::Stmt(s)) else {
        panic!("statement {s:?} is not held by a block");
    };
    let mut stmts = engine.body.blocks[parent].stmts.clone();
    let at = stmts
        .iter()
        .position(|held| *held == s)
        .expect("a block holds the statement it parents");
    stmts.splice(at..=at, with);
    engine.set_block_stmts(parent, stmts);
}

/// [`ExitSink`] for `check_lb_breaks_and_get_payload`: every `break L:` must
/// build a case, and the matching case's payload type is recorded.
struct BreakChecker<'a> {
    case_index: u32,
    payload_type: &'a mut Option<TypeId>,
}

impl ExitSink for BreakChecker<'_> {
    fn visit(&mut self, body: &Body, value: Option<Operand>) -> bool {
        let Some((case_index, payload)) = exit_case(body, value) else {
            return false;
        };
        if case_index == self.case_index
            && let Some(p) = payload
        {
            *self.payload_type = Some(body.operand_type(p));
        }
        true
    }
}

/// Verify that every `break L: v` in `block` builds a case. Returns the payload
/// type of the matching case, and the exits.
fn check_lb_breaks_and_get_payload(
    body: &Body,
    block: BlockId,
    label: &str,
    case_index: u32,
) -> Option<(TypeId, Vec<Exit>)> {
    let mut payload_type: Option<TypeId> = None;
    let mut sink = BreakChecker {
        case_index,
        payload_type: &mut payload_type,
    };
    let exits = walk_exits(body, block, label, &mut sink)?;
    Some((payload_type?, exits))
}

/// [`ExitSink`] for [`check_lb_breaks_are_tagged_tuples`]: every `break L:`
/// must carry a tuple literal whose tag slot is a constant integer an arm
/// takes, so fusion can pick the arm for it, and whose dropped elements are
/// pure. An exit keeps exactly the slots the arm it selects reads.
struct TaggedTupleChecker<'a> {
    tags: &'a [Option<i128>],
    arm_reads: &'a [IndexSet<u32>],
}

impl ExitSink for TaggedTupleChecker<'_> {
    fn visit(&mut self, body: &Body, value: Option<Operand>) -> bool {
        let Some(e) = value.and_then(Operand::as_expr) else {
            return false;
        };
        let ExprKind::TupleLiteral { elements } = &body.exprs[e].kind else {
            return false;
        };
        let Some(arm) = ArmSelector::Tags(self.tags).select(body, value) else {
            return false;
        };
        let read = &self.arm_reads[arm];
        if read.iter().any(|k| *k as usize >= elements.len()) {
            return false;
        }
        // A skeleton element the arm reads is relocated into a `let`; one it
        // does not read is dropped, which only a pure one survives unchanged
        // (the `None` an `Ok` exit carries).
        elements.iter().enumerate().all(|(i, op)| {
            op.as_expr().is_none()
                || read.contains(&u32::try_from(i).expect("tuple arity"))
                || is_pure_nontrapping_operand_typed(body, *op, None)
        })
    }
}

fn check_lb_breaks_are_tagged_tuples(
    body: &Body,
    block: BlockId,
    label: &str,
    tags: &[Option<i128>],
    arm_reads: &[IndexSet<u32>],
) -> Option<Vec<Exit>> {
    let mut sink = TaggedTupleChecker { tags, arm_reads };
    walk_exits(body, block, label, &mut sink)
}

/// The constant in a break tuple's tag slot.
fn break_tag_value(body: &Body, elements: &[Operand]) -> Option<i128> {
    let tag = elements.get(TAG_SLOT as usize)?;
    // Case indices are small and non-negative, so the raw constant compares
    // directly against the arm's literal pattern.
    match body.values.kind(tag.as_value()?) {
        ValueKind::Int(value, _) => Some(i128::from(*value)),
        _ => None,
    }
}

/// The slots `op` reads off `local_idx`, or `None` if it reads the local any
/// other way — the fused block has no aggregate left to hand such a read.
fn slot_reads_in_operand(body: &Body, op: Operand, local_idx: u32) -> Option<Vec<SlotRead>> {
    let mut v = SlotReadCollector::in_operand(local_idx);
    match op {
        Operand::Expr(e) => v.visit_node(body, NodeRef::Expr(e)),
        // The operand itself is the read: no `FieldAccess` slot to hand it.
        Operand::Value(value) if body.values.value_reads_local(value, local_idx) => return None,
        Operand::Value(_) => {}
    }
    if v.direct_uses != v.slot_uses {
        return None;
    }
    // Field order, so the relocated `let`s evaluate the elements in the order
    // the tuple literal did.
    let mut slots: Vec<SlotRead> = v
        .slots
        .into_iter()
        .map(|(field_index, type_id)| SlotRead {
            field_index,
            type_id,
        })
        .collect();
    slots.sort_by_key(|s| s.field_index);
    Some(slots)
}

/// Tallies the temp's reads two ways: `direct_uses` counts every one, skeleton
/// and pool alike, and `slot_uses` counts those that are a `FieldAccess`
/// receiver. Equal tallies mean every read is a slot read, which is the only
/// shape the fused block can serve.
///
/// `lets` counts the `let`s declaring the temp, riding along because the
/// whole-body census already runs the traversal that answers it.
#[derive(Default)]
struct SlotReadCollector {
    local_idx: u32,
    slots: IndexMap<u32, TypeId>,
    /// The name each slot is read under, for the projection a materializing
    /// exit synthesises. A tuple index reads as its own decimal name.
    slot_names: IndexMap<u32, String>,
    direct_uses: usize,
    slot_uses: usize,
    lets: usize,
    /// Stop once a non-slot read is proven to exist. A `FieldAccess` is visited
    /// before the `Local` it reads, so `direct_uses - slot_uses` is the non-slot
    /// reads seen minus the receivers still to be descended into: above zero,
    /// one exists and the final tallies cannot match.
    stop_on_excess: bool,
    stopped: bool,
}

impl SlotReadCollector {
    /// Census of the whole body, which may stop early: its verdict is a
    /// yes/no, so partial tallies past a proven mismatch decide nothing.
    fn whole_body(local_idx: u32) -> Self {
        SlotReadCollector {
            local_idx,
            stop_on_excess: true,
            ..Self::default()
        }
    }

    /// Tally within one operand, which runs to completion — the caller needs
    /// the exact slot list, not just the verdict.
    fn in_operand(local_idx: u32) -> Self {
        SlotReadCollector {
            local_idx,
            ..Self::default()
        }
    }
}

impl NirRefVisitor for SlotReadCollector {
    fn visit_node(&mut self, body: &Body, node: NodeRef) {
        if self.stopped {
            return;
        }
        match node {
            NodeRef::Expr(e) => {
                if is_local(body, e, self.local_idx) {
                    self.direct_uses += 1;
                }
                if let ExprKind::FieldAccess {
                    expr: inner,
                    field_index,
                    field_name,
                } = &body.exprs[e].kind
                    && is_local_operand(body, *inner, self.local_idx)
                {
                    self.slot_uses += 1;
                    self.slots.insert(*field_index, body.exprs[e].type_id);
                    self.slot_names.insert(*field_index, field_name.clone());
                }
            }
            NodeRef::Stmt(s) => {
                if let StmtKind::Let { local_index, .. } = &body.stmts[s].kind
                    && *local_index == self.local_idx
                {
                    self.lets += 1;
                }
            }
            NodeRef::Block(_) | NodeRef::Pat(_) => {}
        }
        self.direct_uses += promoted_read_count_at(body, node, self.local_idx);
        if self.stop_on_excess && self.direct_uses > self.slot_uses {
            self.stopped = true;
            return;
        }
        self.walk_node(body, node);
    }
}

/// Every use of `local` in the body, skeleton and value pool alike — the total
/// [`count_local_uses_in_stmt`] counts within one statement, so the two compare.
/// The engine's use index sees the skeleton only, hence the second term.
fn body_uses(engine: &Engine, local: u32) -> usize {
    engine.local_reads(local).len() + engine.promoted_read_count(local)
}

/// Counts every read of `local_idx`, skeleton and value pool alike.
struct LocalUseCounter {
    local_idx: u32,
    count: usize,
}

impl NirRefVisitor for LocalUseCounter {
    fn visit_node(&mut self, body: &Body, node: NodeRef) {
        if let NodeRef::Expr(e) = node
            && is_local(body, e, self.local_idx)
        {
            self.count += 1;
        }
        self.count += promoted_read_count_at(body, node, self.local_idx);
        self.walk_node(body, node);
    }
}

/// Count all occurrences of `Local { index: local_idx }` in a block.
fn count_local_uses_in_block(body: &Body, block: BlockId, local_idx: u32) -> usize {
    let mut v = LocalUseCounter {
        local_idx,
        count: 0,
    };
    v.visit_node(body, NodeRef::Block(block));
    v.count
}

fn count_local_uses_in_stmt(body: &Body, stmt: StmtId, local_idx: u32) -> usize {
    let mut v = LocalUseCounter {
        local_idx,
        count: 0,
    };
    v.visit_node(body, NodeRef::Stmt(stmt));
    v.count
}

fn count_local_uses_in_operand(body: &Body, op: Operand, local_idx: u32) -> usize {
    let mut v = LocalUseCounter {
        local_idx,
        count: 0,
    };
    match op {
        Operand::Expr(e) => v.visit_node(body, NodeRef::Expr(e)),
        Operand::Value(value) => {
            if body.values.value_reads_local(value, local_idx) {
                v.count += 1;
            }
        }
    }
    v.count
}

struct VariantPayloadUseCounter {
    local_idx: u32,
    case_index: u32,
    count: usize,
}

impl NirRefVisitor for VariantPayloadUseCounter {
    fn visit_node(&mut self, body: &Body, node: NodeRef) {
        if let NodeRef::Expr(e) = node
            && let ExprKind::VariantPayload {
                expr: inner,
                case_index: ci,
                ..
            } = &body.exprs[e].kind
            && *ci == self.case_index
            && is_local_operand(body, *inner, self.local_idx)
        {
            self.count += 1;
        }
        self.walk_node(body, node);
    }
}

/// Count `VariantPayload { expr: Local(local_idx), case_index }` in a block.
fn count_variant_payload_uses_in_block(
    body: &Body,
    block: BlockId,
    local_idx: u32,
    case_index: u32,
) -> usize {
    let mut v = VariantPayloadUseCounter {
        local_idx,
        case_index,
        count: 0,
    };
    v.visit_node(body, NodeRef::Block(block));
    v.count
}

// ---------------------------------------------------------------------------
// Fusion (engine-routed)
// ---------------------------------------------------------------------------

/// Everything the transform needs to rewrite one labeled block's exits into the
/// consumer's arms.
struct Fusion<'a> {
    label: &'a str,
    fused_label: &'a str,
    temp_local: u32,
    /// The consumer's arms in order, `None` for one that does nothing.
    arms: Vec<Option<BlockId>>,
    /// Whether the consumer's value is the enclosing block's, so each exit
    /// leaves the fused block with the value of the arm it selects.
    yields: bool,
    span: Span,
    value: BoundValue,
    /// Per arm, the locals each exit selecting it binds afresh:
    /// [`BoundValue::bound_by`] and what [`renamable_locals`] finds in it.
    /// None where one exit selects the arm, since its one copy binds each once.
    renamable: Vec<Vec<u32>>,
}

impl Fusion<'_> {
    fn selector(&self) -> ArmSelector<'_> {
        self.value.selector()
    }
}

/// [`FusedValue`] with the locals the relocated arm bodies read allocated.
enum BoundValue {
    Variant {
        case_index: u32,
        payload_local: u32,
        payload_type: TypeId,
    },
    Slots {
        tags: Vec<Option<i128>>,
        arm_reads: Vec<IndexSet<u32>>,
        slots: Vec<BoundSlot>,
    },
}

#[derive(Clone, Copy)]
struct BoundSlot {
    field_index: u32,
    local_index: u32,
    type_id: TypeId,
}

impl BoundValue {
    /// The locals an exit selecting `arm` binds for it to read.
    fn bound_by(&self, arm: usize) -> Vec<u32> {
        match self {
            Self::Variant { payload_local, .. } => {
                if arm == 0 {
                    vec![*payload_local]
                } else {
                    Vec::new()
                }
            }
            Self::Slots {
                slots, arm_reads, ..
            } => slots
                .iter()
                .filter(|s| arm_reads[arm].contains(&s.field_index))
                .map(|s| s.local_index)
                .collect(),
        }
    }

    fn selector(&self) -> ArmSelector<'_> {
        match self {
            Self::Variant { case_index, .. } => ArmSelector::Case(*case_index),
            Self::Slots { tags, .. } => ArmSelector::Tags(tags),
        }
    }

    /// This value with its locals as one exit binds them.
    fn renamed(&self, renames: &IndexMap<u32, u32>) -> Self {
        let rename = |local: u32| renames.get(&local).copied().unwrap_or(local);
        match self {
            Self::Variant {
                case_index,
                payload_local,
                payload_type,
            } => Self::Variant {
                case_index: *case_index,
                payload_local: rename(*payload_local),
                payload_type: *payload_type,
            },
            Self::Slots {
                tags,
                arm_reads,
                slots,
            } => Self::Slots {
                tags: tags.clone(),
                arm_reads: arm_reads.clone(),
                slots: slots
                    .iter()
                    .map(|s| BoundSlot {
                        local_index: rename(s.local_index),
                        ..*s
                    })
                    .collect(),
            },
        }
    }
}

/// The locals `arm` binds, and `binding` where it is the arm's pattern binding,
/// that a copy of the arm may bind afresh: every read of one lies in the arm,
/// in the skeleton, which a copy renames, and nothing else in the body binds it.
fn renamable_locals(engine: &Engine, arm: BlockId, binding: Option<u32>) -> Vec<u32> {
    let mut bound = bindings_under(engine, NodeRef::Block(arm));
    // Bound by the consumer's pattern, outside the arm.
    if let Some(binding) = binding {
        *bound.entry(binding).or_default() += 1;
    }
    // A binding or a read the body no longer holds stays in the use index; no
    // copy reaches it, so the census counts the body alone.
    let root = NodeRef::Block(engine.body.root());
    let everywhere = bindings_under(engine, root);
    let under_arm = |mut node: NodeRef| loop {
        if node == NodeRef::Block(arm) {
            return true;
        }
        let Some(parent) = engine.parent_of(node) else {
            return node != root;
        };
        node = parent;
    };
    bound
        .into_iter()
        .filter(|&(local, lets)| {
            everywhere.get(&local) == Some(&lets)
                && engine.promoted_read_count(local) == 0
                && engine
                    .local_reads(local)
                    .iter()
                    .all(|&read| under_arm(NodeRef::Expr(read)))
        })
        .map(|(local, _)| local)
        .collect()
}

/// How many `let`s and pattern bindings under `node` bind each local.
fn bindings_under(engine: &Engine, node: NodeRef) -> IndexMap<u32, u32> {
    let mut bound: IndexMap<u32, u32> = IndexMap::default();
    engine.body.for_each_node_under(node, |n| match n {
        NodeRef::Stmt(s) => {
            if let StmtKind::Let { local_index, .. } = engine.body.stmts[s].kind {
                *bound.entry(local_index).or_default() += 1;
            }
        }
        NodeRef::Pat(p) => {
            if let PatKind::Binding { local_index, .. } = engine.body.pats[p].kind {
                *bound.entry(local_index).or_default() += 1;
            }
        }
        NodeRef::Expr(_) | NodeRef::Block(_) => {}
    });
    bound
}

fn perform_fusion(
    engine: &mut Engine,
    outer_block: BlockId,
    stmts: &[StmtId],
    i: usize,
    info: FusionInfo,
    yields: bool,
) {
    let let_s = stmts[i];
    let if_s = stmts[i + 1];
    let span = engine.body.stmts[let_s].span;

    // Extract the LabeledBlock body from the Let statement.
    let StmtKind::Let {
        value: Some(let_value),
        ..
    } = &engine.body.stmts[let_s].kind
    else {
        unreachable!("guarded by check_fusion_preconditions")
    };
    let lv = let_value
        .as_expr()
        .expect("guarded by check_fusion_preconditions");
    let ExprKind::LabeledBlock {
        block: lb_block, ..
    } = &engine.body.exprs[lv].kind
    else {
        unreachable!("guarded by check_fusion_preconditions")
    };
    let lb_block = *lb_block;

    // Extract the arm blocks from the consumer statement.
    let (arms, result_type) = if let StmtKind::If {
        then_block,
        else_block,
        ..
    } = &engine.body.stmts[if_s].kind
    {
        (vec![Some(*then_block), *else_block], TypeTable::UNIT)
    } else {
        let match_expr =
            consumer_match(engine.body, if_s).expect("guarded by check_fusion_preconditions");
        let ExprKind::Match { arms, .. } = &engine.body.exprs[match_expr].kind else {
            unreachable!()
        };
        let bodies: Vec<Operand> = arms.iter().map(|arm| arm.body).collect();
        let result_type = engine.body.exprs[match_expr].type_id;
        let arms = bodies
            .into_iter()
            .map(|arm_body| {
                // A unit-valued arm whose value nothing reads (the `None`
                // case) contributes no block.
                let unit = arm_body
                    .as_value()
                    .is_some_and(|v| matches!(engine.body.values.kind(v), ValueKind::Unit));
                (yields || !unit).then(|| arm_body_operand_into_block(engine, arm_body, span))
            })
            .collect();
        (arms, result_type)
    };

    let pattern_binding = match &info.value {
        FusedValue::Variant {
            pattern_payload_binding,
            ..
        } => *pattern_payload_binding,
        FusedValue::Slots { .. } => None,
    };
    let value = bind_value(engine, info.value);
    let mut exits_at = vec![0usize; arms.len()];
    for exit in &info.exits {
        let selected = value
            .selector()
            .select(engine.body, exit_value(engine.body, exit.stmt))
            .expect("guarded by the fusion preconditions");
        exits_at[selected] += 1;
    }
    let renamable = arms
        .iter()
        .enumerate()
        .map(|(i, arm)| {
            if exits_at[i] < 2 {
                return Vec::new();
            }
            let mut locals: Vec<u32> = value
                .bound_by(i)
                .into_iter()
                .filter(|&local| Some(local) != pattern_binding)
                .collect();
            if let Some(arm) = arm {
                locals.extend(renamable_locals(
                    engine,
                    *arm,
                    pattern_binding.filter(|_| i == 0),
                ));
            }
            locals
        })
        .collect();
    // The fused block encloses the labeled block's body and the arms cloned into it.
    let mut enclosed = vec![NodeRef::Block(lb_block)];
    enclosed.extend(arms.iter().flatten().map(|b| NodeRef::Block(*b)));
    let fused_label = fresh_label(engine.body, fused_block_label(&info.label), &enclosed);
    let fusion = Fusion {
        label: &info.label,
        fused_label: &fused_label,
        temp_local: info.temp_local,
        arms,
        yields,
        span,
        value,
        renamable,
    };
    replace_exits(engine, &info.exits, |engine, s| {
        fuse_exit(engine, s, &fusion)
    });

    // The LB block becomes unreachable once the outer block drops the `let`;
    // taking its list moves the stmts rather than sharing them.
    let fused_stmts = std::mem::take(&mut engine.body.blocks[lb_block].stmts);
    let fused_body = engine.alloc_block(fused_stmts, span);
    let fused_stmt = if yields {
        let fused = engine.alloc_expr(
            ExprKind::LabeledBlock {
                label: fused_label,
                block: fused_body,
                result_type,
            },
            result_type,
            span,
        );
        let kind = match &engine.body.stmts[if_s].kind {
            StmtKind::Let {
                name,
                local_index,
                is_mut,
                type_id,
                skip_value_copy,
                ..
            } => StmtKind::Let {
                name: name.clone(),
                local_index: *local_index,
                is_mut: *is_mut,
                type_id: *type_id,
                value: Some(Operand::Expr(fused)),
                skip_value_copy: *skip_value_copy,
            },
            _ => StmtKind::Expr(Operand::Expr(fused)),
        };
        engine.alloc_stmt(kind, span)
    } else {
        engine.alloc_stmt(
            StmtKind::LabeledBlock {
                label: fused_label,
                block: fused_body,
            },
            span,
        )
    };

    // Replace the (let, if/match) pair with the single fused LabeledBlock stmt.
    let mut kept = Vec::with_capacity(stmts.len() - 1);
    kept.extend_from_slice(&stmts[..i]);
    kept.push(fused_stmt);
    kept.extend_from_slice(&stmts[i + 2..]);
    engine.set_block_stmts(outer_block, kept);
}

/// Allocate the locals the relocated arm bodies read. A `Match` arm's own
/// pattern binding slot is reused when it has one, so the arm body needs no
/// substitution for it.
fn bind_value(engine: &mut Engine, value: FusedValue) -> BoundValue {
    match value {
        FusedValue::Variant {
            case_index,
            payload_type,
            pattern_payload_binding,
        } => {
            let payload_local = pattern_payload_binding.unwrap_or_else(|| {
                engine.alloc_minted_local(FUSED_PAYLOAD, payload_type, /* is_mut */ false)
            });
            BoundValue::Variant {
                case_index,
                payload_local,
                payload_type,
            }
        }
        FusedValue::Slots {
            tags,
            arm_reads,
            slots,
        } => BoundValue::Slots {
            tags,
            arm_reads,
            slots: slots
                .into_iter()
                .map(|slot| {
                    let local_index = engine.alloc_minted_local(FUSED_SLOT, slot.type_id, false);
                    BoundSlot {
                        field_index: slot.field_index,
                        local_index,
                        type_id: slot.type_id,
                    }
                })
                .collect(),
        },
    }
}

/// `let local = value;`. Every exit binds the same `local`, so a value holding
/// a nested exit goes through a local of its own first: the nested exit's `let`
/// would otherwise run inside its own initializer.
fn bind_exit_value(
    engine: &mut Engine,
    label: &str,
    local: u32,
    type_id: TypeId,
    mut value: Operand,
    span: Span,
) -> Vec<StmtId> {
    let mut out = Vec::new();
    if let Operand::Expr(e) = value
        && has_break_to(engine.body, NodeRef::Expr(e), label)
    {
        let hoisted = engine.alloc_minted_local(HOISTED_VALUE, type_id, /* is_mut */ false);
        out.push(let_stmt(engine, hoisted, type_id, value, span));
        let name = engine.local_name(hoisted);
        value = Operand::Expr(engine.alloc_expr(
            ExprKind::Local {
                index: hoisted,
                name,
            },
            type_id,
            span,
        ));
    }
    out.push(let_stmt(engine, local, type_id, value, span));
    out
}

fn let_stmt(
    engine: &mut Engine,
    local: u32,
    type_id: TypeId,
    value: Operand,
    span: Span,
) -> StmtId {
    engine.alloc_stmt(
        StmtKind::Let {
            name: engine.local_name(local),
            local_index: local,
            is_mut: false,
            type_id,
            value: Some(value),
            skip_value_copy: false,
        },
        span,
    )
}

fn emit_variant_payload_let(
    engine: &mut Engine,
    payload: Option<Operand>,
    f: &Fusion,
    bound: &BoundValue,
    out: &mut Vec<StmtId>,
) {
    let BoundValue::Variant {
        payload_local,
        payload_type,
        ..
    } = *bound
    else {
        unreachable!("variant break under a slot fusion")
    };
    let value = payload.unwrap_or_else(|| engine.const_operand(ValueKind::Unit, payload_type));
    out.extend(bind_exit_value(
        engine,
        f.label,
        payload_local,
        payload_type,
        value,
        f.span,
    ));
}

/// The payload of a break whose case the fused arm does not take, kept as a
/// statement: it still evaluates at the break.
fn emit_untaken_payload(
    engine: &mut Engine,
    payload: Option<Operand>,
    span: Span,
    out: &mut Vec<StmtId>,
) {
    if let Some(payload @ Operand::Expr(_)) = payload {
        out.push(engine.alloc_stmt(StmtKind::Expr(payload), span));
    }
}

/// `let $fused_slot_k = <element k>;` for each slot `arm` reads. The elements
/// it does not read are dropped, which the precondition allows only for pure
/// ones.
fn emit_slot_lets(
    engine: &mut Engine,
    elements: &[Operand],
    arm: usize,
    f: &Fusion,
    bound: &BoundValue,
    out: &mut Vec<StmtId>,
) {
    let BoundValue::Slots {
        slots, arm_reads, ..
    } = bound
    else {
        unreachable!("slot break under a variant fusion")
    };
    for slot in slots
        .iter()
        .filter(|slot| arm_reads[arm].contains(&slot.field_index))
    {
        let value = elements[slot.field_index as usize];
        out.extend(bind_exit_value(
            engine,
            f.label,
            slot.local_index,
            slot.type_id,
            value,
            f.span,
        ));
    }
}

/// What exit `s` becomes: its payload bound, the consumer arm it selects, and a
/// `break` out of the fused block.
fn fuse_exit(engine: &mut Engine, s: StmtId, f: &Fusion) -> Vec<StmtId> {
    let value = exit_value(engine.body, s);
    let arm = f
        .selector()
        .select(engine.body, value)
        .expect("guarded by the fusion preconditions");
    let renames: IndexMap<u32, u32> = f.renamable[arm]
        .iter()
        .map(|&local| (local, engine.alloc_local_like(local)))
        .collect();
    let bound = f.value.renamed(&renames);
    let mut out = Vec::new();
    match &bound {
        BoundValue::Variant { .. } => {
            let (_, payload) =
                exit_case(engine.body, value).expect("guarded by the fusion preconditions");
            if arm == 0 {
                emit_variant_payload_let(engine, payload, f, &bound, &mut out);
            } else {
                emit_untaken_payload(engine, payload, f.span, &mut out);
            }
        }
        BoundValue::Slots { .. } => {
            let tuple = value
                .and_then(Operand::as_expr)
                .expect("guarded by the slot preconditions");
            let ExprKind::TupleLiteral { elements } = &engine.body.exprs[tuple].kind else {
                unreachable!("guarded by check_lb_breaks_are_tagged_tuples")
            };
            let elements = elements.clone();
            emit_slot_lets(engine, &elements, arm, f, &bound, &mut out);
        }
    }

    let mut tail = None;
    if let Some(block) = f.arms[arm] {
        let cloned = engine.clone_block_renaming(block, renames);
        let reads = TempReads {
            temp_local: f.temp_local,
            value: &bound,
        };
        subst_temp_reads_in_block(engine, cloned, &reads);
        let mut stmts = take_stmts(engine, cloned);
        if f.yields {
            let Some(StmtKind::Expr(value)) = stmts.pop().map(|s| &engine.body.stmts[s].kind)
            else {
                unreachable!("an arm block holds its body as its one statement")
            };
            tail = split_tail(engine, *value, &mut stmts);
        }
        out.extend(stmts);
    }

    // Emit `break fused_label;` unless the last emitted statement already
    // terminates control flow.
    if !out.last().is_some_and(|s| engine.body.terminates(*s)) {
        let brk = engine.alloc_stmt(
            StmtKind::Break {
                label: Some(f.fused_label.to_owned()),
                value: tail,
            },
            f.span,
        );
        out.push(brk);
    }
    out
}

/// The value an arm's `value` comes to, its statements appended to `stmts`,
/// looking through the blocks nothing breaks to; `None` once they end in a
/// jump. A block ending in anything else is its own value.
fn split_tail(engine: &mut Engine, mut value: Operand, stmts: &mut Vec<StmtId>) -> Option<Operand> {
    loop {
        let Some(inner) = value.as_expr().and_then(|e| engine.body.unbroken_block(e)) else {
            return Some(value);
        };
        let Some(&last) = engine.body.blocks[inner].stmts.last() else {
            return Some(value);
        };
        if engine.body.terminates(last) {
            stmts.extend(take_stmts(engine, inner));
            return None;
        }
        let StmtKind::Expr(next) = engine.body.stmts[last].kind else {
            return Some(value);
        };
        let mut inner_stmts = take_stmts(engine, inner);
        inner_stmts.pop();
        stmts.extend(inner_stmts);
        value = next;
    }
}

/// Redirect the consumer's reads of the fused temp — `VariantPayload(temp,
/// case)` or `temp.k` — to the locals [`bind_value`] allocated. Engine-routed
/// so each rewrite updates the use index (the new `Local` mention is
/// registered, the replaced node's children are orphaned but never queried
/// again).
fn subst_temp_reads_in_block(engine: &mut Engine, block: BlockId, f: &TempReads) {
    for s in engine.body.blocks[block].stmts.clone() {
        subst_temp_reads_in_stmt(engine, s, f);
    }
}

/// The fused temp, and the locals one exit bound in its place.
struct TempReads<'v> {
    temp_local: u32,
    value: &'v BoundValue,
}

fn subst_temp_reads_in_stmt(engine: &mut Engine, s: StmtId, f: &TempReads) {
    enum Shape {
        Expr(ExprId),
        ExprAndBlocks(Option<ExprId>, Vec<BlockId>),
        None,
    }
    let shape = match &engine.body.stmts[s].kind {
        // A promoted-constant value mentions no local — nothing to rewrite.
        StmtKind::LetDestructure { value, .. } | StmtKind::Expr(value) => {
            value.as_expr().map_or(Shape::None, Shape::Expr)
        }
        StmtKind::Let { value, .. } | StmtKind::Return { value } => value
            .and_then(Operand::as_expr)
            .map_or(Shape::None, Shape::Expr),
        StmtKind::If {
            condition,
            then_block,
            else_block,
        } => {
            let mut blocks = vec![*then_block];
            if let Some(eb) = else_block {
                blocks.push(*eb);
            }
            Shape::ExprAndBlocks(condition.as_expr(), blocks)
        }
        StmtKind::Loop { body: b } | StmtKind::LabeledBlock { block: b, .. } => {
            Shape::ExprAndBlocks(None, vec![*b])
        }
        StmtKind::Break { value, .. } => match value {
            Some(v) => v.as_expr().map_or(Shape::None, Shape::Expr),
            None => Shape::None,
        },
        StmtKind::Continue => Shape::None,
    };
    match shape {
        Shape::Expr(e) => {
            subst_temp_reads_in_expr(engine, e, f);
        }
        Shape::ExprAndBlocks(cond, blocks) => {
            if let Some(c) = cond {
                subst_temp_reads_in_expr(engine, c, f);
            }
            for b in blocks {
                subst_temp_reads_in_block(engine, b, f);
            }
        }
        Shape::None => {}
    }
}

/// The `Local` that replaces `e`, when `e` is one of the consumer's reads of
/// the fused temp.
fn replacement_for(engine: &Engine, e: ExprId, f: &TempReads) -> Option<ExprKind> {
    let body = &*engine.body;
    match f.value {
        BoundValue::Variant {
            case_index,
            payload_local,
            ..
        } => {
            let ExprKind::VariantPayload {
                expr: inner,
                case_index: ci,
                ..
            } = &body.exprs[e].kind
            else {
                return None;
            };
            (ci == case_index && is_local_operand(body, *inner, f.temp_local)).then(|| {
                ExprKind::Local {
                    index: *payload_local,
                    name: engine.local_name(*payload_local),
                }
            })
        }
        BoundValue::Slots { slots, .. } => {
            let ExprKind::FieldAccess {
                expr: inner,
                field_index,
                ..
            } = &body.exprs[e].kind
            else {
                return None;
            };
            if !is_local_operand(body, *inner, f.temp_local) {
                return None;
            }
            let slot = slots.iter().find(|s| s.field_index == *field_index)?;
            Some(ExprKind::Local {
                index: slot.local_index,
                name: engine.local_name(slot.local_index),
            })
        }
    }
}

fn subst_temp_reads_in_expr(engine: &mut Engine, e: ExprId, f: &TempReads) {
    if let Some(kind) = replacement_for(engine, e, f) {
        engine.replace_expr_kind(e, kind);
        return;
    }

    // Recurse into sub-expressions / sub-blocks (patterns excluded).
    enum Walk {
        Exprs(Vec<ExprId>),
        ExprsAndBlocks(Vec<ExprId>, Vec<BlockId>),
        Block(BlockId),
        None,
    }
    let walk = match &engine.body.exprs[e].kind {
        ExprKind::Binary { left, right, .. }
        | ExprKind::Index {
            expr: left,
            index: right,
        } => Walk::Exprs(
            [*left, *right]
                .into_iter()
                .filter_map(Operand::as_expr)
                .collect(),
        ),
        ExprKind::Assign { target, value } => {
            Walk::Exprs(std::iter::once(*target).chain(value.as_expr()).collect())
        }
        ExprKind::Unary { expr: inner, .. }
        | ExprKind::Cast { expr: inner, .. }
        | ExprKind::FieldAccess { expr: inner, .. }
        | ExprKind::VariantTag { expr: inner }
        | ExprKind::VariantTest { expr: inner, .. }
        | ExprKind::VariantPayload { expr: inner, .. }
        | ExprKind::ClosureToCanonical { functor: inner, .. }
        | ExprKind::GlobalVarSet { value: inner, .. } => {
            Walk::Exprs(inner.as_expr().into_iter().collect())
        }
        ExprKind::Call { args, .. } => {
            Walk::Exprs(args.iter().filter_map(|a| a.expr.as_expr()).collect())
        }
        ExprKind::CmRawCall { args, .. } => {
            Walk::Exprs(args.iter().filter_map(|o| o.as_expr()).collect())
        }
        ExprKind::IndirectCall { callee, args, .. } => {
            let mut v: Vec<ExprId> = callee.as_expr().into_iter().collect();
            v.extend(args.iter().filter_map(|o| o.as_expr()));
            Walk::Exprs(v)
        }
        ExprKind::StructLiteral { fields, .. } => {
            Walk::Exprs(fields.iter().filter_map(|f| f.value.as_expr()).collect())
        }
        ExprKind::TupleLiteral { elements } | ExprKind::ArrayLiteral { elements } => {
            Walk::Exprs(elements.iter().filter_map(|o| o.as_expr()).collect())
        }
        ExprKind::VariantConstruct { payload, .. } => {
            Walk::Exprs(payload.as_expr().into_iter().collect())
        }
        ExprKind::LabeledBlock { block, .. } => Walk::Block(*block),
        ExprKind::If {
            condition,
            then_branch,
            else_branch,
        } => {
            let mut blocks = vec![*then_branch];
            if let Some(eb) = else_branch {
                blocks.push(*eb);
            }
            Walk::ExprsAndBlocks(condition.as_expr().into_iter().collect(), blocks)
        }
        ExprKind::Match { expr, arms } => {
            let mut exprs: Vec<ExprId> = expr.as_expr().into_iter().collect();
            for arm in arms {
                if let Some(b) = arm.body.as_expr() {
                    exprs.push(b);
                }
                if let Some(g) = arm.guard.and_then(Operand::as_expr) {
                    exprs.push(g);
                }
            }
            Walk::Exprs(exprs)
        }
        ExprKind::Switch {
            scrutinee,
            arms,
            default,
            ..
        } => {
            let mut blocks = arms.clone();
            blocks.push(*default);
            Walk::ExprsAndBlocks(scrutinee.as_expr().into_iter().collect(), blocks)
        }
        _ => Walk::None,
    };
    match walk {
        Walk::Exprs(v) => {
            for id in v {
                subst_temp_reads_in_expr(engine, id, f);
            }
        }
        Walk::ExprsAndBlocks(exprs, blocks) => {
            for id in exprs {
                subst_temp_reads_in_expr(engine, id, f);
            }
            for b in blocks {
                subst_temp_reads_in_block(engine, b, f);
            }
        }
        Walk::Block(b) => {
            subst_temp_reads_in_block(engine, b, f);
        }
        Walk::None => {}
    }
}

// Value-producing threading (`apply_expr`): `match LB { … }` → `LB` in place.

struct ArmInfo {
    /// `None` for a wildcard arm; `Some(index)` for a `Variant` pattern.
    case_index: Option<u32>,
    binding: Option<u32>,
    body: Operand,
}

struct ThreadPlan {
    scrut: ExprId,
    label: String,
    lb_block: BlockId,
    arms: Vec<ArmInfo>,
    result_type: TypeId,
    unit_result: bool,
    exits: Vec<Exit>,
}

fn plan_threading(body: &Body, id: ExprId, slots: BindingSlots<'_>) -> Option<ThreadPlan> {
    let ExprKind::Match { expr: scrut, .. } = &body.exprs[id].kind else {
        return None;
    };
    plan_threading_of(body, id, scrut.as_expr()?, slots)
}

/// [`plan_threading`] for the match `id` with `scrut` as its scrutinee, which
/// it need not hold yet.
fn plan_threading_of(
    body: &Body,
    id: ExprId,
    scrut: ExprId,
    slots: BindingSlots<'_>,
) -> Option<ThreadPlan> {
    let ExprKind::Match { arms, .. } = &body.exprs[id].kind else {
        return None;
    };
    let ExprKind::LabeledBlock {
        label,
        block: lb_block,
        ..
    } = &body.exprs[scrut].kind
    else {
        return None;
    };
    let label = label.clone();
    let lb_block = *lb_block;

    let arm_infos: Vec<ArmInfo> = arms
        .iter()
        .map(|arm| arm_info(body, arm))
        .collect::<Option<_>>()?;

    if body.falls_through(lb_block) {
        return None;
    }

    let result_type = body.exprs[id].type_id;
    let unit_result = result_type == TypeTable::UNIT;

    let exits = validate_exits_in_block(body, lb_block, &label, &arm_infos, slots)?;

    let escapes: Vec<Escapes> = arm_infos
        .iter()
        .map(|arm| Escapes::of_operand(body, arm.body))
        .collect();
    if exits
        .iter()
        .any(|exit| escapes[selected_arm(body, exit.stmt, &arm_infos)].captured_at(&exit.scope))
    {
        return None;
    }
    Some(ThreadPlan {
        scrut,
        label,
        lb_block,
        arms: arm_infos,
        result_type,
        unit_result,
        exits,
    })
}

fn arm_info(body: &Body, arm: &ArmData) -> Option<ArmInfo> {
    if arm.guard.is_some() {
        return None;
    }
    match &body.pats[arm.pattern].kind {
        PatKind::Wildcard => Some(ArmInfo {
            case_index: None,
            binding: None,
            body: arm.body,
        }),
        PatKind::Variant {
            case_index,
            bindings,
            ..
        } => {
            let binding = single_payload_binding(body, bindings)?;
            Some(ArmInfo {
                case_index: Some(*case_index),
                binding,
                body: arm.body,
            })
        }
        _ => None,
    }
}

/// First arm a `VariantConstruct` of `case_index` selects: the same-case
/// `Variant` arm or a wildcard. Case A never matches a `Variant` pattern of
/// case B, so skipping non-matching variant arms is exact.
fn select_arm(arms: &[ArmInfo], case_index: u32) -> Option<usize> {
    arms.iter()
        .position(|a| a.case_index.is_none_or(|index| index == case_index))
}

/// The arm a validated exit selects.
fn selected_arm(body: &Body, exit: StmtId, arms: &[ArmInfo]) -> usize {
    let (case_index, _) =
        exit_case(body, exit_value(body, exit)).expect("guarded by plan_threading");
    select_arm(arms, case_index).expect("guarded by plan_threading")
}

/// [`ExitSink`] for threading: resolves each `break L:` exit to the arm it
/// selects and checks the arm's payload binding type.
struct ExitValidator<'a> {
    arms: &'a [ArmInfo],
    slots: BindingSlots<'a>,
}

impl ExitSink for ExitValidator<'_> {
    fn visit(&mut self, body: &Body, value: Option<Operand>) -> bool {
        let Some((case_index, payload)) = exit_case(body, value) else {
            return false;
        };
        let Some(idx) = select_arm(self.arms, case_index) else {
            return false;
        };
        if let Some(binding) = self.arms[idx].binding {
            let Some(p) = payload else {
                return false;
            };
            if !self.slots.holds(binding, body.operand_type(p)) {
                return false;
            }
        }
        true
    }
}

/// Validate every `break L:` exit, mirroring the value-discarding
/// [`check_lb_breaks_and_get_payload`] but resolving to arms rather than a
/// single payload type.
fn validate_exits_in_block(
    body: &Body,
    block: BlockId,
    label: &str,
    arms: &[ArmInfo],
    slots: BindingSlots<'_>,
) -> Option<Vec<Exit>> {
    let mut sink = ExitValidator { arms, slots };
    walk_exits(body, block, label, &mut sink)
}

fn perform_threading(engine: &mut Engine, match_id: ExprId, plan: ThreadPlan) {
    let mut enclosed = vec![NodeRef::Block(plan.lb_block)];
    enclosed.extend(
        plan.arms
            .iter()
            .filter_map(|arm| arm.body.as_expr().map(NodeRef::Expr)),
    );
    let fused_label = fresh_label(engine.body, threaded_block_label(&plan.label), &enclosed);
    replace_exits(engine, &plan.exits, |engine, s| {
        thread_exit(engine, s, &plan, &fused_label)
    });
    // Move the scrutinee's LabeledBlock kind onto the match node, killing the
    // vacated node first so the block is never double-claimed.
    engine.replace_expr_kind(plan.scrut, ExprKind::Dead);
    engine.replace_expr_kind(
        match_id,
        ExprKind::LabeledBlock {
            label: fused_label,
            block: plan.lb_block,
            result_type: plan.result_type,
        },
    );
}

/// What exit `s` becomes: its payload bound, a clone of the arm it selects, and
/// a `break` out of the threaded block carrying the arm's value.
fn thread_exit(
    engine: &mut Engine,
    s: StmtId,
    plan: &ThreadPlan,
    fused_label: &str,
) -> Vec<StmtId> {
    let span = engine.body.stmts[s].span;
    let mut out = Vec::new();
    let (case_index, payload) =
        exit_case(engine.body, exit_value(engine.body, s)).expect("guarded by plan_threading");
    let arm_idx = select_arm(&plan.arms, case_index).expect("guarded by plan_threading");
    let arm = &plan.arms[arm_idx];
    let arm_body = arm.body;
    let binding = arm.binding;

    // Bind or preserve the payload. An unbound effectful payload still runs
    // (source order: the payload evaluates at the break, before dispatch).
    if let Some(b_local) = binding {
        let payload_op = payload.expect("guarded by plan_threading");
        let type_id = engine.locals()[b_local as usize].type_id;
        out.extend(bind_exit_value(
            engine,
            &plan.label,
            b_local,
            type_id,
            payload_op,
            span,
        ));
    } else if let Some(p) = payload
        && p.as_expr().is_some()
    {
        out.push(engine.alloc_stmt(StmtKind::Expr(p), span));
    }

    // Clone the arm body and split it into leading statements plus the tail
    // value the fused break carries.
    let cloned = engine.clone_operand(arm_body);
    let tail = split_tail(engine, cloned, &mut out);

    match tail {
        Some(t) if !plan.unit_result => {
            out.push(engine.alloc_stmt(
                StmtKind::Break {
                    label: Some(fused_label.to_owned()),
                    value: Some(t),
                },
                span,
            ));
        }
        Some(t) => {
            // Unit match: evaluate an effectful tail as a statement and break
            // value-less, keeping the fused block unit-typed.
            if t.as_expr().is_some() {
                out.push(engine.alloc_stmt(StmtKind::Expr(t), span));
            }
            out.push(engine.alloc_stmt(
                StmtKind::Break {
                    label: Some(fused_label.to_owned()),
                    value: None,
                },
                span,
            ));
        }
        // A divergent arm already terminates; no fused break needed.
        None => {}
    }
    out
}

/// One scalarizable temp: what hands it its value, and the slots the body
/// projects.
struct SlotTempSroa {
    temp_local: u32,
    source: SlotSource,
    /// Projected slots in field order, each with the local that replaces it.
    slots: Vec<BoundSlot>,
    /// The name each slot is read under, for a materializing exit's projection.
    names: IndexMap<u32, String>,
    /// The declaring `let mut slot = <init>` each one needs ahead of the block:
    /// its type's zero, or `None`, a declaration without a value, where the
    /// type has no zero.
    inits: Vec<(u32, TypeId, Option<Operand>)>,
    span: Span,
}

/// Where a scalarized temp's value comes from.
enum SlotSource {
    /// `let temp = L: { …; break L: … }`.
    Labeled {
        label: String,
        lb_block: BlockId,
        /// Statements a `Block` wrapper ran before the labeled block, hoisted out.
        lead: Vec<StmtId>,
        exits: Vec<Exit>,
        /// The exits whose value is a merge, by that value's node.
        merged: IndexMap<ExprId, MergedExit>,
    },
    /// `let temp = match / if / switch …`, the merges nested in its arms
    /// included, all of which yield nothing once their tails assign the slots.
    Merge {
        merge: ExprId,
        merges: Vec<ExprId>,
        tails: Vec<Tail>,
    },
}

/// Where a merge hands over its value: the statement ending an arm's block, or
/// a `match` arm whose body is the value itself.
enum Tail {
    Stmt(StmtId),
    Arm { matched: ExprId, arm: usize },
}

impl SlotTempSroa {
    /// The local standing in for `temp.field_index`, if that slot is read.
    fn slot_of(&self, field_index: u32) -> Option<&BoundSlot> {
        self.slots.iter().find(|s| s.field_index == field_index)
    }
}

/// The rule giving each slot of a `let temp = L: { …; break L: [tag, slots…]; }`,
/// or of a `let temp = match …` whose arms build it, read only as `temp.k` a
/// local of its own, so the aggregate never exists. A merge needs no labeled
/// block: each arm's tail assigns the slots in its place.
pub(super) struct SlotTempSroaRule;

impl Rule for SlotTempSroaRule {
    fn apply_block(&self, engine: &mut Engine, block: BlockId) -> bool {
        let stmts = engine.body.blocks[block].stmts.clone();
        for (i, &s) in stmts.iter().enumerate() {
            let Some(plan) = plan_slot_temp_sroa(engine, s) else {
                continue;
            };
            perform_slot_temp_sroa(engine, block, &stmts, i, plan);
            return true;
        }
        false
    }
}

fn plan_slot_temp_sroa(engine: &mut Engine, let_s: StmtId) -> Option<SlotTempSroa> {
    let type_table = engine.type_table();
    let mut inits: Vec<(u32, TypeId, Option<Operand>)> = Vec::new();
    let body = &*engine.body;
    let StmtKind::Let {
        local_index: temp_local,
        value: Some(let_value),
        is_mut: false,
        ..
    } = &body.stmts[let_s].kind
    else {
        return None;
    };
    let temp_local = *temp_local;
    let lv = let_value.as_expr()?;
    let labeled = labeled_source(body, lv);
    // Ordered ahead of the read census below, which walks the whole body.
    match &labeled {
        Some((_, _, lb_block)) if body.falls_through(*lb_block) => return None,
        None if !yields_merge(body, lv) => return None,
        _ => {}
    }

    // Every read of the temp must be a `temp.k` projection — the block has no
    // aggregate left to hand any other — and exactly one `let` may declare it:
    // `clone_block` copies `local_index` verbatim, and a second copy's reads
    // would be rewritten to slot locals only the first copy's exits assign.
    // A skeleton read that is no projection fails the census, and the use index
    // finds one without walking the body. Only an attached read counts: the
    // index keeps reads an edit orphaned, which the walk never reaches.
    let projects_slot = |read: ExprId| {
        engine.parent_of(NodeRef::Expr(read)).is_some_and(|p| {
            matches!(p, NodeRef::Expr(fa) if matches!(&body.exprs[fa].kind,
                ExprKind::FieldAccess { expr: Operand::Expr(inner), .. } if *inner == read))
        })
    };
    if engine
        .local_reads(temp_local)
        .iter()
        .any(|&read| !projects_slot(read) && engine.is_attached(NodeRef::Expr(read)))
    {
        return None;
    }
    let mut reads = SlotReadCollector::whole_body(temp_local);
    reads.visit_node(body, NodeRef::Block(body.root()));
    assert!(
        reads.stopped || reads.slot_uses <= reads.direct_uses,
        "every slot read is also a direct read, so a completed census cannot \
         count more slot reads than direct ones"
    );
    if reads.stopped
        || reads.slot_uses == 0
        || reads.direct_uses != reads.slot_uses
        || reads.lets != 1
    {
        return None;
    }
    let mut fields: Vec<(u32, TypeId)> = reads.slots.into_iter().collect();
    fields.sort_by_key(|(field_index, _)| *field_index);
    let widest = fields
        .last()
        .map_or(0, |(field_index, _)| *field_index as usize);

    // Each slot local is declared once, before the block, so its definition
    // dominates every projection the consumer left behind; the exits assign it.
    // One with no zero value is declared without one, rather than by a `let`
    // per exit, which would leave reads no single definition dominates — and a
    // later fold would pick one arbitrarily.
    let span = body.stmts[let_s].span;
    let pads: Vec<Option<Pad>> = fields
        .iter()
        .map(|(_, type_id)| zero_pad(*type_id, type_table))
        .collect();

    // Only a materializing exit reads a field this pass wrote itself, and
    // `$value_copy$T` insertion is long past. Offer it where every slot is a
    // scalar, which value semantics copy for free, or where it is a call beside
    // a tuple, whose result nothing else holds.
    let scalar_slots = pads
        .iter()
        .all(|p| matches!(p, Some(Pad::Int(_) | Pad::Float(_) | Pad::Bool | Pad::Char)));
    let mut sink = SlotExitChecker {
        type_table,
        merged: IndexMap::default(),
        widest,
        wanted: fields.iter().map(|(field_index, _)| *field_index).collect(),
        scalar_slots,
        struct_arity: None,
        saw_tuple: false,
        saw_materialize: false,
    };
    let source = if let Some((lead, label, lb_block)) = labeled {
        let exits = walk_exits(body, lb_block, &label, &mut sink)?;
        SlotSource::Labeled {
            label,
            lb_block,
            lead,
            exits,
            merged: std::mem::take(&mut sink.merged),
        }
    } else {
        let mut walk = TailWalk {
            sink: &mut sink,
            type_table,
            merges: Vec::new(),
            tails: Vec::new(),
        };
        if !walk.merge(body, lv) {
            return None;
        }
        SlotSource::Merge {
            merge: lv,
            merges: walk.merges,
            tails: walk.tails,
        }
    };
    if !sink.admissible() {
        return None;
    }

    let option = OptionCases::of(type_table);
    let mut slots = Vec::with_capacity(fields.len());
    for ((field_index, type_id), pad) in fields.into_iter().zip(pads) {
        let init = pad.map(|pad| {
            let (kind, init_type) = pad.constant(&option);
            engine.const_operand(kind, init_type)
        });
        let local_index = engine.alloc_minted_local(SROA_SLOT, type_id, /* is_mut */ true);
        slots.push(BoundSlot {
            field_index,
            local_index,
            type_id,
        });
        inits.push((local_index, type_id, init));
    }
    Some(SlotTempSroa {
        temp_local,
        source,
        slots,
        names: reads.slot_names,
        inits,
        span,
    })
}

/// `L: { … }`, or `{ lead…; L: { … } }`: the statements ahead of the labeled
/// block, its label, and its block. `let_block_flatten` normalises
/// `let x = { stmts…; tail }`, but this tail is a labeled block rather than a
/// plain value, so the wrapper can still be in place.
fn labeled_source(body: &Body, value: ExprId) -> Option<(Vec<StmtId>, String, BlockId)> {
    let (lead, lb_expr) = match body.unbroken_block(value) {
        Some(b) => {
            let (&last, lead) = body.blocks[b].stmts.split_last()?;
            let StmtKind::Expr(Operand::Expr(tail)) = &body.stmts[last].kind else {
                return None;
            };
            (lead.to_vec(), *tail)
        }
        None => (Vec::new(), value),
    };
    let ExprKind::LabeledBlock {
        label,
        block: lb_block,
        ..
    } = &body.exprs[lb_expr].kind
    else {
        return None;
    };
    Some((lead, label.clone(), *lb_block))
}

/// Whether `e` chooses among arms that each yield its value.
fn is_merge(body: &Body, e: ExprId) -> bool {
    matches!(
        body.exprs[e].kind,
        ExprKind::If {
            else_branch: Some(_),
            ..
        } | ExprKind::Match { .. }
            | ExprKind::Switch { .. }
    )
}

/// A merge, or a block whose statements lead up to one, such as the
/// `{ let v = e; match tag(v) { … } }` a stored variant return leaves. A block
/// ending in a literal is `sroa`'s to split.
fn yields_merge(body: &Body, e: ExprId) -> bool {
    is_merge(body, e)
        || body
            .unbroken_block(e)
            .and_then(|b| body.block_tail(b))
            .and_then(Operand::as_expr)
            .is_some_and(|tail| yields_merge(body, tail))
}

/// Every [`Tail`] of a merge and of the merges in its arms, once `sink` has
/// accepted the value each hands over. An arm that diverges hands over none.
struct TailWalk<'s, S> {
    sink: &'s mut S,
    type_table: &'s TypeTable,
    merges: Vec<ExprId>,
    tails: Vec<Tail>,
}

impl<S: ExitSink> TailWalk<'_, S> {
    fn merge(&mut self, body: &Body, e: ExprId) -> bool {
        self.merges.push(e);
        match &body.exprs[e].kind {
            ExprKind::If {
                then_branch,
                else_branch: Some(else_branch),
                ..
            } => self.block(body, *then_branch) && self.block(body, *else_branch),
            ExprKind::Switch { arms, default, .. } => arms
                .iter()
                .chain(std::iter::once(default))
                .all(|&b| self.block(body, b)),
            ExprKind::Match { arms, .. } => arms
                .iter()
                .enumerate()
                .all(|(arm, data)| self.tail(body, data.body, Tail::Arm { matched: e, arm })),
            _ => match body.unbroken_block(e) {
                Some(b) => self.block(body, b),
                None => false,
            },
        }
    }

    fn block(&mut self, body: &Body, block: BlockId) -> bool {
        let Some(&last) = body.blocks[block].stmts.last() else {
            return false;
        };
        match body.stmts[last].kind {
            StmtKind::Expr(value) => self.tail(body, value, Tail::Stmt(last)),
            _ => body.terminates(last),
        }
    }

    fn tail(&mut self, body: &Body, value: Operand, at: Tail) -> bool {
        if let Some(e) = value.as_expr() {
            if self.type_table.is_never(body.exprs[e].type_id) {
                return true;
            }
            if is_merge(body, e) || body.unbroken_block(e).is_some() {
                return self.merge(body, e);
            }
        }
        self.tails.push(at);
        self.sink.visit(body, Some(value))
    }
}

/// A `break L: <merge>`: the merges its value passes through and the tails
/// that hand it over, which assign the slots in their place as a `let temp =
/// <merge>` source's do.
struct MergedExit {
    merges: Vec<ExprId>,
    tails: Vec<Tail>,
}

/// [`ExitSink`] for the slot rule. A literal exit hands over its own operands,
/// a merge each of its tails, anything else the aggregate, which the rewrite
/// binds and projects.
struct SlotExitChecker<'t> {
    type_table: &'t TypeTable,
    /// Each exit value that is a merge, by its node.
    merged: IndexMap<ExprId, MergedExit>,
    widest: usize,
    /// The field indices the consumer projects. A struct literal's fields are
    /// named rather than positional, so width says nothing about which are
    /// there, and [`SlotExitChecker::admissible`] wants the count.
    wanted: Vec<u32>,
    scalar_slots: bool,
    /// Arity of the struct the exits build, from the first literal that says.
    struct_arity: Option<usize>,
    saw_tuple: bool,
    saw_materialize: bool,
}

impl SlotExitChecker<'_> {
    /// A named struct is decomposed only when the reads cover every field.
    ///
    /// A `[tag, slots…]` tuple is a carrier `sroa_variant_return` made and
    /// nothing else knows, so an unread element of one is free to drop. Other
    /// passes recognise a named struct by its shape: `string_push` keys on
    /// `String`, whose `repr` a `s.len()` consumer never reads, and taking half
    /// of one leaves the object alive with that shape gone.
    ///
    /// A materializing exit needs a literal sibling. Alone it is pointless,
    /// since a block whose every exit calls out allocates on each of them
    /// anyway.
    fn admissible(&self) -> bool {
        match self.struct_arity {
            Some(arity) => {
                arity == self.wanted.len() && (self.scalar_slots || !self.saw_materialize)
            }
            None => self.saw_tuple || !self.saw_materialize,
        }
    }
}

impl ExitSink for SlotExitChecker<'_> {
    fn visit(&mut self, body: &Body, value: Option<Operand>) -> bool {
        let Some(e) = value.and_then(Operand::as_expr) else {
            return false;
        };
        if yields_merge(body, e) {
            let type_table = self.type_table;
            let mut walk = TailWalk {
                sink: &mut *self,
                type_table,
                merges: Vec::new(),
                tails: Vec::new(),
            };
            if !walk.merge(body, e) {
                return false;
            }
            let merged = MergedExit {
                merges: walk.merges,
                tails: walk.tails,
            };
            self.merged.insert(e, merged);
            return true;
        }
        match &body.exprs[e].kind {
            ExprKind::TupleLiteral { elements } => {
                self.saw_tuple = true;
                elements.len() > self.widest
            }
            ExprKind::StructLiteral { fields, .. } => {
                if self
                    .struct_arity
                    .replace(fields.len())
                    .is_some_and(|a| a != fields.len())
                {
                    return false;
                }
                self.wanted
                    .iter()
                    .all(|w| fields.iter().any(|f| f.field_index == *w))
            }
            kind => {
                self.saw_materialize = true;
                self.scalar_slots || matches!(kind, ExprKind::Call { .. })
            }
        }
    }
}

fn perform_slot_temp_sroa(
    engine: &mut Engine,
    outer_block: BlockId,
    stmts: &[StmtId],
    i: usize,
    plan: SlotTempSroa,
) {
    let span = plan.span;
    // The source yields nothing now, so it becomes a statement and the temp's
    // binding goes with it.
    let (lead, held) = match &plan.source {
        SlotSource::Labeled {
            label,
            lb_block,
            lead,
            exits,
            merged,
        } => {
            replace_exits(engine, exits, |engine, s| {
                scalarize_exit(engine, s, label, merged, &plan)
            });
            let held = StmtKind::LabeledBlock {
                label: label.clone(),
                block: *lb_block,
            };
            (lead.clone(), held)
        }
        SlotSource::Merge {
            merge,
            merges,
            tails,
        } => {
            scalarize_merge(engine, merges, tails, &plan);
            (Vec::new(), StmtKind::Expr(Operand::Expr(*merge)))
        }
    };

    // Every `temp.k` now reads the slot local instead. Collect first: the
    // rewrite only replaces expression kinds, so the ids stay valid.
    let mut hits = SlotAccessCollector {
        local_idx: plan.temp_local,
        hits: Vec::new(),
    };
    hits.visit_node(engine.body, NodeRef::Block(engine.body.root()));
    for (e, field_index) in hits.hits {
        let Some(slot) = plan.slot_of(field_index) else {
            continue;
        };
        engine.replace_expr_kind(
            e,
            ExprKind::Local {
                index: slot.local_index,
                name: engine.local_name(slot.local_index),
            },
        );
    }

    let held = engine.alloc_stmt(held, span);
    let mut kept = Vec::with_capacity(stmts.len() + plan.inits.len() + lead.len());
    kept.extend_from_slice(&stmts[..i]);
    kept.extend_from_slice(&lead);
    for (local_index, type_id, init) in plan.inits {
        let decl = engine.alloc_stmt(
            StmtKind::Let {
                name: engine.local_name(local_index),
                local_index,
                is_mut: true,
                type_id,
                value: init,
                skip_value_copy: false,
            },
            span,
        );
        kept.push(decl);
    }
    kept.push(held);
    kept.extend_from_slice(&stmts[i + 1..]);
    engine.set_block_stmts(outer_block, kept);
    engine.note_elided_local(plan.temp_local);
}

/// What `break L: [e0, …]` becomes: the slot assignments the projections read
/// and a value-less `break L`. A merge exit assigns them in its tails, and runs
/// as a statement ahead of the break.
fn scalarize_exit(
    engine: &mut Engine,
    s: StmtId,
    label: &str,
    merged: &IndexMap<ExprId, MergedExit>,
    plan: &SlotTempSroa,
) -> Vec<StmtId> {
    let StmtKind::Break {
        value: Some(Operand::Expr(exit)),
        ..
    } = engine.body.stmts[s].kind
    else {
        unreachable!("guarded by SlotExitChecker")
    };
    let span = engine.body.stmts[s].span;
    let mut out = match merged.get(&exit) {
        Some(m) => {
            scalarize_merge(engine, &m.merges, &m.tails, plan);
            vec![engine.alloc_stmt(StmtKind::Expr(Operand::Expr(exit)), span)]
        }
        None => slot_writes(engine, exit, plan, span),
    };
    let brk = engine.alloc_stmt(
        StmtKind::Break {
            label: Some(label.to_owned()),
            value: None,
        },
        span,
    );
    out.push(brk);
    out
}

/// Each tail of a merge assigns the slots in its place, and the merges it
/// passes through yield nothing.
fn scalarize_merge(engine: &mut Engine, merges: &[ExprId], tails: &[Tail], plan: &SlotTempSroa) {
    scalarize_tails(engine, tails, plan);
    for &m in merges {
        let node = &mut engine.body.exprs[m];
        node.type_id = TypeTable::UNIT;
        if let ExprKind::LabeledBlock { result_type, .. } = &mut node.kind {
            *result_type = TypeTable::UNIT;
        }
        engine.enqueue(NodeRef::Expr(m));
    }
}

/// What each merge tail becomes: the slot assignments, in the tail's place.
fn scalarize_tails(engine: &mut Engine, tails: &[Tail], plan: &SlotTempSroa) {
    for tail in tails {
        match *tail {
            Tail::Stmt(s) => {
                let StmtKind::Expr(Operand::Expr(value)) = engine.body.stmts[s].kind else {
                    unreachable!("guarded by SlotExitChecker")
                };
                let span = engine.body.stmts[s].span;
                let writes = slot_writes(engine, value, plan, span);
                replace_stmt(engine, s, writes);
            }
            Tail::Arm { matched, arm } => {
                let ExprKind::Match { expr, arms } = &engine.body.exprs[matched].kind else {
                    unreachable!("a `match` arm tail is held by a `match`")
                };
                let (expr, mut arms) = (*expr, arms.clone());
                let Operand::Expr(value) = arms[arm].body else {
                    unreachable!("guarded by SlotExitChecker")
                };
                let span = arms[arm].span;
                let writes = slot_writes(engine, value, plan, span);
                let block = engine.alloc_block(writes, span);
                let assigned = ExprKind::plain_block(block, TypeTable::UNIT, "slots");
                arms[arm].body = Operand::Expr(engine.alloc_expr(assigned, TypeTable::UNIT, span));
                engine.replace_expr_kind(matched, ExprKind::Match { expr, arms });
            }
        }
    }
}

/// The statements handing `exit`'s value to the slots the projections read.
fn slot_writes(engine: &mut Engine, exit: ExprId, plan: &SlotTempSroa, span: Span) -> Vec<StmtId> {
    let mut out = Vec::new();
    // A diverging exit hands over nothing: it stays for its effects alone.
    if engine
        .type_table()
        .is_never(engine.body.exprs[exit].type_id)
    {
        out.push(engine.alloc_stmt(StmtKind::Expr(Operand::Expr(exit)), span));
        return out;
    }
    // Field-carrying exits hand each operand straight to its slot; the rest bind
    // the aggregate first and project. `SlotExitChecker` admitted exactly these.
    let carried: Option<Vec<(u32, Operand)>> = match &engine.body.exprs[exit].kind {
        ExprKind::TupleLiteral { elements } => Some(
            elements
                .iter()
                .enumerate()
                .map(|(i, e)| (u32::try_from(i).expect("tuple arity"), *e))
                .collect(),
        ),
        ExprKind::StructLiteral { fields, .. } => {
            Some(fields.iter().map(|f| (f.field_index, f.value)).collect())
        }
        _ => None,
    };
    match carried {
        Some(carried) => {
            for (field_index, value) in carried {
                let kind = match plan.slot_of(field_index) {
                    Some(slot) => slot_assign(engine, slot, value, span),
                    // Unread: a promoted element is pure and drops with the
                    // aggregate, a skeleton one stays for its effects and its
                    // evaluation order.
                    None if value.as_expr().is_none() => continue,
                    None => StmtKind::Expr(value),
                };
                let stmt = engine.alloc_stmt(kind, span);
                out.push(stmt);
            }
        }
        None => scalarize_materialized_exit(engine, exit, plan, span, &mut out),
    }
    out
}

/// `$sroa_slot_N = value`, the statement every exit form ends up emitting.
fn slot_assign(engine: &mut Engine, slot: &BoundSlot, value: Operand, span: Span) -> StmtKind {
    let target = engine.alloc_expr(
        ExprKind::Local {
            index: slot.local_index,
            name: engine.local_name(slot.local_index),
        },
        slot.type_id,
        span,
    );
    StmtKind::Expr(Operand::Expr(engine.alloc_expr(
        ExprKind::Assign { target, value },
        TypeTable::UNIT,
        span,
    )))
}

/// An exit handing over the aggregate rather than its fields, usually a call.
/// Binding it and projecting keeps this path's allocation and removes the merge.
fn scalarize_materialized_exit(
    engine: &mut Engine,
    exit: ExprId,
    plan: &SlotTempSroa,
    span: Span,
    out: &mut Vec<StmtId>,
) {
    let agg_type = engine.body.exprs[exit].type_id;
    let index = engine.alloc_minted_local(SROA_AGG, agg_type, /* is_mut */ false);
    let name = engine.local_name(index);
    out.push(engine.alloc_stmt(
        StmtKind::Let {
            name: name.clone(),
            local_index: index,
            is_mut: false,
            type_id: agg_type,
            value: Some(Operand::Expr(exit)),
            skip_value_copy: true,
        },
        span,
    ));
    for slot in &plan.slots {
        let recv = engine.alloc_expr(
            ExprKind::Local {
                index,
                name: name.clone(),
            },
            agg_type,
            span,
        );
        let read = engine.alloc_expr(
            ExprKind::FieldAccess {
                expr: Operand::Expr(recv),
                field_index: slot.field_index,
                field_name: plan
                    .names
                    .get(&slot.field_index)
                    .expect("every slot was found by a read that named it")
                    .clone(),
            },
            slot.type_id,
            span,
        );
        let kind = slot_assign(engine, slot, Operand::Expr(read), span);
        out.push(engine.alloc_stmt(kind, span));
    }
}

/// Collects every `Local(temp).k` projection as `(node, field_index)`.
struct SlotAccessCollector {
    local_idx: u32,
    hits: Vec<(ExprId, u32)>,
}

impl NirRefVisitor for SlotAccessCollector {
    fn visit_node(&mut self, body: &Body, node: NodeRef) {
        if let NodeRef::Expr(e) = node
            && let ExprKind::FieldAccess {
                expr: inner,
                field_index,
                ..
            } = &body.exprs[e].kind
            && is_local_operand(body, *inner, self.local_idx)
        {
            self.hits.push((e, *field_index));
        }
        self.walk_node(body, node);
    }
}
