//! Variant return scalarization — the return-position dual of
//! [`super::sroa_param`]. A `variant` return becomes `[tag, payload slots…]`,
//! which [`super::multi_value_return`] already flattens; slot types key on the
//! payload's Wasm representation ([`slot_shape`]) and pads are never read.
//! Whatever the rewrite misses, [`rebox_stragglers`] wraps back into a variant.

use std::cell::Cell;

use crate::hashmap::{IndexMap, IndexSet};
use crate::nir::{FuncId, NirBinaryOp, NirFunction, NirLiteralPattern, NirLocal};
use crate::nir_arena::{
    ArenaStructField, ArmData, BlockId, BlockNode, Body, ExprId, ExprKind, ExprNode, NodeRef,
    Operand, PatKind, PatNode, StmtId, StmtKind, StmtNode,
};
use crate::nir_package::{NirPackage, Reshape, ReturnShape};
use crate::nir_value_graph::ValueKind;
use crate::primitive::PrimitiveType;
use crate::tir::{ResolvedType, TypeId};
use crate::token::Span;
use crate::type_table::TypeTable;

use cranelift_entity::EntityRef;

use super::arena_query;
use super::gate::{FunctionGate, GatedPass};
use crate::compiler_item::CompilerItem;
use crate::compiler_trace;
use crate::name;
use crate::nir_visitor::reachable_exprs;
use crate::parallel::Executor;

/// Widest result tuple the scalarized return may use, counting the tag. Matches
/// `super::multi_value_return`'s own cap, so the classifier that turns this
/// tuple into a Wasm multi-value signature never rejects it on arity.
const MAX_TUPLE_ARITY: usize = 8;

/// One case of `Option`, as the compiler-item registry declares it.
#[derive(Clone)]
struct OptionCase {
    name: String,
    index: u32,
}

/// `Option`'s two cases, read from the registry once the type table is in hand
/// so the rewrite never has to consult it again.
#[derive(Clone)]
pub(super) struct OptionCases {
    some: OptionCase,
    none: OptionCase,
}

impl OptionCases {
    /// The cases as the registry names them for `type_table`.
    pub(super) fn of(type_table: &TypeTable) -> Self {
        let case = |item| {
            let (_, _, name, index) = type_table.compiler_variant_case(item);
            OptionCase {
                name: name.to_string(),
                index,
            }
        };
        OptionCases {
            some: case(CompilerItem::OptionSome),
            none: case(CompilerItem::OptionNone),
        }
    }

    /// `Some(payload)` of `option_type`.
    fn some_of(&self, option_type: TypeId, payload: Operand) -> ExprKind {
        ExprKind::VariantConstruct {
            variant_type: option_type,
            case_index: self.some.index,
            case_name: self.some.name.clone(),
            payload,
        }
    }

    /// The payload of `option`, known to be a `Some`.
    fn some_payload(&self, option: Operand, payload_type: TypeId) -> ExprKind {
        ExprKind::VariantPayload {
            expr: option,
            case_index: self.some.index,
            payload_type,
        }
    }

    /// `None` of `option_type`.
    pub(super) fn none_of(&self, option_type: TypeId) -> ValueKind {
        ValueKind::UnitCase {
            variant_type: option_type,
            case_index: self.none.index,
        }
    }
}

/// The value that fills a slot the live case does not use. Resolved once, when
/// the type table is in hand, so the rewrite never has to consult it again.
#[derive(Clone, Copy)]
pub(super) enum Pad {
    Int(TypeId),
    Float(TypeId),
    Bool,
    Char,
    /// `None` of the slot's own `Option` type.
    NoneOf(TypeId),
}

impl Pad {
    /// The constant that fills the slot, with the type it fills it at.
    pub(super) fn constant(self, option: &OptionCases) -> (ValueKind, TypeId) {
        match self {
            Pad::Int(ty) => (ValueKind::Int(0, ty), ty),
            Pad::Float(ty) => (ValueKind::Float(0.0f64.to_bits(), ty), ty),
            Pad::Bool => (ValueKind::Bool(false), TypeTable::BOOL),
            Pad::Char => (ValueKind::Char('\0'), TypeTable::CHAR),
            Pad::NoneOf(option_type) => (option.none_of(option_type), option_type),
        }
    }
}

/// How a variant case's payload reaches the result tuple.
#[derive(Clone, Copy)]
struct CaseSlot {
    /// Index into [`Layout::slot_types`] (0-based, excluding the tag).
    index: usize,
    /// The live payload needs `Some(_)` to fit the slot (row 3 of the rule).
    wrap_in_some: bool,
}

/// Where one case's payload lives in the result tuple.
#[derive(Clone, Copy)]
enum CaseSlots {
    /// A unit case: the tag alone carries it.
    Absent,
    /// One slot, unwrapped through `Some` when the slot is an `Option` wrapper.
    Flat(CaseSlot),
}

impl CaseSlots {
    /// The single slot, or `None` for a unit case.
    fn flat(self) -> Option<CaseSlot> {
        match self {
            CaseSlots::Absent => None,
            CaseSlots::Flat(slot) => Some(slot),
        }
    }
}

/// The tuple a variant return is scalarized into. Derived from the variant type
/// alone, so every function returning that variant gets the same layout — which
/// is what lets `return g(x)` stay a bare tail call.
#[derive(Clone)]
struct Layout {
    /// The tuple type replacing the variant return type: `[i32, slots…]`.
    tuple_type: TypeId,
    /// Slot types, excluding the leading tag.
    slot_types: Vec<TypeId>,
    /// Pad per slot, positionally.
    slot_pads: Vec<Pad>,
    /// Per case index: where its payload lives.
    case_slots: Vec<CaseSlots>,
    /// Case names in declaration order, for spelling a case the rewrite mints.
    case_names: Vec<String>,
    /// Payload type per case, for typing a pattern binding.
    case_payloads: Vec<TypeId>,
    /// For the `Some` a wrapped slot carries and the `None` a pad mints.
    option: OptionCases,
}

impl Layout {
    /// The payload a binding or read of `case_index` receives. A unit case's is
    /// `()`, which [`slot_read`] produces without a slot.
    fn payload_read_type(&self, case_index: u32) -> TypeId {
        self.case_payloads[case_index as usize]
    }
}

/// A confirmed candidate: the function and the layout its variant return maps
/// to.
#[derive(Clone)]
struct Candidate {
    layout: Layout,
    /// The variant type the function returns, so a tail call can check that its
    /// callee shares the layout.
    variant_type: TypeId,
}

pub fn scalarize_variant_returns(project: &mut NirPackage, gate: &mut FunctionGate) -> bool {
    let dirty = gate.dirty_funcs(GatedPass::SroaVariantReturn, project.functions.len());
    let candidates = collect_and_validate(project, &dirty, gate.exec());
    let mut changed = !candidates.is_empty();
    for &key in candidates.keys() {
        compiler_trace!(
            "sroa_variant_return",
            "scalarizing {}",
            project.functions[key.index()].borrow().name
        );
    }
    let mut touched: IndexSet<usize> = IndexSet::default();
    rewrite_callees(project, &candidates, &mut touched);
    // Call sites are rewritten for everything scalarized so far, not just this
    // round's candidates. `nir/inline` runs after this pass and keeps copying
    // bodies, so a callee scalarized earlier acquires fresh call sites that no
    // round would otherwise revisit — and those sites are usually perfectly
    // handleable, just not yet bound. Reboxing them without trying would give
    // up the optimization on the very sites inlining just made hot.
    let scalarized = scalarized_returns(project);
    let mut all = candidates.clone();
    for (&key, (variant_type, layout)) in &scalarized {
        all.entry(key).or_insert_with(|| Candidate {
            layout: layout.clone(),
            variant_type: *variant_type,
        });
    }
    rewrite_call_sites(project, &all, gate.exec(), &mut touched);
    touched.extend(project.rename_reshaped(candidates.keys().copied(), gate.exec()));
    scalarize_variant_locals(project, &dirty, &mut touched, gate.exec());
    // A round with no new candidates still does work: `nir/inline` plants call
    // sites on callees scalarized earlier, and rewriting one is a change the
    // fixed-point loop has to see. Reporting only the candidate set let the
    // loop stop with a fresh tag no `const_fold` or `match_to_switch` ever read,
    // and made the `mark_changed` calls below dead.
    changed |= !touched.is_empty();
    for idx in touched {
        gate.mark_changed(FuncId::new(idx));
    }
    // Only now: whatever the rewrite above declined is a straggler, and it is
    // one the moment its callee's signature changed — not an iteration later.
    changed |= rebox_stragglers(project, &scalarized, gate);
    debug_assert_call_sites_rewritten(project);
    changed
}

// -----------------------------------------------------------------------
// Repair: reboxing a call site the scalarized form never reached
// -----------------------------------------------------------------------

/// Wrap every call the fast path did not bind back into the variant it used to
/// return, so the surrounding context sees the type it was written against:
/// `f(x)` ⇒ `{ let $t = f(x); match $t.0 { 0 => Ok($t.1!), _ => Err($t.2!) } }`.
/// This is what makes the rewrite sound without validation — `nir/inline` keeps
/// planting call sites after a callee's signature is already committed.
fn rebox_stragglers(
    project: &mut NirPackage,
    scalarized: &IndexMap<FuncId, (TypeId, Layout)>,
    gate: &mut FunctionGate,
) -> bool {
    if scalarized.is_empty() {
        return false;
    }
    let exec = gate.exec().clone();
    let reboxed = {
        let functions = &project.functions;
        exec.indices_where(functions.len(), |i| {
            let mut func = functions[i].borrow_mut();
            // Every step below keys on a call to a scalarized callee. Asked before
            // the body is taken, so a function it leaves alone is not written.
            if !func.calls_any(|id| scalarized.contains_key(id)) {
                return false;
            }
            let own_return = func.return_type;
            let mut body = func.body.take().expect("checked above");
            let span = func.span;
            let bound = handled_call_sites(&body, scalarized, own_return);
            let targets = straggler_calls(&body, scalarized, &bound);
            let reboxed = !targets.is_empty();
            for call in targets {
                compiler_trace!("sroa_variant_return", "reboxing a call in {}", func.name);
                rebox_call(&mut body, &mut func.locals, call, scalarized, span);
            }
            func.body = Some(body);
            reboxed
        })
    };
    for &i in &reboxed {
        gate.mark_changed(FuncId::new(i));
    }
    rebox_stragglers_in_globals(project, scalarized) | !reboxed.is_empty()
}

/// The same repair over the global initializers. They are never rewritten —
/// `used_in_globals` keeps a candidate a global calls out of the candidate set
/// — but that set is this round's, so a callee scalarized earlier and reached
/// from a global later has only the backstop. Unreachable while nothing plants
/// calls into an initializer, and the cost of covering it is this loop.
fn rebox_stragglers_in_globals(
    project: &mut NirPackage,
    scalarized: &IndexMap<FuncId, (TypeId, Layout)>,
) -> bool {
    let mut changed = false;
    for global in &mut project.globals {
        let (span, name) = (global.span, global.name.clone());
        // An initializer has no `return`, so no call in it is a pass-through
        // and the type `handled_call_sites` compares against is never read.
        let own_return = global.ty;
        let locals = &mut global.locals;
        let body = global.init.slot_expr_mut().body_mut();
        let bound = handled_call_sites(body, scalarized, own_return);
        let targets = straggler_calls(body, scalarized, &bound);
        if targets.is_empty() {
            continue;
        }
        compiler_trace!(
            "sroa_variant_return",
            "reboxing {} call(s) in global {name}",
            targets.len()
        );
        for call in targets {
            rebox_call(body, locals, call, scalarized, span);
        }
        changed = true;
    }
    changed
}

/// Functions this pass has already rewritten, with the variant they used to
/// return. Derived, not remembered: a tuple return whose shape is exactly some
/// variant's layout is one of ours.
fn scalarized_returns(project: &NirPackage) -> IndexMap<FuncId, (TypeId, Layout)> {
    let mut out: IndexMap<FuncId, (TypeId, Layout)> = IndexMap::default();
    for func_rc in &project.functions {
        let func = func_rc.borrow();
        let Some(key) = func.id else { continue };
        let Some(variant) = func.scalarized_from else {
            continue;
        };
        let Some(layout) = compute_layout(project, variant) else {
            continue;
        };
        if layout.tuple_type == func.return_type {
            out.insert(key, (variant, layout));
        }
    }
    out
}

/// Call nodes whose consumer already reads a tuple: a `let` whose declared type
/// is the callee's tuple, a `return` from a function returning that tuple, or an
/// exit from a labeled block of that type. The last is what `nir/inline` leaves
/// behind — a scalarized callee inlined into a rewritten call site becomes a
/// labeled block typed by the tuple, and its own tail calls now exit through
/// `break L: f(x)`.
/// One place a call's result is consumed at a type the consumer declares.
#[derive(Clone, Copy)]
struct CallSite {
    call: ExprId,
    callee: FuncId,
    /// The type the consumer reads the result at. For a `let` that is the
    /// binding's declared type; for a `return`, the function's own return type;
    /// for a labeled-block exit or tail, the block's result type.
    expected: TypeId,
    /// The local, when the consumer is a `let`.
    bound_local: Option<u32>,
    /// Whether the `let` rewrite can take this site. It destructures a binding
    /// whose initializer *is* the call, so a call reached through a branch arm
    /// is not one — `inline` plants those already rewritten, and they are here
    /// only so the repair leaves them alone.
    bindable: bool,
}

/// Every position in `body` where a consumer reads a call's result at a type it
/// declares: a `let` initializer, a `return`, a labeled-block exit, and such a
/// block's own tail. The module doc's [where a call's result is
/// read](self#where-a-calls-result-is-read) is why this is the only enumeration.
///
/// A `return` reaches further than the others on purpose — through an `If`
/// branch or a `Match` / `Switch` arm, because [`rewrite_return_value`] rewrites
/// those in place.
fn call_sites(body: &Body, own_return: TypeId) -> Vec<CallSite> {
    // A label reused at two different result types tells us nothing about which
    // block a `break` exits, so it is dropped rather than guessed at: guessing
    // wrong skips a rebox that was needed.
    let mut label_types: IndexMap<&str, Option<TypeId>> = IndexMap::default();
    for e in reachable_exprs(body) {
        if let ExprKind::LabeledBlock {
            label, result_type, ..
        } = &body.exprs[e].kind
        {
            label_types
                .entry(label.as_str())
                .and_modify(|t| {
                    if *t != Some(*result_type) {
                        *t = None;
                    }
                })
                .or_insert(Some(*result_type));
        }
    }
    let mut out = Vec::new();
    collect_call_sites(
        body,
        NodeRef::Block(body.root()),
        own_return,
        &label_types,
        &mut out,
    );
    out
}

fn collect_call_sites(
    body: &Body,
    node: NodeRef,
    own_return: TypeId,
    label_types: &IndexMap<&str, Option<TypeId>>,
    out: &mut Vec<CallSite>,
) {
    let mut direct = |value: Operand, expected: TypeId, bound_local: Option<u32>| {
        // Through a block tail as well as bare: by the time a later round sees
        // this site, `let_block_flatten` and friends may have wrapped the call
        // in a block, and a bare-only match would call the pass's own earlier
        // work a straggler.
        if let Some((callee, call)) = tail_call_site(body, value) {
            out.push(CallSite {
                call,
                callee,
                expected,
                bound_local,
                bindable: true,
            });
        } else {
            // Already-rewritten calls under a branch, courtesy of `inline`
            // expanding a callee whose `return match { … }` this pass rewrote.
            // The consumer, the branch node and the calls all arrive tuple-typed
            // together, so the repair must not treat them as stragglers.
            let mut reached = Vec::new();
            collect_return_tail_calls(body, value, expected, &mut reached);
            for site in reached {
                out.push(CallSite {
                    bound_local,
                    bindable: false,
                    ..site
                });
            }
        }
    };
    match node {
        NodeRef::Stmt(s) => match &body.stmts[s].kind {
            StmtKind::Let {
                type_id,
                value: Some(value),
                local_index,
                ..
            } => direct(*value, *type_id, Some(*local_index)),
            StmtKind::Let { value: None, .. } => {}
            StmtKind::Return { value: Some(value) } => {
                collect_return_tail_calls(body, *value, own_return, out);
            }
            StmtKind::Break {
                label: Some(label),
                value: Some(value),
            } => {
                if let Some(&Some(expected)) = label_types.get(label.as_str()) {
                    direct(*value, expected, None);
                }
            }
            _ => {}
        },
        NodeRef::Expr(e) => {
            if let ExprKind::LabeledBlock {
                block, result_type, ..
            } = &body.exprs[e].kind
                && let Some(value) = body.block_tail(*block)
            {
                direct(value, *result_type, None);
            }
        }
        NodeRef::Block(_) | NodeRef::Pat(_) => {}
    }
    body.for_each_child(node, |c| {
        collect_call_sites(body, c, own_return, label_types, out);
    });
}

/// Retype a block expression and the contract its exits agree on.
fn retype_block(body: &mut Body, e: ExprId, ty: TypeId) {
    body.exprs[e].type_id = ty;
    let ExprKind::LabeledBlock { result_type, .. } = &mut body.exprs[e].kind else {
        unreachable!("every block expression is a labeled block")
    };
    *result_type = ty;
}

/// Every call a consumer's value reaches in tail position: bare, through a block
/// tail, an `If` branch, or a `Match` / `Switch` arm — exactly the positions
/// [`return_value_scalarizable`] accepts and [`rewrite_return_value`] rewrites.
fn collect_return_tail_calls(body: &Body, op: Operand, expected: TypeId, out: &mut Vec<CallSite>) {
    let Some(e) = op.as_expr() else { return };
    let tail_of = |block: BlockId, out: &mut Vec<CallSite>| {
        if let Some(inner) = body.block_tail(block) {
            collect_return_tail_calls(body, inner, expected, out);
        }
    };
    if let Some(b) = body.unbroken_block(e) {
        tail_of(b, out);
        return;
    }
    match &body.exprs[e].kind {
        ExprKind::Call { func_id, .. } => out.push(CallSite {
            call: e,
            callee: *func_id,
            expected,
            bound_local: None,
            bindable: true,
        }),
        ExprKind::If {
            then_branch,
            else_branch,
            ..
        } => {
            tail_of(*then_branch, out);
            if let Some(b) = *else_branch {
                tail_of(b, out);
            }
        }
        ExprKind::Match { arms, .. } => {
            for arm in arms.clone() {
                collect_return_tail_calls(body, arm.body, expected, out);
            }
        }
        ExprKind::Switch { arms, default, .. } => {
            for b in arms.clone().into_iter().chain(std::iter::once(*default)) {
                tail_of(b, out);
            }
        }
        _ => {}
    }
}

/// The call nodes a consumer already reads as the callee's tuple — the repair's
/// "leave this one alone" set, derived from [`call_sites`].
fn handled_call_sites(
    body: &Body,
    scalarized: &IndexMap<FuncId, (TypeId, Layout)>,
    own_return: TypeId,
) -> IndexSet<ExprId> {
    call_sites(body, own_return)
        .into_iter()
        .filter(|s| {
            scalarized
                .get(&s.callee)
                .is_some_and(|(_, l)| l.tuple_type == s.expected)
        })
        .map(|s| s.call)
        .collect()
}

/// Calls to a scalarized callee left typed as the tuple where their consumer
/// expects the variant. One in drop position has no consumer, so nothing to fix.
fn straggler_calls(
    body: &Body,
    scalarized: &IndexMap<FuncId, (TypeId, Layout)>,
    handled: &IndexSet<ExprId>,
) -> Vec<ExprId> {
    let discarded = arena_query::discarded_exprs(body);
    let mut out = Vec::new();
    collect_straggler_calls(
        body,
        NodeRef::Block(body.root()),
        scalarized,
        handled,
        &discarded,
        &mut out,
    );
    out
}

fn collect_straggler_calls(
    body: &Body,
    node: NodeRef,
    scalarized: &IndexMap<FuncId, (TypeId, Layout)>,
    handled: &IndexSet<ExprId>,
    discarded: &IndexSet<ExprId>,
    out: &mut Vec<ExprId>,
) {
    if let NodeRef::Expr(e) = node
        && let ExprKind::Call { func_id, .. } = &body.exprs[e].kind
        && scalarized.contains_key(func_id)
        && !handled.contains(&e)
        && !discarded.contains(&e)
    {
        out.push(e);
    }
    body.for_each_child(node, |c| {
        collect_straggler_calls(body, c, scalarized, handled, discarded, out);
    });
}

/// Wrap `call` into `{ let $t = call; match $t.0 { k => Case($t.slot) … } }`,
/// typed by the variant the callee used to return.
fn rebox_call(
    body: &mut Body,
    locals: &mut Vec<NirLocal>,
    call: ExprId,
    scalarized: &IndexMap<FuncId, (TypeId, Layout)>,
    span: Span,
) {
    let ExprKind::Call { func_id, .. } = body.exprs[call].kind else {
        return;
    };
    let (variant_type, layout) = scalarized[&func_id].clone();
    let bound = Bound {
        prefix: "rebox",
        local_type: layout.tuple_type,
        block_type: variant_type,
        span,
    };
    bind_in_place(body, locals, call, &bound, |body, local_index, name| {
        rebuild_variant(body, local_index, name, variant_type, &layout, span)
    });
}

/// What [`bind_in_place`] binds `e` as, and what the block it leaves yields.
struct Bound {
    prefix: &'static str,
    local_type: TypeId,
    block_type: TypeId,
    span: Span,
}

/// Turn `e` into `{ let v = e; tail(v) }` in place. `e` moves to a fresh node
/// so its id can host the block, keeping every parent operand valid.
fn bind_in_place(
    body: &mut Body,
    locals: &mut Vec<NirLocal>,
    e: ExprId,
    bound: &Bound,
    tail: impl FnOnce(&mut Body, u32, &str) -> ExprId,
) {
    let span = bound.span;
    let local_index = NirLocal::push_minted(locals, bound.prefix, bound.local_type, false);
    let name = locals[local_index as usize].name.clone();
    let moved = body.take_expr(e);
    let value = body.exprs.push(moved);
    let let_stmt = body.stmts.push(StmtNode {
        kind: StmtKind::Let {
            name: name.clone(),
            local_index,
            is_mut: false,
            type_id: bound.local_type,
            value: Some(Operand::Expr(value)),
            skip_value_copy: true,
        },
        span,
    });
    let tail = tail(body, local_index, &name);
    let tail = body.stmts.push(StmtNode {
        kind: StmtKind::Expr(Operand::Expr(tail)),
        span,
    });
    let block = body.blocks.push(BlockNode {
        stmts: vec![let_stmt, tail],
        span,
    });
    body.exprs[e].kind = ExprKind::plain_block(block, bound.block_type, bound.prefix);
    body.exprs[e].type_id = bound.block_type;
}

/// `match tag { 0 => arm(0), …, _ => arm(last) }`. The last case is the
/// catch-all, so the match stays exhaustive whatever the tag holds.
fn case_match(
    body: &mut Body,
    tag: Operand,
    case_count: usize,
    type_id: TypeId,
    span: Span,
    mut arm: impl FnMut(&mut Body, u32) -> Operand,
) -> ExprId {
    let arms = (0..case_count)
        .map(|case_index| {
            let case_index = u32::try_from(case_index).expect("variant case index overflow");
            let arm_body = arm(body, case_index);
            let pattern = body.pats.push(PatNode {
                kind: if case_index as usize + 1 == case_count {
                    PatKind::Wildcard
                } else {
                    PatKind::Literal(NirLiteralPattern::I128(i128::from(case_index)))
                },
                span,
            });
            ArmData {
                pattern,
                guard: None,
                body: arm_body,
                span,
            }
        })
        .collect();
    body.exprs.push(ExprNode {
        kind: ExprKind::Match { expr: tag, arms },
        type_id,
        span,
    })
}

/// `match t.0 { k => Case(t.<slot>!) … }` — the variant a tuple local denotes.
/// Serves a call this pass declined and a temp it bound alike.
fn rebuild_variant(
    body: &mut Body,
    local_index: u32,
    name: &str,
    variant_type: TypeId,
    layout: &Layout,
    span: Span,
) -> ExprId {
    let tag = tuple_field(
        body,
        local_index,
        name,
        layout.tuple_type,
        0,
        TypeTable::I32,
        span,
    );
    case_match(
        body,
        tag,
        layout.case_names.len(),
        variant_type,
        span,
        |body, case_index| {
            let payload = layout.case_slots[case_index as usize].flat().map(|slot| {
                let read = tuple_field(
                    body,
                    local_index,
                    name,
                    layout.tuple_type,
                    slot.index + 1,
                    layout.slot_types[slot.index],
                    span,
                );
                if slot.wrap_in_some {
                    let payload_type = layout.case_payloads[case_index as usize];
                    Operand::Expr(body.exprs.push(ExprNode {
                        kind: layout.option.some_payload(read, payload_type),
                        type_id: payload_type,
                        span,
                    }))
                } else {
                    read
                }
            });
            match payload {
                Some(payload) => Operand::Expr(body.exprs.push(ExprNode {
                    kind: ExprKind::VariantConstruct {
                        variant_type,
                        case_index,
                        case_name: layout.case_names[case_index as usize].clone(),
                        payload,
                    },
                    type_id: variant_type,
                    span,
                })),
                None => constant(
                    body,
                    ValueKind::UnitCase {
                        variant_type,
                        case_index,
                    },
                    variant_type,
                ),
            }
        },
    )
}

/// `t.<field>` on a named local.
fn tuple_field(
    body: &mut Body,
    local_index: u32,
    local_name: &str,
    tuple_type: TypeId,
    field: usize,
    field_type: TypeId,
    span: Span,
) -> Operand {
    let recv = body.exprs.push(ExprNode {
        kind: ExprKind::Local {
            index: local_index,
            name: local_name.to_string(),
        },
        type_id: tuple_type,
        span,
    });
    Operand::Expr(body.exprs.push(ExprNode {
        kind: ExprKind::FieldAccess {
            expr: Operand::Expr(recv),
            field_index: u32::try_from(field).expect("slot index overflow"),
            field_name: field.to_string(),
        },
        type_id: field_type,
        span,
    }))
}

/// Every binding fed by a rewritten callee must now be typed by the tuple. A
/// survivor is a call site validation admitted but the rewrite did not reach,
/// and it reaches codegen as invalid Wasm rather than as a missed optimization
/// — so it is caught here, at the pass that caused it.
#[cfg(debug_assertions)]
fn debug_assert_call_sites_rewritten(project: &NirPackage) {
    let scalarized = scalarized_returns(project);
    for func_rc in &project.functions {
        let func = func_rc.borrow();
        let Some(body) = &func.body else { continue };
        if !body.calls_any(|id| scalarized.contains_key(id)) {
            continue;
        }

        // Nothing calls a scalarized function from a position no consumer
        // reads a tuple in. `rebox_stragglers` has run, so every such call is
        // either handled or wrapped back into its variant — and a call that is
        // neither is the shape that reaches codegen typed as a tuple where a
        // variant is expected. Asserting the invariant beats a fixture: the
        // hole it guards opens when `nir/inline` plants a call site after
        // validation, which no hand-written source can force, and this runs
        // over every fixture in the suite.
        let handled = handled_call_sites(body, &scalarized, func.return_type);
        let stragglers = straggler_calls(body, &scalarized, &handled);
        // `straggler_calls` descends from the root, so it never sees the nodes a
        // rewrite orphaned — the arena is not compacted, and reporting those
        // would flag code that no longer runs.
        assert!(
            stragglers.is_empty(),
            "variant-return SROA left {} unreboxed call(s) to a scalarized \
             function in `{}`",
            stragglers.len(),
            func.name
        );
        // Every `let` fed by a scalarized callee reads it as the tuple. Read off
        // the same site list as everything above, so this cannot be checking a
        // different set of bindings than the rewrite bound.
        for site in call_sites(body, func.return_type) {
            let Some(local) = site.bound_local else {
                continue;
            };
            let Some((_, layout)) = scalarized.get(&site.callee) else {
                continue;
            };
            assert!(
                site.expected == layout.tuple_type,
                "variant-return SROA left local {local} in `{}` typed by the variant \
                 its callee no longer returns",
                func.name
            );
        }
    }
    // Initializer bodies hold calls too, and `rebox_stragglers_in_globals` is
    // what keeps them repaired; check the same invariant over them so the
    // repair is not trusted on faith.
    for global in &project.globals {
        let body = global.init.slot_expr().body();
        let handled = handled_call_sites(body, &scalarized, global.ty);
        let stragglers = straggler_calls(body, &scalarized, &handled);
        assert!(
            stragglers.is_empty(),
            "variant-return SROA left {} unreboxed call(s) to a scalarized \
             function in global `{}`",
            stragglers.len(),
            global.name
        );
    }
}

#[cfg(not(debug_assertions))]
fn debug_assert_call_sites_rewritten(_: &NirPackage) {}

/// The callee of a `let` initializer and the call node itself, looking through a
/// block whose tail is the call — the shape `nir/inline` leaves when it expands
/// a one-call wrapper, and `let_block_flatten` when it hoists a receiver.
fn tail_call_site(body: &Body, op: Operand) -> Option<(FuncId, ExprId)> {
    let e = op.as_expr()?;
    if let Some(b) = body.unbroken_block(e) {
        return tail_call_site(body, body.block_tail(b)?);
    }
    match &body.exprs[e].kind {
        ExprKind::Call { func_id, .. } => Some((*func_id, e)),
        _ => None,
    }
}

fn tail_call_callee(body: &Body, op: Operand) -> Option<FuncId> {
    tail_call_site(body, op).map(|(f, _)| f)
}

/// Every callee this body tail-calls — the functions whose candidacy it is
/// tied to.
fn tail_call_callees(body: &Body) -> Vec<FuncId> {
    let mut out = Vec::new();
    for stmt in body.stmts.values() {
        if let StmtKind::Return { value: Some(v) } = &stmt.kind
            && let Some(f) = tail_call_callee(body, *v)
        {
            out.push(f);
        }
    }
    out
}

// -----------------------------------------------------------------------
// Phase 1: layout
// -----------------------------------------------------------------------

/// The variant declaration behind a return type, with its case payloads
/// substituted against the instance's type arguments.
fn variant_cases(project: &NirPackage, type_id: TypeId) -> Option<(Vec<String>, Vec<TypeId>)> {
    let (def, type_args) = match project.type_table.borrow().get(type_id) {
        ResolvedType::Variant { def, type_args } => (*def, type_args.clone()),
        _ => return None,
    };
    Some(project.variant_cases(def, &type_args)?.into_iter().unzip())
}

/// How a payload type reaches its slot.
enum SlotShape {
    /// No slot at all (`Unit` payload).
    Absent,
    /// The payload type is its own slot type, with `pad`.
    Direct(Pad),
    /// The slot is `Option<T>`; the live value needs `Some(_)`.
    Wrapped,
}

/// Classify a payload type against the slot rule in the module docs.
///
/// `None` means the payload has no result-vector representation: a
/// function-typed payload is an abstract `structref` (which the WIR layout
/// rejects for the same reason), and `v128` has no NIR literal to pad with.
fn slot_shape(payload: TypeId, type_table: &TypeTable) -> Option<SlotShape> {
    match type_table.get(payload) {
        ResolvedType::Unit => Some(SlotShape::Absent),
        ResolvedType::Primitive(prim) => match prim {
            PrimitiveType::I8
            | PrimitiveType::I16
            | PrimitiveType::I32
            | PrimitiveType::I64
            | PrimitiveType::U8
            | PrimitiveType::U16
            | PrimitiveType::U32
            | PrimitiveType::U64
            // A half is a `u16`, so it pads with an integer literal.
            | PrimitiveType::F16
            | PrimitiveType::Bf16 => Some(SlotShape::Direct(Pad::Int(payload))),
            PrimitiveType::F32 | PrimitiveType::F64 => Some(SlotShape::Direct(Pad::Float(payload))),
            PrimitiveType::Bool => Some(SlotShape::Direct(Pad::Bool)),
            PrimitiveType::Char => Some(SlotShape::Direct(Pad::Char)),
            PrimitiveType::V128 => None,
        },
        _ if is_reference_resource(payload, type_table) => Some(SlotShape::Wrapped),
        ResolvedType::Resource { .. } | ResolvedType::Enum { .. } | ResolvedType::Flags { .. } => {
            Some(SlotShape::Direct(Pad::Int(payload)))
        }
        ResolvedType::Struct { .. } | ResolvedType::Tuple(_) | ResolvedType::BuiltinArray(_) => {
            Some(SlotShape::Wrapped)
        }
        ResolvedType::Variant { .. } => {
            // `Option<X>` for a GC-ref `X` is already `ref null X`; wrapping it
            // again yields a variant whose payload is nullable, which
            // `nullable_ref` refuses to erase — so it would cost a real box.
            match type_table.as_option(payload) {
                Some(inner) if is_gc_ref(inner, type_table) => {
                    Some(SlotShape::Direct(Pad::NoneOf(payload)))
                }
                _ => Some(SlotShape::Wrapped),
            }
        }
        ResolvedType::Newtype { base_type, .. } => slot_shape(*base_type, type_table),
        ResolvedType::Shared(_) => unreachable!("erasure makes every cell a `MutRef`"),
        ResolvedType::Ref(_) | ResolvedType::MutRef(_)
            if type_table.cell_payload(payload).is_some() =>
        {
            Some(SlotShape::Wrapped)
        }
        ResolvedType::Ref(inner) | ResolvedType::MutRef(inner) => slot_shape(*inner, type_table),
        ResolvedType::Function { .. }
        | ResolvedType::Never
        | ResolvedType::TypeParam { .. }
        | ResolvedType::AssocParam { .. }
        | ResolvedType::TypePack { .. }
        | ResolvedType::PackElement { .. }
        | ResolvedType::AssocTypeProjection { .. }
        | ResolvedType::Unknown
        | ResolvedType::Error => None,
        ResolvedType::InferVar(var) | ResolvedType::PackVar { var, .. } => {
            panic!("{var} reached SROA slot shaping")
        }
    }
}

/// Whether a resource is a reference at Wasm level rather than an `i32`
/// handle: a resource object, or an extern handle.
fn is_reference_resource(type_id: TypeId, type_table: &TypeTable) -> bool {
    type_table.is_resource_object(type_id) || type_table.is_extern_handle(type_id)
}

/// Whether a type is a non-nullable GC reference at Wasm level — the payload
/// shape `wir_optimize::nullable_ref` collapses an `Option` around.
fn is_gc_ref(type_id: TypeId, type_table: &TypeTable) -> bool {
    match type_table.get(type_id) {
        ResolvedType::Resource { .. } => is_reference_resource(type_id, type_table),
        ResolvedType::Struct { .. }
        | ResolvedType::Variant { .. }
        | ResolvedType::Tuple(_)
        | ResolvedType::BuiltinArray(_) => true,
        ResolvedType::Newtype { base_type, .. } => is_gc_ref(*base_type, type_table),
        ResolvedType::Shared(_) => unreachable!("erasure makes every cell a `MutRef`"),
        ResolvedType::Ref(inner) | ResolvedType::MutRef(inner) => {
            type_table.cell_payload(type_id).is_some() || is_gc_ref(*inner, type_table)
        }
        ResolvedType::Primitive(_)
        | ResolvedType::Enum { .. }
        | ResolvedType::Flags { .. }
        | ResolvedType::Function { .. }
        | ResolvedType::Unit
        | ResolvedType::Never
        | ResolvedType::TypeParam { .. }
        | ResolvedType::AssocParam { .. }
        | ResolvedType::TypePack { .. }
        | ResolvedType::PackElement { .. }
        | ResolvedType::AssocTypeProjection { .. }
        | ResolvedType::Unknown
        | ResolvedType::Error => false,
        ResolvedType::InferVar(var) | ResolvedType::PackVar { var, .. } => {
            panic!("{var} reached SROA gc-ref test")
        }
    }
}

/// Compute the tuple layout for a variant return type, or `None` when the
/// variant does not fit the small-tuple model.
fn compute_layout(project: &NirPackage, variant_type: TypeId) -> Option<Layout> {
    let (case_names, case_payloads) = variant_cases(project, variant_type)?;
    if case_names.len() < 2 {
        return None;
    }
    // A 2-case `{Unit, GC ref}` variant is what `nullable_ref` erases to a bare
    // nullable ref. That already beats any tuple, so leave it alone.
    if is_nullable_ref_shape(&case_payloads, project) {
        return None;
    }

    let shapes = {
        let type_table = project.type_table.borrow();
        case_payloads
            .iter()
            .map(|&p| slot_shape(p, &type_table))
            .collect::<Option<Vec<_>>>()?
    };

    let mut slot_types: Vec<TypeId> = Vec::new();
    let mut slot_pads: Vec<Pad> = Vec::new();
    let mut case_slots: Vec<CaseSlots> = Vec::with_capacity(shapes.len());
    for (payload, shape) in case_payloads.iter().zip(&shapes) {
        let (slot_type, pad, wrap_in_some) = match shape {
            SlotShape::Absent => {
                case_slots.push(CaseSlots::Absent);
                continue;
            }
            SlotShape::Direct(pad) => (*payload, *pad, false),
            SlotShape::Wrapped => {
                // `wir_build` registers an `Option<T>` instance off the
                // declaration; without it the minted slot type has no WIR
                // registration and codegen panics.
                project.find_variant(
                    project
                        .type_table
                        .borrow()
                        .compiler_item_def(CompilerItem::Option)?,
                )?;
                let option_type = project.type_table.borrow_mut().make_option(*payload);
                (option_type, Pad::NoneOf(option_type), true)
            }
        };
        // Shared layout: a slot already carrying this type is reused, so
        // `Option<char>` stays `[i32, char]` instead of growing a second slot.
        let index = if let Some(i) = slot_types.iter().position(|&t| t == slot_type) {
            i
        } else {
            slot_types.push(slot_type);
            slot_pads.push(pad);
            slot_types.len() - 1
        };
        case_slots.push(CaseSlots::Flat(CaseSlot {
            index,
            wrap_in_some,
        }));
    }

    // A variant whose every case is a unit case is an `enum` in all but name;
    // the tag alone is not a tuple.
    if slot_types.is_empty() || 1 + slot_types.len() > MAX_TUPLE_ARITY {
        return None;
    }

    let tuple_type = {
        let mut elements = Vec::with_capacity(1 + slot_types.len());
        elements.push(TypeTable::I32);
        elements.extend(slot_types.iter().copied());
        project.type_table.borrow_mut().make_tuple(elements)
    };

    let type_table = project.type_table.borrow();
    let option = OptionCases::of(&type_table);

    Some(Layout {
        tuple_type,
        slot_types,
        slot_pads,
        case_slots,
        case_names,
        case_payloads,
        option,
    })
}

/// The `{Unit, Payload(GC ref)}` shape `wir_optimize::nullable_ref` erases.
fn is_nullable_ref_shape(payloads: &[TypeId], project: &NirPackage) -> bool {
    if payloads.len() != 2 {
        return false;
    }
    let type_table = project.type_table.borrow();
    let units = payloads
        .iter()
        .filter(|&&p| matches!(type_table.get(p), ResolvedType::Unit))
        .count();
    let refs = payloads
        .iter()
        .filter(|&&p| is_gc_ref(p, &type_table) && type_table.as_option(p).is_none())
        .count();
    units == 1 && refs == 1
}

// -----------------------------------------------------------------------
// Phase 2: candidates and validation
// -----------------------------------------------------------------------

// Trait methods carry the traffic: `Iterator::next` / `Deserializer::*` shapes
// are ~80% of what this widens on the parser benchmarks.
fn is_eligible(func: &NirFunction) -> bool {
    !func.is_dead && func.body.is_some() && func.only_reached_by_direct_call()
}

fn collect_and_validate(
    project: &NirPackage,
    dirty: &[FuncId],
    exec: &Executor,
) -> IndexMap<FuncId, Candidate> {
    let mut candidates: IndexMap<FuncId, Candidate> = IndexMap::default();
    let mut layout_cache: IndexMap<TypeId, Option<Layout>> = IndexMap::default();

    for &fid in dirty {
        let func = project.functions[fid.index()].borrow();
        if !is_eligible(&func) {
            continue;
        }
        let Some(key) = func.id else { continue };
        let variant_type = func.return_type;
        let layout = layout_cache
            .entry(variant_type)
            .or_insert_with(|| compute_layout(project, variant_type))
            .clone();
        let Some(layout) = layout else { continue };
        candidates.insert(
            key,
            Candidate {
                layout,
                variant_type,
            },
        );
    }

    // A tail call is fine when its callee already returns this variant's tuple,
    // whether it was scalarized in this round or an earlier one. Refusing the
    // earlier ones reboxed every tail call inlining exposed after its callee
    // was done — 50 of them on `cbor_twitter`, each an allocation the pass
    // exists to remove.
    let already: IndexMap<FuncId, TypeId> = project
        .functions
        .iter()
        .filter_map(|f| {
            let f = f.borrow();
            Some((f.id?, f.scalarized_from?))
        })
        .collect();

    // `return g(x)` ties the two signatures together: neither can take the
    // tuple unless both do. The gate offers only what changed, so a mutually
    // tail-recursive pair can arrive one at a time — and each is then refused
    // for the other's absence, in every round, forever. Pull in the tail-call
    // closure so the group is decided as the unit it is.
    let mut frontier: Vec<FuncId> = candidates.keys().copied().collect();
    while let Some(key) = frontier.pop() {
        let variant_type = candidates[&key].variant_type;
        let callees = {
            let func = project.functions[key.index()].borrow();
            let body = func
                .body
                .as_ref()
                .expect("is_eligible rejects a body-less function");
            tail_call_callees(body)
        };
        for callee in callees {
            if candidates.contains_key(&callee) || already.contains_key(&callee) {
                continue;
            }
            let func = project.functions[callee.index()].borrow();
            if !is_eligible(&func) || func.return_type != variant_type {
                continue;
            }
            let layout = layout_cache
                .entry(variant_type)
                .or_insert_with(|| compute_layout(project, variant_type))
                .clone();
            let Some(layout) = layout else { continue };
            candidates.insert(
                callee,
                Candidate {
                    layout,
                    variant_type,
                },
            );
            frontier.push(callee);
        }
    }

    // A candidate reached from a global initializer has no `let`-bound temp to
    // destructure there, and the initializer bodies carry no locals list to
    // mint one; drop any candidate a global mentions at all. This runs *before*
    // the fix-point, not after: a caller admitted only because `tail_ok` held
    // one of these would otherwise survive a refusal it depends on, and
    // `rewrite_return_value` retypes a tail call without rechecking its callee.
    let mut used_in_globals: IndexSet<FuncId> = IndexSet::default();
    for global in &project.globals {
        let body = global.init.slot_expr().body();
        collect_called(body, NodeRef::Block(body.root()), &mut used_in_globals);
    }
    candidates.retain(|k, _| !used_in_globals.contains(k));

    // A call site refutes only the candidate it calls, and the candidates only
    // shrink below, so a body calling none of them now never refutes one. The
    // arena holds every expression the body reaches, and some it no longer does.
    let functions = &project.functions;
    let callers = exec.indices_where(functions.len(), |i| {
        functions[i].borrow().body.as_ref().is_some_and(|body| {
            body.exprs.values().any(|node| {
                matches!(&node.kind, ExprKind::Call { func_id, .. } if candidates.contains_key(func_id))
            })
        })
    });

    // The tail-call rule couples caller and callee candidacy in both
    // directions, so refute to a fix-point: optimistic (assume-then-refute), so
    // a mutually tail-recursive group survives. Each round's refutations merge
    // in the order one walk would make them, which orders the removals.
    let type_table = &*project.type_table.borrow();
    while !candidates.is_empty() {
        let mut tail_ok = already.clone();
        for (&key, cand) in &candidates {
            tail_ok.insert(key, cand.variant_type);
        }
        let entries: Vec<(&FuncId, &Candidate)> = candidates.iter().collect();
        let unreturnable = exec.filter_map(&entries, |&(&key, cand)| {
            let func = functions[key.index()].borrow();
            let body = func
                .body
                .as_ref()
                .expect("is_eligible rejects a body-less function");
            let returns = Returns {
                body,
                cand,
                tail_ok: &tail_ok,
                type_table,
                builds: Cell::new(false),
            };
            // Every `Return` `rewrite_returns` reaches must turn into the result tuple.
            let scalarizable =
                arena_query::every_return(body, NodeRef::Block(body.root()), |value| {
                    value.is_some_and(|v| returns.value_scalarizable(v))
                });
            (!scalarizable || !returns.builds.get()).then_some(key)
        });
        let refuted_by_callers = exec.map(&callers, |&caller| {
            let func = functions[caller].borrow();
            let mut invalid: IndexSet<FuncId> = IndexSet::default();
            if let Some(body) = &func.body {
                let caller_ok = func
                    .id
                    .is_some_and(|id| candidates.contains_key(&id) || already.contains_key(&id));
                let rebind = Rebind::new(&func, type_table);
                invalidate_bad_call_sites(
                    body,
                    &func,
                    &rebind,
                    &candidates,
                    caller_ok,
                    &mut invalid,
                );
            }
            invalid
        });
        let invalid: IndexSet<FuncId> = unreturnable
            .into_iter()
            .chain(refuted_by_callers.into_iter().flatten())
            .collect();
        if invalid.is_empty() {
            break;
        }
        for k in &invalid {
            candidates.swap_remove(k);
        }
    }

    candidates
}

fn collect_called(body: &Body, node: NodeRef, out: &mut IndexSet<FuncId>) {
    if let NodeRef::Expr(e) = node
        && let ExprKind::Call { func_id, .. } = &body.exprs[e].kind
    {
        out.insert(*func_id);
    }
    body.for_each_child(node, |c| collect_called(body, c, out));
}

/// What deciding whether a candidate's returns scalarize reads.
struct Returns<'a> {
    body: &'a Body,
    cand: &'a Candidate,
    /// The callees a tail call may reach, each with the variant it returns.
    tail_ok: &'a IndexMap<FuncId, TypeId>,
    type_table: &'a TypeTable,
    /// Whether some leaf builds a case, returns a promoted one, or tail-calls
    /// a callee delivering the tuple. A function whose other leaves only read
    /// stored variants or diverge would trade no allocation for a tag test.
    builds: Cell<bool>,
}

impl Returns<'_> {
    /// The value of a `return`, in tail position. A `return` nested inside it
    /// is checked on its own by [`arena_query::every_return`].
    fn value_scalarizable(&self, op: Operand) -> bool {
        let (body, cand) = (self.body, self.cand);
        let Some(expr) = op.as_expr() else {
            return self.built(promoted_case(body, op).is_some());
        };
        if self.type_table.is_never(body.exprs[expr].type_id) {
            return true;
        }
        if let Some(b) = body.unbroken_block(expr) {
            return self.block_tail_scalarizable(b);
        }
        // A candidate's result is no stored variant: once that callee returns
        // the tuple, a later round passes the local's tuple through, and
        // destructuring it now would box it at the call for nothing.
        if let ExprKind::Local { index, .. } = &body.exprs[expr].kind
            && bound_call(body, *index).is_some_and(|f| self.tail_ok.contains_key(&f))
        {
            return false;
        }
        if is_stored_leaf(body, expr, cand) {
            return true;
        }
        match &body.exprs[expr].kind {
            ExprKind::VariantConstruct { variant_type, .. } => {
                self.built(*variant_type == cand.variant_type)
            }
            // `return g(x)` where `g` shares the variant, hence the layout: `g`
            // already returns this function's tuple, whichever round rewrote it.
            ExprKind::Call { func_id, .. } => self.built(
                self.tail_ok
                    .get(func_id)
                    .is_some_and(|&t| t == cand.variant_type),
            ),
            ExprKind::Local { index, .. } => {
                self.built(single_def_variant_construct(body, *index, cand).is_some())
            }
            ExprKind::If {
                then_branch,
                else_branch,
                ..
            } => {
                self.block_tail_scalarizable(*then_branch)
                    && else_branch.is_some_and(|b| self.block_tail_scalarizable(b))
            }
            ExprKind::Match { arms, .. } => arms.iter().all(|a| self.value_scalarizable(a.body)),
            ExprKind::Switch { arms, default, .. } => arms
                .iter()
                .chain(std::iter::once(default))
                .all(|&b| self.block_tail_scalarizable(b)),
            _ => false,
        }
    }

    fn built(&self, ok: bool) -> bool {
        if ok {
            self.builds.set(true);
        }
        ok
    }

    fn block_tail_scalarizable(&self, block: BlockId) -> bool {
        let Some(&last) = self.body.blocks[block].stmts.last() else {
            return false;
        };
        match &self.body.stmts[last].kind {
            StmtKind::Expr(e) => self.value_scalarizable(*e),
            StmtKind::Return { .. } => true,
            _ => false,
        }
    }
}

/// A read of a variant the function did not build, such as `return self.any`.
/// The rewrite destructures it into the tuple where it is read, so the case the
/// caller would have tested is tested once, here.
fn is_stored_leaf(body: &Body, expr: ExprId, cand: &Candidate) -> bool {
    body.exprs[expr].type_id == cand.variant_type
        && match &body.exprs[expr].kind {
            ExprKind::Local { index, .. } => {
                single_def_variant_construct(body, *index, cand).is_none()
            }
            ExprKind::GlobalVarGet { .. }
            | ExprKind::FieldAccess { .. }
            | ExprKind::Index { .. }
            | ExprKind::VariantPayload { .. } => true,
            _ => false,
        }
}

/// The case a promoted payload-less case returns, such as `return null`: it
/// has no `ExprId` to rewrite in place.
fn promoted_case(body: &Body, op: Operand) -> Option<u32> {
    op.as_value()?;
    body.built_case(op).map(|(case, _)| case)
}

/// A `let t = VariantConstruct(…)` whose only mention is the `return t` asking
/// about it — the shape `field_scalarize` leaves when a construction has to
/// happen before a later side effect. The rewrite retypes the binding in place,
/// so nothing moves and no trap or ordering analysis is needed. Returns the
/// construction.
fn single_def_variant_construct(body: &Body, local: u32, cand: &Candidate) -> Option<ExprId> {
    let mut defs: Vec<StmtId> = Vec::new();
    let mut reads = 0usize;
    count_local_def_use(
        body,
        NodeRef::Block(body.root()),
        local,
        &mut defs,
        &mut reads,
    );
    if defs.len() != 1 || reads != 1 {
        return None;
    }
    let def = defs[0];
    let StmtKind::Let { value, is_mut, .. } = &body.stmts[def].kind else {
        return None;
    };
    if *is_mut {
        return None;
    }
    let init = value.and_then(Operand::as_expr)?;
    match &body.exprs[init].kind {
        ExprKind::VariantConstruct { variant_type, .. } if *variant_type == cand.variant_type => {
            Some(init)
        }
        _ => None,
    }
}

/// The callee whose result a `let` binds `local` to.
fn bound_call(body: &Body, local: u32) -> Option<FuncId> {
    let mut defs: Vec<StmtId> = Vec::new();
    let mut reads = 0usize;
    count_local_def_use(
        body,
        NodeRef::Block(body.root()),
        local,
        &mut defs,
        &mut reads,
    );
    defs.iter().find_map(|&def| {
        let StmtKind::Let {
            value: Some(value), ..
        } = &body.stmts[def].kind
        else {
            return None;
        };
        tail_call_callee(body, *value)
    })
}

fn count_local_def_use(
    body: &Body,
    node: NodeRef,
    local: u32,
    defs: &mut Vec<StmtId>,
    reads: &mut usize,
) {
    match node {
        NodeRef::Stmt(s) => {
            if let StmtKind::Let { local_index, .. } = &body.stmts[s].kind
                && *local_index == local
            {
                defs.push(s);
            }
        }
        NodeRef::Expr(e) => {
            if let ExprKind::Local { index, .. } = &body.exprs[e].kind
                && *index == local
            {
                *reads += 1;
            }
        }
        NodeRef::Block(_) | NodeRef::Pat(_) => {}
    }
    body.for_each_child(node, |c| {
        count_local_def_use(body, c, local, defs, reads);
    });
}

// -----------------------------------------------------------------------
// Phase 2b: call-site validation
// -----------------------------------------------------------------------

/// Locals bound at the variant directly from a candidate call, and the callee
/// they came from. One bound at the tuple already reads it, and a bare read of
/// it wants the tuple: `sroa`'s write-back yields such a temp to a block of
/// that type, where a rebuilt variant does not fit.
fn bound_temps(
    body: &Body,
    candidates: &IndexMap<FuncId, Candidate>,
    own_return: TypeId,
) -> IndexMap<u32, FuncId> {
    let settled = settled_locals(body);
    call_sites(body, own_return)
        .into_iter()
        .filter_map(|site| {
            let local = site.bound_local.filter(|_| site.bindable)?;
            let cand = candidates.get(&site.callee)?;
            // Required whatever `is_mut` says — see [`settled_locals`].
            (settled.contains(&local) && site.expected == cand.variant_type)
                .then_some((local, site.callee))
        })
        .collect()
}

/// Locals bound exactly once and never assigned again. A `let mut` over one of
/// them is an immutable binding wearing a `mut` — the residue of a `?`-desugar
/// or an inlining that `elide_local` did not tidy — and the rewrite, which
/// retypes the local and every read of it, is exact on it. A local with a
/// second definition is not: the pooled `$hfs_call_*` temps take one index for
/// two live bindings, and retyping the index would retype both.
pub(crate) fn settled_locals(body: &Body) -> IndexSet<u32> {
    let mut defs: IndexMap<u32, u32> = IndexMap::default();
    let mut reassigned: IndexSet<u32> = IndexSet::default();
    collect_defs(
        body,
        NodeRef::Block(body.root()),
        &mut defs,
        &mut reassigned,
    );
    defs.into_iter()
        .filter(|&(local, count)| count == 1 && !reassigned.contains(&local))
        .map(|(local, _)| local)
        .collect()
}

fn collect_defs(
    body: &Body,
    node: NodeRef,
    defs: &mut IndexMap<u32, u32>,
    reassigned: &mut IndexSet<u32>,
) {
    match node {
        NodeRef::Stmt(s) => {
            if let StmtKind::Let { local_index, .. } = &body.stmts[s].kind {
                *defs.entry(*local_index).or_insert(0) += 1;
            }
        }
        NodeRef::Expr(e) => {
            // Every local the target mentions, not just a bare `Local` root:
            // `h.seen = v` writes through `h`, so `h`'s `mut` is load-bearing
            // and the binding is not settled. Marking the whole target
            // conservatively also covers index and nested projections.
            if let ExprKind::Assign { target, .. } = &body.exprs[e].kind {
                mark_locals(body, NodeRef::Expr(*target), reassigned);
            }
        }
        NodeRef::Block(_) | NodeRef::Pat(_) => {}
    }
    body.for_each_child(node, |c| collect_defs(body, c, defs, reassigned));
}

/// Record every local read anywhere under `node`.
fn mark_locals(body: &Body, node: NodeRef, out: &mut IndexSet<u32>) {
    if let NodeRef::Expr(e) = node
        && let ExprKind::Local { index, .. } = &body.exprs[e].kind
    {
        out.insert(*index);
    }
    body.for_each_child(node, |c| mark_locals(body, c, out));
}

/// Invalidate any candidate whose result is consumed by something other than an
/// immediate destructure.
fn invalidate_bad_call_sites(
    body: &Body,
    func: &NirFunction,
    rebind: &Rebind,
    candidates: &IndexMap<FuncId, Candidate>,
    caller_ok: bool,
    invalid: &mut IndexSet<FuncId>,
) {
    let settled = settled_locals(body);
    let sites = call_sites(body, func.return_type);
    let bound: IndexMap<u32, FuncId> = sites
        .iter()
        .filter_map(|site| {
            let local = site.bound_local?;
            (settled.contains(&local) && candidates.contains_key(&site.callee))
                .then_some((local, site.callee))
        })
        .collect();
    // A bound temp whose address is taken is not a pure destructure target.
    for (&local, &f) in &bound {
        if func.address_taken_locals.contains(&local) {
            invalid.insert(f);
        }
    }
    // Call nodes the rewrite handles where they stand, so the node itself is not
    // an escape.
    //
    // Signatures are still un-rewritten here, so a `return g(x)` site reads its
    // result at *this* function's variant, never at `g`'s tuple — `caller_ok`,
    // not the type, is what marks it a pass-through. Without it the site would
    // need a rebox, so the callee is refused and the fix-point propagates that.
    // A `break` or labeled-block exit is left to the repair.
    let mut accepted: IndexSet<ExprId> = IndexSet::default();
    for site in &sites {
        if !candidates.contains_key(&site.callee) {
            continue;
        }
        match site.bound_local {
            Some(local) if settled.contains(&local) => {
                accepted.insert(site.call);
            }
            Some(_) => {}
            None => {
                if !caller_ok {
                    invalid.insert(site.callee);
                }
                accepted.insert(site.call);
            }
        }
    }
    check_uses(
        body,
        NodeRef::Block(body.root()),
        candidates,
        &bound,
        rebind,
        &accepted,
        invalid,
    );
}

fn check_uses(
    body: &Body,
    node: NodeRef,
    candidates: &IndexMap<FuncId, Candidate>,
    bound: &IndexMap<u32, FuncId>,
    rebind: &Rebind,
    accepted: &IndexSet<ExprId>,
    invalid: &mut IndexSet<FuncId>,
) {
    match node {
        NodeRef::Stmt(_) => {}
        NodeRef::Expr(e) => {
            match &body.exprs[e].kind {
                // A destructuring read of a bound temp; its `Local` child must
                // not then be counted as a bare escape.
                ExprKind::VariantTag { expr }
                | ExprKind::VariantTest { expr, .. }
                | ExprKind::VariantPayload { expr, .. } => {
                    if bound_callee(body, *expr, bound).is_some() {
                        return;
                    }
                }
                ExprKind::Match { expr: scrut, arms } => {
                    let via_temp = bound_callee(body, *scrut, bound);
                    let via_call = call_callee(body, *scrut).filter(|f| candidates.contains_key(f));
                    if via_temp.is_some() || via_call.is_some() {
                        let arms = arms.clone();
                        let rewritable = via_temp
                            .or(via_call)
                            .and_then(|f| candidates.get(&f))
                            .is_some_and(|c| arms_are_one_level(body, &arms, rebind, &c.layout));
                        if !rewritable {
                            invalid.extend(via_temp.into_iter().chain(via_call));
                        }
                        for a in &arms {
                            if let Some(g) = a.guard {
                                check_uses_operand(
                                    body, g, candidates, bound, rebind, accepted, invalid,
                                );
                            }
                            check_uses_operand(
                                body, a.body, candidates, bound, rebind, accepted, invalid,
                            );
                        }
                        return;
                    }
                }
                // Rebuilt from the tuple by `rewrite_temp_uses`.
                ExprKind::Local { .. } => {
                    return;
                }
                // A candidate call at a position `accepted` does not list has
                // no place to bind its results. Descending into an accepted
                // call's arguments is deliberate: an argument that mentions
                // another bound temp bare is still an escape.
                ExprKind::Call { func_id, .. } => {
                    if candidates.contains_key(func_id) && !accepted.contains(&e) {
                        invalid.insert(*func_id);
                    }
                }
                _ => {}
            }
        }
        NodeRef::Block(_) | NodeRef::Pat(_) => {}
    }
    body.for_each_child(node, |c| {
        check_uses(body, c, candidates, bound, rebind, accepted, invalid);
    });
}

fn check_uses_operand(
    body: &Body,
    op: Operand,
    candidates: &IndexMap<FuncId, Candidate>,
    bound: &IndexMap<u32, FuncId>,
    rebind: &Rebind,
    accepted: &IndexSet<ExprId>,
    invalid: &mut IndexSet<FuncId>,
) {
    if let Some(e) = op.as_expr() {
        check_uses(
            body,
            NodeRef::Expr(e),
            candidates,
            bound,
            rebind,
            accepted,
            invalid,
        );
    }
}

fn bound_callee(body: &Body, op: Operand, bound: &IndexMap<u32, FuncId>) -> Option<FuncId> {
    let e = op.as_expr()?;
    let ExprKind::Local { index, .. } = &body.exprs[e].kind else {
        return None;
    };
    bound.get(index).copied()
}

fn call_callee(body: &Body, op: Operand) -> Option<FuncId> {
    let e = op.as_expr()?;
    match &body.exprs[e].kind {
        ExprKind::Call { func_id, .. } => Some(*func_id),
        _ => None,
    }
}

/// How a payload binding is re-minted as a `let` at the call site.
enum Rebound {
    /// The slot read lands in the local unchanged, under the local's own
    /// declared type.
    Direct { let_type: TypeId },
    /// The local's address is taken, so it lives in a cell; the re-minted
    /// binding puts the slot read in a cell as lowering did.
    Celled { cell: TypeId },
}

/// Per-function facts deciding whether a payload binding can be re-minted, and
/// in what form. A local a retained parameter aliases cannot: the alias is
/// established outside this body, and the `let` would not re-establish it.
/// Neither can one whose declared type is neither the payload nor its cell —
/// local indices are pooled, so a declaration matching neither belongs to
/// another binding.
struct Rebind<'t> {
    type_table: &'t TypeTable,
    local_types: Vec<TypeId>,
}

impl<'t> Rebind<'t> {
    fn new(func: &NirFunction, type_table: &'t TypeTable) -> Self {
        Self {
            type_table,
            local_types: func.locals.iter().map(|l| l.type_id).collect(),
        }
    }

    /// `payload_type` is what the slot read produces. A reference to an object
    /// is the object at WIR level (`wir_build::context`), so it binds the
    /// object as it is; a cell does not.
    fn rebound(&self, local: u32, payload_type: TypeId) -> Option<Rebound> {
        let tt = self.type_table;
        let declared = self.local_types[local as usize];
        if declared == payload_type {
            return Some(Rebound::Direct { let_type: declared });
        }
        if let Some(held) = tt.cell_payload(declared) {
            return (held == payload_type).then_some(Rebound::Celled { cell: declared });
        }
        (tt.peel_refs(declared) == payload_type).then_some(Rebound::Direct { let_type: declared })
    }
}

fn arms_are_one_level(body: &Body, arms: &[ArmData], rebind: &Rebind, layout: &Layout) -> bool {
    arms.iter()
        .all(|a| arm_is_one_level(body, a, rebind, layout))
}

/// One level deep over the scrutinee's own variant, binding at most one name
/// the rewrite can re-mint. A nested pattern (`Ok(Some(x))`) is rejected rather
/// than peeled — peeling is where the WIR pass's complexity lives.
fn arm_is_one_level(body: &Body, arm: &ArmData, rebind: &Rebind, layout: &Layout) -> bool {
    match &body.pats[arm.pattern].kind {
        PatKind::Wildcard => true,
        PatKind::Variant {
            case_index,
            bindings,
            ..
        } => match bindings.as_slice() {
            [] => true,
            [b] => match body.pats[*b].kind {
                PatKind::Binding { local_index, .. } => rebind
                    .rebound(local_index, layout.payload_read_type(*case_index))
                    .is_some(),
                PatKind::Wildcard => true,
                _ => false,
            },
            _ => false,
        },
        PatKind::Binding { .. }
        | PatKind::Literal(_)
        | PatKind::Tuple(_, _)
        | PatKind::Enum { .. }
        | PatKind::Struct { .. }
        | PatKind::Or(_)
        | PatKind::ConstantValue { .. }
        | PatKind::Range { .. } => false,
    }
}

// -----------------------------------------------------------------------
// Phase 3a: callee rewrite
// -----------------------------------------------------------------------

fn rewrite_callees(
    project: &mut NirPackage,
    candidates: &IndexMap<FuncId, Candidate>,
    touched: &mut IndexSet<usize>,
) {
    for (&key, cand) in candidates {
        let mut func = project.functions[key.index()].borrow_mut();
        Reshape::of(&mut project.reshapes, &func).reshape_return(ReturnShape::Scalarized);
        func.scalarized_from = Some(cand.variant_type);
        func.return_type = cand.layout.tuple_type;
        let span = func.span;
        let Some(mut body) = func.body.take() else {
            touched.insert(key.index());
            continue;
        };
        let root = body.root();
        let mut rw = ReturnRewrite {
            cand,
            span,
            type_table: &project.type_table.borrow(),
            locals: &mut func.locals,
            retyped: Vec::new(),
        };
        rw.returns(&mut body, NodeRef::Block(root));
        // A `let t = Ok(v); … return t` had its initializer rewritten in place,
        // so the binding now holds the tuple: its declared type has to follow,
        // or WIR declares the local by the variant it no longer carries.
        for local in rw.retyped {
            func.locals[local as usize].type_id = cand.layout.tuple_type;
            retype_let(&mut body, local, cand.layout.tuple_type);
        }
        func.body = Some(body);
        touched.insert(key.index());
    }
}

/// The callee rewrite of one candidate's returns.
struct ReturnRewrite<'a> {
    cand: &'a Candidate,
    span: Span,
    type_table: &'a TypeTable,
    /// Where a destructured stored leaf mints the local it reads once.
    locals: &'a mut Vec<NirLocal>,
    /// The `let`-bound temps a `return t` rewrote the initializer of.
    retyped: Vec<u32>,
}

impl ReturnRewrite<'_> {
    /// Rewrite every `Return` value leaf into the result tuple, retyping the
    /// merge points it passes through on the way.
    fn returns(&mut self, body: &mut Body, node: NodeRef) {
        if let NodeRef::Stmt(s) = node
            && let StmtKind::Return { value: Some(v) } = body.stmts[s].kind
            && let Some(new) = self.value(body, v)
        {
            body.stmts[s].kind = StmtKind::Return { value: Some(new) };
        }
        let mut kids = Vec::new();
        body.for_each_child(node, |c| kids.push(c));
        for c in kids {
            self.returns(body, c);
        }
    }

    /// Rewrites in place where the value is a skeleton node, and returns a
    /// replacement operand where it is not — a promoted payload-less case, which
    /// has no `ExprId` to overwrite.
    #[must_use]
    fn value(&mut self, body: &mut Body, op: Operand) -> Option<Operand> {
        let (cand, span) = (self.cand, self.span);
        let Some(expr) = op.as_expr() else {
            return promoted_case_tuple(body, op, cand, span);
        };
        if self.type_table.is_never(body.exprs[expr].type_id) {
            return None;
        }
        if let Some(b) = body.unbroken_block(expr) {
            retype_block(body, expr, cand.layout.tuple_type);
            self.block_tail(body, b);
            return None;
        }
        if is_stored_leaf(body, expr, cand) {
            destructure_stored(body, self.locals, expr, cand, span);
            return None;
        }
        match body.exprs[expr].kind.clone() {
            ExprKind::VariantConstruct { .. } => rewrite_construct(body, expr, cand, span),
            // A tail call to a co-candidate already returns this tuple.
            ExprKind::Call { .. } => {
                body.exprs[expr].type_id = cand.layout.tuple_type;
            }
            ExprKind::Local { index, .. } => {
                if let Some(init) = single_def_variant_construct(body, index, cand) {
                    rewrite_construct(body, init, cand, span);
                    body.exprs[expr].type_id = cand.layout.tuple_type;
                    self.retyped.push(index);
                }
            }
            ExprKind::If {
                then_branch,
                else_branch,
                ..
            } => {
                body.exprs[expr].type_id = cand.layout.tuple_type;
                self.block_tail(body, then_branch);
                if let Some(eb) = else_branch {
                    self.block_tail(body, eb);
                }
            }
            ExprKind::Match { arms, .. } => {
                body.exprs[expr].type_id = cand.layout.tuple_type;
                let replacements: Vec<(usize, Operand)> = arms
                    .iter()
                    .enumerate()
                    .filter_map(|(i, a)| self.value(body, a.body).map(|new| (i, new)))
                    .collect();
                if let ExprKind::Match { arms, .. } = &mut body.exprs[expr].kind {
                    for (i, new) in replacements {
                        arms[i].body = new;
                    }
                }
            }
            ExprKind::Switch { arms, default, .. } => {
                body.exprs[expr].type_id = cand.layout.tuple_type;
                for b in arms.into_iter().chain(std::iter::once(default)) {
                    self.block_tail(body, b);
                }
            }
            _ => {}
        }
        None
    }

    fn block_tail(&mut self, body: &mut Body, block: BlockId) {
        let Some(&last) = body.blocks[block].stmts.last() else {
            return;
        };
        if let StmtKind::Expr(e) = body.stmts[last].kind
            && let Some(new) = self.value(body, e)
        {
            body.stmts[last].kind = StmtKind::Expr(new);
        }
    }
}

/// Turn the stored variant `e` into `{ let v = e; match tag(v) { k => [k, …] } }`
/// in place: the inverse of [`rebuild_variant`].
fn destructure_stored(
    body: &mut Body,
    locals: &mut Vec<NirLocal>,
    stored: ExprId,
    cand: &Candidate,
    span: Span,
) {
    let layout = &cand.layout;
    let bound = Bound {
        prefix: "stored",
        local_type: cand.variant_type,
        block_type: layout.tuple_type,
        span,
    };
    bind_in_place(body, locals, stored, &bound, |body, local_index, name| {
        let read = |body: &mut Body| {
            Operand::Expr(body.exprs.push(ExprNode {
                kind: ExprKind::Local {
                    index: local_index,
                    name: name.to_owned(),
                },
                type_id: cand.variant_type,
                span,
            }))
        };
        let scrutinee = read(body);
        let tag = Operand::Expr(body.exprs.push(ExprNode {
            kind: ExprKind::VariantTag { expr: scrutinee },
            type_id: TypeTable::I32,
            span,
        }));
        case_match(
            body,
            tag,
            layout.case_names.len(),
            layout.tuple_type,
            span,
            |body, case_index| {
                let payload_type = layout.case_payloads[case_index as usize];
                let payload = layout.case_slots[case_index as usize].flat().map(|_| {
                    let expr = read(body);
                    Operand::Expr(body.exprs.push(ExprNode {
                        kind: ExprKind::VariantPayload {
                            expr,
                            case_index,
                            payload_type,
                        },
                        type_id: payload_type,
                        span,
                    }))
                });
                let tuple = build_result_tuple(body, cand, case_index, payload, span);
                Operand::Expr(body.exprs.push(ExprNode {
                    kind: tuple,
                    type_id: layout.tuple_type,
                    span,
                }))
            },
        )
    });
}

/// Turn the case construction `Ok(v)` into `[0, v, None]` in place.
fn rewrite_construct(body: &mut Body, construct: ExprId, cand: &Candidate, span: Span) {
    let ExprKind::VariantConstruct {
        case_index,
        payload,
        ..
    } = body.exprs[construct].kind.clone()
    else {
        unreachable!("not a case construction")
    };
    let tuple = build_result_tuple(body, cand, case_index, Some(payload), span);
    body.exprs[construct].kind = tuple;
    body.exprs[construct].type_id = cand.layout.tuple_type;
}

/// The tuple of the case a promoted payload-less case denotes, as a node of its
/// own: a value has no `ExprId` to overwrite. `None` where `op` is no case.
fn promoted_case_tuple(
    body: &mut Body,
    op: Operand,
    cand: &Candidate,
    span: Span,
) -> Option<Operand> {
    let case = promoted_case(body, op)?;
    let tuple = build_result_tuple(body, cand, case, None, span);
    Some(Operand::Expr(body.exprs.push(ExprNode {
        kind: tuple,
        type_id: cand.layout.tuple_type,
        span,
    })))
}

/// `[tag, slot_0, …]` for one case: the live payload in its slot, pads
/// elsewhere.
fn build_result_tuple(
    body: &mut Body,
    cand: &Candidate,
    case_index: u32,
    payload: Option<Operand>,
    span: Span,
) -> ExprKind {
    let layout = &cand.layout;
    let tag = constant(
        body,
        ValueKind::Int(u64::from(case_index), TypeTable::I32),
        TypeTable::I32,
    );
    let mut elements: Vec<Operand> = Vec::with_capacity(1 + layout.slot_types.len());
    elements.push(tag);

    let slot = layout
        .case_slots
        .get(case_index as usize)
        .copied()
        .and_then(CaseSlots::flat);
    for i in 0..layout.slot_types.len() {
        let live = slot.filter(|s| s.index == i).and_then(|s| {
            payload.map(|p| {
                if s.wrap_in_some {
                    wrap_in_some(body, p, layout.slot_types[i], &layout.option, span)
                } else {
                    p
                }
            })
        });
        elements.push(live.unwrap_or_else(|| pad_value(body, layout.slot_pads[i], &layout.option)));
    }
    ExprKind::TupleLiteral { elements }
}

/// `Some(v)` for a slot whose type is `Option<payload>`.
fn wrap_in_some(
    body: &mut Body,
    payload: Operand,
    slot_type: TypeId,
    option: &OptionCases,
    span: Span,
) -> Operand {
    Operand::Expr(body.exprs.push(ExprNode {
        kind: option.some_of(slot_type, payload),
        type_id: slot_type,
        span,
    }))
}

/// A constant operand carrying its use-site type. `ValuePool::intern` is
/// type-erased and records no type, which the WIR extractor requires; every
/// constant this pass mints therefore goes through `alloc_unshared`.
fn constant(body: &mut Body, kind: ValueKind, type_id: TypeId) -> Operand {
    Operand::Value(body.values.alloc_unshared(kind, type_id))
}

/// The zero a pass declaring a slot local initialises it with before it can
/// assign the real value at each producer. `None` where the type has no NIR
/// literal to stand in, or where the slot rule would wrap it rather than pad it.
/// Materialise it through the rewrite engine, never [`pad_value`], so the
/// engine's per-node bookkeeping grows with the arena.
pub(super) fn zero_pad(type_id: TypeId, type_table: &TypeTable) -> Option<Pad> {
    match slot_shape(type_id, type_table)? {
        SlotShape::Direct(pad) => Some(pad),
        SlotShape::Absent | SlotShape::Wrapped => None,
    }
}

/// The value that fills a slot the live case does not use. Never read — every
/// reader tests the tag first.
fn pad_value(body: &mut Body, pad: Pad, option: &OptionCases) -> Operand {
    let (kind, type_id) = pad.constant(option);
    constant(body, kind, type_id)
}

// -----------------------------------------------------------------------
// Phase 3b: call-site rewrite
// -----------------------------------------------------------------------

fn rewrite_call_sites(
    project: &NirPackage,
    candidates: &IndexMap<FuncId, Candidate>,
    exec: &Executor,
    touched: &mut IndexSet<usize>,
) {
    let type_table = project.type_table.borrow();
    let type_table: &TypeTable = &type_table;
    let functions = &project.functions;
    let rewritten = exec.indices_where(functions.len(), |i| {
        let mut func = functions[i].borrow_mut();
        // Every step below keys on a call to a candidate. Asked before the body
        // is taken, so a function it leaves alone is not written.
        if !func.calls_any(|id| candidates.contains_key(id)) {
            return false;
        }
        let mut body = func.body.take().expect("checked above");
        let span = func.span;
        let mut changed = retype_candidate_calls(&mut body, candidates);
        // Hoisting appends the tuple temps; it never renumbers an existing
        // local, so a `Rebind` taken here still describes every payload binding.
        let rebind = Rebind::new(&func, type_table);
        changed |= hoist_call_scrutinees(&mut body, &mut func, candidates, &rebind, span);
        let mut bound = bound_temps(&body, candidates, func.return_type);
        // Re-check every temp: a site inherited from an earlier round never
        // passed validation, so the aliasing refusal is repeated here rather
        // than left to it. An aliased temp is not a pure destructure target, and
        // retyping it would hand a tuple to a reference cell the rebox can no
        // longer repair. A temp that fails is dropped and reboxed instead.
        let layouts: IndexMap<u32, &Layout> = bound
            .iter()
            .map(|(&local, f)| (local, &candidates[f].layout))
            .collect();
        let unrewritable = unrewritable_temps(&body, &layouts, &rebind);
        bound.retain(|local, _| {
            !func.address_taken_locals.contains(local) && !unrewritable.contains(local)
        });
        if !bound.is_empty() {
            let tuple_types: IndexMap<u32, TypeId> = bound
                .iter()
                .map(|(&local, f)| (local, candidates[f].layout.tuple_type))
                .collect();
            for (&local, &tuple_type) in &tuple_types {
                if func.locals[local as usize].type_id != tuple_type {
                    func.locals[local as usize].type_id = tuple_type;
                    changed = true;
                }
            }
            changed |= retype_lets(&mut body, &tuple_types);
            let names: Vec<String> = func.locals.iter().map(|l| l.name.clone()).collect();
            let root = body.root();
            let bound: IndexMap<u32, Candidate> = bound
                .iter()
                .map(|(&l, f)| (l, candidates[f].clone()))
                .collect();
            let mut cx = SiteCx {
                bound: &bound,
                names: &names,
                rebind: &rebind,
                span,
            };
            changed |= rewrite_temp_uses(&mut body, NodeRef::Block(root), &mut cx);
        }
        func.body = Some(body);
        changed
    });
    touched.extend(rewritten);
}

// -----------------------------------------------------------------------
// Phase 4: variant locals
// -----------------------------------------------------------------------

/// A local gets the same tuple a return does: `let mut s: Option<i64> = None;
/// … s = Some(v); … match s { … }` holds `[tag, v]`, which `sroa` then splits
/// into scalars, so no write allocates. It qualifies when every write builds a
/// case and every read destructures, so nothing ever needs the variant whole.
fn scalarize_variant_locals(
    project: &NirPackage,
    dirty: &[FuncId],
    touched: &mut IndexSet<usize>,
    exec: &Executor,
) {
    // A layout may intern the types it splits into, so the table is filled in
    // the functions' order before they are rewritten on `exec`'s threads.
    let mut layouts: IndexMap<TypeId, Option<Candidate>> = IndexMap::default();
    for &fid in dirty {
        let func = project.functions[fid.index()].borrow();
        if func.body.is_none() {
            continue;
        }
        for local in splittable_locals(&func) {
            let ty = func.locals[local as usize].type_id;
            if !layouts.contains_key(&ty) {
                let cand = local_candidate(project, ty);
                layouts.insert(ty, cand);
            }
        }
    }
    let functions = &project.functions;
    let type_table = &*project.type_table.borrow();
    let layouts = &layouts;
    touched.extend(exec.filter_map(dirty, |&fid| {
        let mut func = functions[fid.index()].borrow_mut();
        let mut body = func.body.take()?;
        let rewrote = scalarize_locals_in(type_table, &mut func, &mut body, layouts);
        func.body = Some(body);
        rewrote.then_some(fid.index())
    }));
}

/// The locals of `func` that phase 4 may split: neither a parameter nor one
/// whose address is taken.
fn splittable_locals(func: &NirFunction) -> impl Iterator<Item = u32> + '_ {
    (0..u32::try_from(func.locals.len()).expect("too many locals")).filter(|local| {
        !func.address_taken_locals.contains(local)
            && !func.params.iter().any(|p| p.local_index == *local)
    })
}

/// Phase 4 over one function, whose body the caller holds. Returns whether it
/// rewrote anything.
fn scalarize_locals_in(
    type_table: &TypeTable,
    func: &mut NirFunction,
    body: &mut Body,
    layouts: &IndexMap<TypeId, Option<Candidate>>,
) -> bool {
    let mut candidates: IndexMap<u32, Candidate> = IndexMap::default();
    for local in splittable_locals(func) {
        if let Some(cand) = &layouts[&func.locals[local as usize].type_id] {
            candidates.insert(local, cand.clone());
        }
    }
    if candidates.is_empty() {
        return false;
    }
    // `sroa` splits only a local one `Let` binds; a tuple it leaves whole
    // allocates at every write, `null` included.
    let rebound = arena_query::rebound_locals(body);
    candidates.retain(|local, _| !rebound.contains(local));
    let rebind = Rebind::new(func, type_table);
    retain_rewritable_locals(body, &mut candidates, &rebind);
    if candidates.is_empty() {
        return false;
    }
    let span = func.span;
    for &local in candidates.keys() {
        compiler_trace!(
            "sroa_variant_return",
            "scalarizing local {} in {}",
            func.locals[local as usize].name,
            func.name
        );
    }
    rewrite_variant_local_defs(body, &candidates, span);
    let tuple_types: IndexMap<u32, TypeId> = candidates
        .iter()
        .map(|(&l, c)| (l, c.layout.tuple_type))
        .collect();
    for (&local, &tuple_type) in &tuple_types {
        func.locals[local as usize].type_id = tuple_type;
    }
    retype_lets(body, &tuple_types);
    let names: Vec<String> = func.locals.iter().map(|l| l.name.clone()).collect();
    let mut cx = SiteCx {
        bound: &candidates,
        names: &names,
        rebind: &rebind,
        span,
    };
    let root = body.root();
    rewrite_temp_uses(body, NodeRef::Block(root), &mut cx);
    true
}

/// The candidate a local of `variant_type` would be.
fn local_candidate(project: &NirPackage, variant_type: TypeId) -> Option<Candidate> {
    let layout = compute_layout(project, variant_type)?;
    // A slot that would qualify in turn is a variant local again once `sroa`
    // splits the tuple, often of this very type (`Option<Option<i32>>`), so
    // taking it never terminates.
    if layout
        .slot_types
        .iter()
        .any(|&slot| compute_layout(project, slot).is_some())
    {
        return None;
    }
    Some(Candidate {
        layout,
        variant_type,
    })
}

/// Keep the candidates every write of which builds a case and every read of
/// which destructures one level deep, so nothing needs the variant whole.
fn retain_rewritable_locals(
    body: &Body,
    candidates: &mut IndexMap<u32, Candidate>,
    rebind: &Rebind,
) {
    let mut refused: IndexSet<u32> = IndexSet::default();
    let mut defined: IndexSet<u32> = IndexSet::default();
    let mut sanctioned: IndexSet<ExprId> = IndexSet::default();
    let mut reads: Vec<(u32, ExprId)> = Vec::new();
    // A promoted read is an operand the rewrite has no node to rebuild.
    let mut promoted: IndexSet<u32> = IndexSet::default();
    let of = |op: Operand| temp_local(body, op, candidates);
    body.for_each_reachable_node(|node| {
        body.for_each_operand(node, |op| {
            if let Some(v) = op.as_value() {
                body.values.collect_opaque_locals(v, &mut promoted);
            }
        });
        match node {
            NodeRef::Stmt(s) => {
                if let StmtKind::Let {
                    local_index, value, ..
                } = &body.stmts[s].kind
                    && candidates.contains_key(local_index)
                {
                    defined.insert(*local_index);
                    if !value.is_some_and(|v| body.built_case(v).is_some()) {
                        refused.insert(*local_index);
                    }
                }
            }
            NodeRef::Pat(p) => {
                if let PatKind::Binding { local_index, .. } = body.pats[p].kind
                    && candidates.contains_key(&local_index)
                {
                    refused.insert(local_index);
                }
            }
            NodeRef::Expr(e) => match &body.exprs[e].kind {
                ExprKind::Local { index, .. } if candidates.contains_key(index) => {
                    reads.push((*index, e));
                }
                ExprKind::Assign { target, value } => {
                    if let Some(local) = of(Operand::Expr(*target)) {
                        sanctioned.insert(*target);
                        if body.built_case(*value).is_none() {
                            refused.insert(local);
                        }
                    }
                }
                ExprKind::VariantTag { expr } | ExprKind::VariantTest { expr, .. } => {
                    if of(*expr).is_some() {
                        sanctioned.extend(expr.as_expr());
                    }
                }
                ExprKind::VariantPayload { expr, .. } => {
                    if of(*expr).is_some() {
                        sanctioned.extend(expr.as_expr());
                    }
                }
                // The rewritten match reads the payload slot again at each guard
                // and arm body, which only a guard writing the local tells apart
                // from the one read the scrutinee was.
                ExprKind::Match { expr, arms } => {
                    if let Some(local) = of(*expr) {
                        sanctioned.extend(expr.as_expr());
                        let guard_writes =
                            arms.iter().filter_map(|a| a.guard?.as_expr()).any(|g| {
                                body.find_in_nodes_under(NodeRef::Expr(g), |n| {
                                    (arena_query::local_written_by(body, n) == Some(local))
                                        .then_some(())
                                })
                                .is_some()
                            });
                        if guard_writes
                            || !arms_are_one_level(body, arms, rebind, &candidates[&local].layout)
                        {
                            refused.insert(local);
                        }
                    }
                }
                _ => {}
            },
            NodeRef::Block(_) => {}
        }
    });
    refused.extend(promoted);
    refused.extend(
        reads
            .into_iter()
            .filter(|(_, e)| !sanctioned.contains(e))
            .map(|(local, _)| local),
    );
    candidates.retain(|local, _| defined.contains(local) && !refused.contains(local));
}

/// Turn every write to a candidate into the case's tuple.
fn rewrite_variant_local_defs(body: &mut Body, candidates: &IndexMap<u32, Candidate>, span: Span) {
    let mut lets: Vec<(StmtId, u32)> = Vec::new();
    let mut assigns: Vec<(ExprId, u32)> = Vec::new();
    body.for_each_reachable_node(|node| match node {
        NodeRef::Stmt(s) => {
            if let StmtKind::Let { local_index, .. } = body.stmts[s].kind
                && candidates.contains_key(&local_index)
            {
                lets.push((s, local_index));
            }
        }
        NodeRef::Expr(e) => {
            if let ExprKind::Assign { target, .. } = body.exprs[e].kind
                && let Some(local) = temp_local(body, Operand::Expr(target), candidates)
            {
                assigns.push((e, local));
            }
        }
        _ => {}
    });
    for (s, local) in lets {
        let StmtKind::Let {
            value: Some(value), ..
        } = body.stmts[s].kind
        else {
            unreachable!("a candidate's every `let` builds a case")
        };
        let tuple = case_tuple(body, value, &candidates[&local], span);
        if let StmtKind::Let { value, .. } = &mut body.stmts[s].kind {
            *value = Some(tuple);
        }
    }
    for (e, local) in assigns {
        let ExprKind::Assign { value, .. } = body.exprs[e].kind else {
            unreachable!()
        };
        let tuple = case_tuple(body, value, &candidates[&local], span);
        if let ExprKind::Assign { value, .. } = &mut body.exprs[e].kind {
            *value = tuple;
        }
    }
}

/// The tuple a value [`builds_case`] accepted stands for.
fn case_tuple(body: &mut Body, value: Operand, cand: &Candidate, span: Span) -> Operand {
    match value.as_expr() {
        Some(construct) => {
            rewrite_construct(body, construct, cand, span);
            value
        }
        None => promoted_case_tuple(body, value, cand, span).expect("validated as a case"),
    }
}

/// Retype every reachable call to a rewritten callee: the node's own `type_id` is
/// what downstream passes and `wir_build` read, and a variant left there makes a
/// tuple-returning call claim to produce a boxed one. Reports `changed` only when
/// a type moved on a node that runs.
fn retype_candidate_calls(body: &mut Body, candidates: &IndexMap<FuncId, Candidate>) -> bool {
    // Read before writing: a mutable borrow counts as an edit, and this runs
    // over every caller of a scalarized callee each round.
    let retypes: Vec<(ExprId, TypeId)> = reachable_exprs(body)
        .into_iter()
        .filter_map(|e| {
            let node = &body.exprs[e];
            let ExprKind::Call { func_id, .. } = &node.kind else {
                return None;
            };
            let tuple_type = candidates.get(func_id)?.layout.tuple_type;
            (node.type_id != tuple_type).then_some((e, tuple_type))
        })
        .collect();
    for &(e, tuple_type) in &retypes {
        body.exprs[e].type_id = tuple_type;
    }
    !retypes.is_empty()
}

/// Retype the binding statement and every read of the bound temp. The local's
/// own entry is retyped by the caller; a `Let` and each `Local` node carry
/// their own copy.
fn retype_let(body: &mut Body, local: u32, tuple_type: TypeId) -> bool {
    retype_lets(body, &IndexMap::from_iter([(local, tuple_type)]))
}

/// [`retype_let`] for several locals in one sweep.
fn retype_lets(body: &mut Body, tuple_types: &IndexMap<u32, TypeId>) -> bool {
    // Read before writing, as `retype_candidate_calls` does.
    let lets: Vec<(StmtId, TypeId)> = body
        .stmts
        .iter()
        .filter_map(|(s, stmt)| {
            let StmtKind::Let {
                local_index,
                type_id,
                ..
            } = &stmt.kind
            else {
                return None;
            };
            let tuple_type = *tuple_types.get(local_index)?;
            (*type_id != tuple_type).then_some((s, tuple_type))
        })
        .collect();
    let reads: Vec<(ExprId, TypeId)> = body
        .exprs
        .iter()
        .filter_map(|(e, node)| {
            let ExprKind::Local { index, .. } = &node.kind else {
                return None;
            };
            let tuple_type = *tuple_types.get(index)?;
            (node.type_id != tuple_type).then_some((e, tuple_type))
        })
        .collect();
    for &(s, tuple_type) in &lets {
        let StmtKind::Let { type_id, .. } = &mut body.stmts[s].kind else {
            unreachable!("collected as a `Let`");
        };
        *type_id = tuple_type;
    }
    for &(e, tuple_type) in &reads {
        body.exprs[e].type_id = tuple_type;
    }
    let retyped: Vec<(u32, TypeId)> = tuple_types.iter().map(|(&l, &t)| (l, t)).collect();
    body.retype_locals(&retyped);
    !lets.is_empty() || !reads.is_empty()
}

/// Read-only context for the call-site rewrite over one body.
struct SiteCx<'a> {
    /// Each tuple-bound local, with the candidate whose layout it holds.
    bound: &'a IndexMap<u32, Candidate>,
    /// Local names, so a rebuilt `Local` node keeps the binding's own name.
    names: &'a [String],
    /// How each payload binding is re-minted — directly or boxed.
    rebind: &'a Rebind<'a>,
    span: Span,
}

impl SiteCx<'_> {
    fn variant_of(&self, local: u32) -> TypeId {
        self.bound[&local].variant_type
    }

    fn layout_of(&self, local: u32) -> &Layout {
        &self.bound[&local].layout
    }
}

/// `match f(x) { … }` has no binding for the tuple to land in, so give it one:
/// `{ let $vr = f(x); match $vr { … } }`. Every call site is then the single
/// `let`-bound shape the rest of the rewrite handles.
fn hoist_call_scrutinees(
    body: &mut Body,
    func: &mut NirFunction,
    candidates: &IndexMap<FuncId, Candidate>,
    rebind: &Rebind,
    span: Span,
) -> bool {
    let mut targets: Vec<ExprId> = Vec::new();
    collect_call_scrutinees(
        body,
        NodeRef::Block(body.root()),
        candidates,
        rebind,
        &mut targets,
    );
    if targets.is_empty() {
        return false;
    }
    for match_expr in targets {
        let ExprKind::Match { expr: scrut, arms } = body.exprs[match_expr].kind.clone() else {
            panic!("variant-return SROA: hoist target is not a `Match`");
        };
        let call = scrut
            .as_expr()
            .expect("variant-return SROA: hoist target has a promoted scrutinee");
        let callee = call_callee(body, scrut).expect("collected with a candidate callee");
        // At the variant, as any `let` the rewrite takes is: `bound_temps`
        // leaves one bound at the tuple alone.
        let variant_type = candidates[&callee].variant_type;

        let local_index = NirLocal::push_minted(&mut func.locals, "vr", variant_type, false);
        let name = func.locals[local_index as usize].name.clone();

        // The `Match` moves into a fresh node so the original id can host the
        // wrapping `Block`, keeping every parent operand valid. The call node
        // is reused as the `let` initializer.
        let match_type = body.exprs[match_expr].type_id;
        let temp_read = body.exprs.push(ExprNode {
            kind: ExprKind::Local {
                index: local_index,
                name: name.clone(),
            },
            type_id: variant_type,
            span,
        });
        let inner = body.exprs.push(ExprNode {
            kind: ExprKind::Match {
                expr: Operand::Expr(temp_read),
                arms,
            },
            type_id: match_type,
            span,
        });
        let let_stmt = body.stmts.push(StmtNode {
            kind: StmtKind::Let {
                name,
                local_index,
                is_mut: false,
                type_id: variant_type,
                value: Some(Operand::Expr(call)),
                // A call result is fresh; nothing aliases it.
                skip_value_copy: true,
            },
            span,
        });
        let tail = body.stmts.push(StmtNode {
            kind: StmtKind::Expr(Operand::Expr(inner)),
            span,
        });
        let block = body.blocks.push(BlockNode {
            stmts: vec![let_stmt, tail],
            span,
        });
        body.exprs[match_expr].kind = ExprKind::plain_block(block, match_type, "scrutinee");
    }
    true
}

fn collect_call_scrutinees(
    body: &Body,
    node: NodeRef,
    candidates: &IndexMap<FuncId, Candidate>,
    rebind: &Rebind,
    out: &mut Vec<ExprId>,
) {
    // The arms have to be rewritable before a binding is minted for them: a
    // hoist the use-rewrite then declines would leave a tuple-typed temp under
    // variant patterns. Declining here leaves the site to `rebox_stragglers`.
    if let NodeRef::Expr(e) = node
        && let ExprKind::Match { expr: scrut, arms } = &body.exprs[e].kind
        && let Some(cand) = call_callee(body, *scrut).and_then(|f| candidates.get(&f))
        && arms_are_one_level(body, arms, rebind, &cand.layout)
    {
        out.push(e);
    }
    body.for_each_child(node, |c| {
        collect_call_scrutinees(body, c, candidates, rebind, out);
    });
}

/// Rewrite every destructuring read of a tuple-bound temp.
fn rewrite_temp_uses(body: &mut Body, node: NodeRef, cx: &mut SiteCx) -> bool {
    let mut changed = false;
    if let NodeRef::Expr(e) = node {
        match body.exprs[e].kind.clone() {
            ExprKind::VariantTag { expr } => {
                if let Some(local) = temp_local(body, expr, cx.bound) {
                    let tuple_type = cx.layout_of(local).tuple_type;
                    let kind = tag_read(body, local, tuple_type, cx);
                    body.exprs[e].kind = kind;
                    body.exprs[e].type_id = TypeTable::I32;
                    return true;
                }
            }
            ExprKind::VariantTest {
                expr, case_index, ..
            } => {
                if let Some(local) = temp_local(body, expr, cx.bound) {
                    let tuple_type = cx.layout_of(local).tuple_type;
                    let kind = tag_read(body, local, tuple_type, cx);
                    let tag = body.exprs.push(ExprNode {
                        kind,
                        type_id: TypeTable::I32,
                        span: cx.span,
                    });
                    let k = constant(
                        body,
                        ValueKind::Int(u64::from(case_index), TypeTable::I32),
                        TypeTable::I32,
                    );
                    body.exprs[e].kind = ExprKind::Binary {
                        left: Operand::Expr(tag),
                        op: NirBinaryOp::Eq,
                        right: k,
                    };
                    body.exprs[e].type_id = TypeTable::BOOL;
                    return true;
                }
            }
            ExprKind::VariantPayload {
                expr, case_index, ..
            } => {
                if let Some(local) = temp_local(body, expr, cx.bound) {
                    let layout = cx.layout_of(local).clone();
                    let read = slot_read(body, local, &layout, case_index, cx);
                    body.exprs[e].kind = body.exprs[read].kind.clone();
                    body.exprs[e].type_id = body.exprs[read].type_id;
                    return true;
                }
            }
            ExprKind::Match { expr: scrut, arms } => {
                if let Some(local) = temp_local(body, scrut, cx.bound) {
                    let layout = cx.layout_of(local).clone();
                    rewrite_match_on_temp(body, e, local, &layout, arms, cx);
                    changed = true;
                }
            }
            // A variant local's write: the value is already the tuple, and the
            // target is the tuple local rather than a read wanting the variant.
            ExprKind::Assign { target, value }
                if temp_local(body, Operand::Expr(target), cx.bound).is_some() =>
            {
                return value
                    .as_expr()
                    .is_some_and(|v| rewrite_temp_uses(body, NodeRef::Expr(v), cx));
            }
            // The destructure itself: leaving it alone keeps a rebuild from
            // nesting under the field reads it planted, which it cannot tell apart.
            ExprKind::FieldAccess { expr, .. } if temp_local(body, expr, cx.bound).is_some() => {
                return false;
            }
            // A read of the temp wants the variant whole; the tuple holds it.
            ExprKind::Local { index, .. } if cx.bound.contains_key(&index) => {
                let layout = cx.layout_of(index).clone();
                let variant_type = cx.variant_of(index);
                let name = cx.names[index as usize].clone();
                let rebuilt = rebuild_variant(body, index, &name, variant_type, &layout, cx.span);
                body.exprs[e].kind = body.exprs[rebuilt].kind.clone();
                body.exprs[e].type_id = variant_type;
                return true;
            }
            _ => {}
        }
    }
    let mut kids = Vec::new();
    body.for_each_child(node, |c| kids.push(c));
    for c in kids {
        changed |= rewrite_temp_uses(body, c, cx);
    }
    changed
}

/// The temps of `layouts` some mention of which the rewrite cannot lower. It
/// lowers a destructure and a bare read, which it rebuilds the variant for,
/// but a `Match` arm deeper than one level has no tag form, and leaves the
/// site to the rebox. One walk answers for every temp.
fn unrewritable_temps(
    body: &Body,
    layouts: &IndexMap<u32, &Layout>,
    rebind: &Rebind,
) -> IndexSet<u32> {
    let mut refused = IndexSet::default();
    let mut binding: Vec<u32> = Vec::new();
    refuse_temp_uses(
        body,
        NodeRef::Block(body.root()),
        layouts,
        rebind,
        &mut binding,
        &mut refused,
    );
    refused
}

/// Refuses each temp a `Match` under `node` cannot be lowered for. `binding`
/// holds the temps whose own initializer `node` is in, which is the call and
/// not a use.
fn refuse_temp_uses(
    body: &Body,
    node: NodeRef,
    layouts: &IndexMap<u32, &Layout>,
    rebind: &Rebind,
    binding: &mut Vec<u32>,
    refused: &mut IndexSet<u32>,
) {
    if let NodeRef::Stmt(s) = node
        && let StmtKind::Let {
            local_index, value, ..
        } = &body.stmts[s].kind
        && layouts.contains_key(local_index)
        && let Some(e) = value.and_then(Operand::as_expr)
        && matches!(&body.exprs[e].kind, ExprKind::Call { .. })
    {
        binding.push(*local_index);
        body.for_each_child(node, |c| {
            refuse_temp_uses(body, c, layouts, rebind, binding, refused);
        });
        binding.pop();
        return;
    }
    if let NodeRef::Expr(e) = node
        && let ExprKind::Match { expr: scrut, arms } = &body.exprs[e].kind
        && let Some(local) = temp_local(body, *scrut, layouts)
        && !binding.contains(&local)
        && !arms_are_one_level(body, arms, rebind, layouts[&local])
    {
        refused.insert(local);
    }
    body.for_each_child(node, |c| {
        refuse_temp_uses(body, c, layouts, rebind, binding, refused);
    });
}

fn temp_local<V>(body: &Body, op: Operand, bound: &IndexMap<u32, V>) -> Option<u32> {
    let e = op.as_expr()?;
    let ExprKind::Local { index, .. } = &body.exprs[e].kind else {
        return None;
    };
    bound.contains_key(index).then_some(*index)
}

fn local_read(body: &mut Body, local: u32, type_id: TypeId, cx: &SiteCx) -> ExprId {
    body.exprs.push(ExprNode {
        kind: ExprKind::Local {
            index: local,
            name: cx.names[local as usize].clone(),
        },
        type_id,
        span: cx.span,
    })
}

/// `t.0` — the tag.
fn tag_read(body: &mut Body, local: u32, tuple_type: TypeId, cx: &SiteCx) -> ExprKind {
    let recv = local_read(body, local, tuple_type, cx);
    ExprKind::FieldAccess {
        expr: Operand::Expr(recv),
        field_index: 0,
        field_name: "0".to_string(),
    }
}

/// `t.k`, unwrapped through `Some` when the slot is an `Option` wrapper, or
/// `{ () }` for a unit case, which has no slot.
fn slot_read(body: &mut Body, local: u32, layout: &Layout, case_index: u32, cx: &SiteCx) -> ExprId {
    let Some(slot) = layout.case_slots[case_index as usize].flat() else {
        return unit_block(body, cx.span);
    };
    let slot_type = layout.slot_types[slot.index];
    let field = slot.index + 1;
    let recv = local_read(body, local, layout.tuple_type, cx);
    let read = body.exprs.push(ExprNode {
        kind: ExprKind::FieldAccess {
            expr: Operand::Expr(recv),
            field_index: u32::try_from(field).expect("slot index overflow"),
            field_name: field.to_string(),
        },
        type_id: slot_type,
        span: cx.span,
    });
    if !slot.wrap_in_some {
        return read;
    }
    let payload_type = layout.case_payloads[case_index as usize];
    body.exprs.push(ExprNode {
        kind: layout
            .option
            .some_payload(Operand::Expr(read), payload_type),
        type_id: payload_type,
        span: cx.span,
    })
}

/// `{ () }`: the unit constant as an expression, for a node that must stay one.
fn unit_block(body: &mut Body, span: Span) -> ExprId {
    let unit = constant(body, ValueKind::Unit, TypeTable::UNIT);
    let stmt = body.stmts.push(StmtNode {
        kind: StmtKind::Expr(unit),
        span,
    });
    let block = body.blocks.push(BlockNode {
        stmts: vec![stmt],
        span,
    });
    body.exprs.push(ExprNode {
        kind: ExprKind::plain_block(block, TypeTable::UNIT, "unit_payload"),
        type_id: TypeTable::UNIT,
        span,
    })
}

/// `match t { Ok(v) => A, … }` ⇒ `match t.0 { 0 => { let v = t.1; A }, … }`.
/// The scrutinee becomes a dense integer, so `match_to_switch` lowers it to a
/// `br_table` afterwards.
fn rewrite_match_on_temp(
    body: &mut Body,
    match_expr: ExprId,
    local: u32,
    layout: &Layout,
    arms: Vec<ArmData>,
    cx: &SiteCx,
) {
    let mut new_arms: Vec<ArmData> = Vec::with_capacity(arms.len());
    for arm in arms {
        let (case_index, binding) = match body.pats[arm.pattern].kind.clone() {
            PatKind::Wildcard => {
                new_arms.push(arm);
                continue;
            }
            PatKind::Variant {
                case_index,
                bindings,
                ..
            } => {
                let binding = bindings.first().and_then(|&b| match &body.pats[b].kind {
                    PatKind::Binding { local_index, .. } => Some(*local_index),
                    _ => None,
                });
                (case_index, binding)
            }
            // Validation admits only a wildcard or a one-level variant pattern;
            // anything else here means the scrutinee was retyped to a tuple
            // under a pattern that still expects the variant.
            other => panic!("variant-return SROA: unvalidated arm pattern {other:?}"),
        };

        let span = body.pats[arm.pattern].span;
        let pattern = body.pats.push(PatNode {
            kind: PatKind::Literal(NirLiteralPattern::I128(i128::from(case_index))),
            span,
        });
        let (guard, arm_body) = match binding {
            None => (arm.guard, arm.body),
            Some(binding) => {
                // The binding is re-read in the guard as well as the body: a
                // guard runs before the body and may name it. Both reads are
                // pure field access, and the value graph hash-conses them.
                let guard = arm
                    .guard
                    .map(|g| bind_payload_before(body, local, layout, case_index, binding, g, cx));
                let arm_body =
                    bind_payload_before(body, local, layout, case_index, binding, arm.body, cx);
                (guard, arm_body)
            }
        };
        new_arms.push(ArmData {
            pattern,
            guard,
            body: arm_body,
            span: arm.span,
        });
    }

    let kind = tag_read(body, local, layout.tuple_type, cx);
    let tag = body.exprs.push(ExprNode {
        kind,
        type_id: TypeTable::I32,
        span: cx.span,
    });
    body.exprs[match_expr].kind = ExprKind::Match {
        expr: Operand::Expr(tag),
        arms: new_arms,
    };
}

/// `{ let v = t.k; <value> }` — the arm's payload binding, restored ahead of
/// whatever reads it.
fn bind_payload_before(
    body: &mut Body,
    local: u32,
    layout: &Layout,
    case_index: u32,
    binding_local: u32,
    value: Operand,
    cx: &SiteCx,
) -> Operand {
    let read = slot_read(body, local, layout, case_index, cx);
    let payload_type = layout.payload_read_type(case_index);
    let (init, init_type) = match cx
        .rebind
        .rebound(binding_local, payload_type)
        .expect("variant-return SROA: arm_is_one_level accepted an unbindable local")
    {
        Rebound::Direct { let_type } => (Operand::Expr(read), let_type),
        Rebound::Celled { cell } => (
            Operand::Expr(body.exprs.push(ExprNode {
                kind: ExprKind::StructLiteral {
                    struct_type: cell,
                    struct_name: name::CELL_STRUCT.to_string(),
                    fields: vec![ArenaStructField {
                        name: name::CELL_FIELD.to_string(),
                        value: Operand::Expr(read),
                        field_index: 0,
                    }],
                },
                type_id: cell,
                span: cx.span,
            })),
            cell,
        ),
    };
    let let_stmt = body.stmts.push(StmtNode {
        kind: StmtKind::Let {
            name: cx.names[binding_local as usize].clone(),
            local_index: binding_local,
            is_mut: false,
            type_id: init_type,
            value: Some(init),
            // The payload already went through whatever value copy `lower`
            // decided when it was a variant payload; this read introduces none.
            skip_value_copy: true,
        },
        span: cx.span,
    });
    let value_type = body.operand_type(value);
    let tail = body.stmts.push(StmtNode {
        kind: StmtKind::Expr(value),
        span: cx.span,
    });
    let block = body.blocks.push(BlockNode {
        stmts: vec![let_stmt, tail],
        span: cx.span,
    });
    Operand::Expr(body.exprs.push(ExprNode {
        kind: ExprKind::plain_block(block, value_type, "payload"),
        type_id: value_type,
        span: cx.span,
    }))
}
