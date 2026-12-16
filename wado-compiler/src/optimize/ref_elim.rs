//! Reference elimination: drop the `let self = &arr` bindings inlining leaves
//! behind, folding each `self.repr` back to `arr.repr`, field-access chains
//! included, each `*self` back to `arr`, and a `self` handed whole to a call
//! back to `&arr`.
//! `build_ref_elim` classifies every use in one pristine-body analysis; the
//! referent is then stored unresolved and resolved during the transform, so a
//! transitive `let r2 = &r1.field` survives `r1`'s removal.

use std::cell::RefCell;

use crate::hashmap::{IndexMap, IndexSet};
use crate::nir::NirUnaryOp;
use crate::nir_arena::{BlockId, Body, ExprId, ExprKind, NodeRef, Operand, StmtId, StmtKind};
use crate::nir_engine::{Engine, Rule};
use crate::tir::TypeId;
use crate::token::Span;
use crate::type_table::TypeTable;

use super::arena_query::{Place, is_place_prefix, place_path};
use crate::optimize::arena_query::is_pure_expr;
use crate::optimize::heap_effect::{LazyHeapFrame, field_path};

/// Per-binding analysis state, keyed by the ref local index.
struct RefInfo {
    /// The *unresolved* source expression `E` from `let r = &E` (or the
    /// inherited referent of a transitive `let r = s` shadow). Resolved
    /// lazily during the transform.
    referent_e: ExprId,
    /// True until a use other than a field access, a call argument where
    /// `passes_whole`, or a `*r` where `derefs_to_place`, is found.
    eliminable: bool,
    /// A `let r = s` shadow inheriting `s`'s referent. Its capture point is `s`'s
    /// binding, not its own, so the positional capture guard falls back to a
    /// whole-body check for it (the safe superset).
    inherited: bool,
    /// The borrow `r` was bound with, which a whole use of `r` takes again.
    borrow: NirUnaryOp,
    /// Whether a whole use of `r` as a call argument folds to `&E`: `E` is a
    /// local, not a cell, so borrowing it again yields the same handle at no
    /// cost. Over a field, each fold would load the field again where `r`
    /// held it in a local.
    passes_whole: bool,
    /// Whether `*r` folds to `E`: `E` is a place, not a cell. Over an inline
    /// aggregate, each fold would build the aggregate again.
    derefs_to_place: bool,
}

/// Reference elimination as a rule on the unified post-inline peephole session
/// (combine migration; formerly the standalone `nir/ref_elim` pass). Both maps
/// are built once per function from the pristine post-inline body (`build_ref_elim`)
/// — the two sub-analyses target disjoint binding shapes (`&pure-read-referent`
/// vs `&literal`), so a single pristine snapshot of each matches the old
/// sequential pass. The transforms (drop the binding `Let`, substitute each
/// `r.field` with the resolved referent, bind each `*r` literal by value) run
/// through the engine edit API so the worklist re-examines the result.
pub(super) struct RefElimRule {
    /// `let r = &E` bindings (see [`RefInfo::eliminable`]).
    refs: IndexMap<u32, RefInfo>,
    /// `let r = &literal` bindings read only as `*r`; value is the source
    /// literal expression.
    deref_sources: IndexMap<u32, ExprId>,
    /// The local each `deref_sources` entry binds its literal to by value,
    /// minted by whichever of its `let` and its `*r` the engine reaches first.
    deref_values: RefCell<IndexMap<u32, u32>>,
}

/// Build a [`RefElimRule`] for one function from its pristine body.
pub(super) fn build_ref_elim(
    body: &Body,
    heap: LazyHeapFrame,
    type_table: &TypeTable,
) -> RefElimRule {
    let rebound = find_rebound_locals(body);
    let mut refs: IndexMap<u32, RefInfo> = IndexMap::default();
    let ctx = Analysis {
        body,
        rebound: &rebound,
        type_table,
    };
    ctx.analyze_block(body.root(), &mut refs);

    // Capture-at-binding: a `let r = &<place>` reference captures the object the
    // place denotes at binding time; folding `r.field` back into a re-read of
    // `<place>` is unsound only if that place's handle is *replaced* while the
    // capture is live — in the interval `(binding, last_use]`. A replacement
    // before the binding predates the capture (`b.xs = …; let r = &b.xs`) and one
    // after the last use can't reach it, so both fold soundly; only a replacement
    // between does not. An inherited shadow (`let r = s`) captures at `s`'s
    // binding, not its own, so it falls back to a whole-body check.
    let facts = collect_capture_facts(body, &refs);
    let replaced_elsewhere: IndexSet<u32> = refs
        .iter()
        .filter(|(local, info)| {
            info.eliminable && replaced_through_heap(body, &heap, **local, info, &refs, &facts)
        })
        .map(|(&local, _)| local)
        .collect();
    for (&local, info) in &mut refs {
        let Some(referent) = place_path(body, info.referent_e) else {
            continue;
        };
        let replaced = facts.replacements.iter().any(|r| {
            replaces_capture(r, &referent)
                && (info.inherited || invalidates_capture(r, local, &facts))
        });
        if replaced || replaced_elsewhere.contains(&local) {
            info.eliminable = false;
        }
    }

    let mut deref: IndexMap<u32, DerefOnlyRef> = IndexMap::default();
    deref_collect_block(body, body.root(), &rebound, &mut deref);
    let deref_sources = deref
        .into_iter()
        .filter(|(_, info)| info.eliminable)
        .map(|(idx, info)| (idx, info.source_e))
        .collect();

    RefElimRule {
        refs,
        deref_sources,
        deref_values: RefCell::default(),
    }
}

impl RefElimRule {
    /// The local `let r = &literal` binds its literal to by value. The literal
    /// stays where it stands, since moving it to the `*r` would read its
    /// operands after whatever writes them in between.
    fn deref_value(&self, engine: &mut Engine, r: u32) -> u32 {
        *self.deref_values.borrow_mut().entry(r).or_insert_with(|| {
            let source_type = engine.body.exprs[self.deref_sources[&r]].type_id;
            engine.alloc_minted_local("deref_value", source_type, false)
        })
    }
}

impl Rule for RefElimRule {
    fn apply_block(&self, engine: &mut Engine, block: BlockId) -> bool {
        let stmts = engine.body.blocks[block].stmts.clone();
        let mut changed = false;
        let mut kept: Vec<StmtId> = Vec::with_capacity(stmts.len());
        for s in stmts {
            let StmtKind::Let { local_index, .. } = engine.body.stmts[s].kind else {
                kept.push(s);
                continue;
            };
            if self.refs.get(&local_index).is_some_and(|i| i.eliminable) {
                changed = true;
                continue;
            }
            let Some(&source_e) = self.deref_sources.get(&local_index) else {
                kept.push(s);
                continue;
            };
            let value = self.deref_value(engine, local_index);
            let binding = StmtKind::Let {
                name: engine.local_name(value),
                local_index: value,
                is_mut: false,
                type_id: engine.body.exprs[source_e].type_id,
                value: Some(Operand::Expr(source_e)),
                skip_value_copy: true,
            };
            let span = engine.body.stmts[s].span;
            kept.push(engine.alloc_stmt(binding, span));
            changed = true;
        }
        if changed {
            engine.set_block_stmts(block, kept);
        }
        changed
    }

    fn apply_expr(&self, engine: &mut Engine, id: ExprId) -> bool {
        match &engine.body.exprs[id].kind {
            // `r.field` for an eliminable ref `r` → resolved referent.
            ExprKind::FieldAccess { expr: inner, .. } => {
                // A promoted `Operand::Value` receiver is no eliminable ref local.
                let Some(inner_e) = inner.as_expr() else {
                    return false;
                };
                let ExprKind::Local { index, .. } = &engine.body.exprs[inner_e].kind else {
                    return false;
                };
                let index = *index;
                if !self.refs.get(&index).is_some_and(|i| i.eliminable) {
                    return false;
                }
                let referent_e = self.refs[&index].referent_e;
                let resolved = resolve_via_engine(engine, referent_e, &self.refs);
                // Replace `r` (the inner Local) with the resolved referent, typed
                // as the referent is: a field reads through a reference as it
                // reads the value, and a pass that matches the receiver's type
                // to its constant must see the place's own. `resolved` is a
                // fresh subtree; *move* its kind out (leaving `Dead`) rather
                // than cloning it, so its child exprs are not shared between the
                // orphaned `resolved` node and `inner_e`. A shared child would let
                // a later single-parent rewrite (SROA scalarization, copy-prop
                // redirect) corrupt one parent while leaving the other dangling.
                let referent =
                    std::mem::replace(&mut engine.body.exprs[resolved].kind, ExprKind::Dead);
                engine.body.exprs[inner_e].type_id = engine.body.exprs[resolved].type_id;
                engine.replace_expr_kind(inner_e, referent);
                true
            }
            // `r` handed whole to a call → `&E` taken again.
            ExprKind::Local { index, .. } => {
                let index = *index;
                let Some(info) = self.refs.get(&index).filter(|i| i.eliminable) else {
                    return false;
                };
                let Some(NodeRef::Expr(parent)) = engine.parent_of(NodeRef::Expr(id)) else {
                    return false;
                };
                if !matches!(engine.body.exprs[parent].kind, ExprKind::Call { .. }) {
                    return false;
                }
                assert!(
                    info.passes_whole,
                    "a call takes `r` whole only where it may"
                );
                let borrow = info.borrow;
                let resolved = resolve_via_engine(engine, info.referent_e, &self.refs);
                engine.replace_expr_kind(
                    id,
                    ExprKind::Unary {
                        op: borrow,
                        expr: resolved.into(),
                    },
                );
                true
            }
            // `*r` for a deref-only ref `r` → the literal's binding.
            ExprKind::Unary {
                op: NirUnaryOp::Deref,
                expr: inner,
            } => {
                let inner = *inner;
                // A promoted `Operand::Value` inner names no local — no rewrite.
                let Some(inner_e) = inner.as_expr() else {
                    return false;
                };
                let ExprKind::Local { index, .. } = &engine.body.exprs[inner_e].kind else {
                    return false;
                };
                let index = *index;
                if let Some(info) = self.refs.get(&index).filter(|i| i.eliminable) {
                    assert!(info.derefs_to_place, "`*r` survives only where it may");
                    let resolved = resolve_via_engine(engine, info.referent_e, &self.refs);
                    let referent =
                        std::mem::replace(&mut engine.body.exprs[resolved].kind, ExprKind::Dead);
                    engine.replace_expr_kind(id, referent);
                    return true;
                }
                if !self.deref_sources.contains_key(&index) {
                    return false;
                }
                let value = self.deref_value(engine, index);
                let read = ExprKind::Local {
                    index: value,
                    name: engine.local_name(value),
                };
                engine.replace_expr_kind(id, read);
                true
            }
            _ => false,
        }
    }
}

/// Resolve the unresolved referent `e` into a fresh engine-allocated subtree,
/// splicing in any tracked local's referent transitively. Mirrors the old
/// `resolve`, but builds through the engine so the parent map / use index stay
/// coherent.
fn resolve_via_engine(engine: &mut Engine, e: ExprId, refs: &IndexMap<u32, RefInfo>) -> ExprId {
    enum Step {
        Tracked(ExprId),
        Field(ExprId, u32, String, TypeId, Span),
        Leaf,
    }
    let step = match &engine.body.exprs[e].kind {
        ExprKind::Local { index, .. } => match refs.get(index) {
            Some(info) => Step::Tracked(info.referent_e),
            None => Step::Leaf,
        },
        // A promoted `Operand::Value` receiver has no skeleton place to splice
        // through; clone the field access as-is (`Step::Leaf`).
        ExprKind::FieldAccess {
            expr: inner,
            field_index,
            field_name,
        } if inner.as_expr().is_some() => Step::Field(
            inner.as_expr().expect("checked some"),
            *field_index,
            field_name.clone(),
            engine.body.exprs[e].type_id,
            engine.body.exprs[e].span,
        ),
        _ => Step::Leaf,
    };
    match step {
        Step::Tracked(re) => resolve_via_engine(engine, re, refs),
        Step::Field(inner, field_index, field_name, type_id, span) => {
            let resolved_inner = resolve_via_engine(engine, inner, refs);
            engine.alloc_expr(
                ExprKind::FieldAccess {
                    expr: resolved_inner.into(),
                    field_index,
                    field_name,
                },
                type_id,
                span,
            )
        }
        Step::Leaf => engine.clone_expr(e),
    }
}

/// A pure inline aggregate (`StructLiteral`) referent: substitutable at each
/// `r.field` use because it has no observable effect and projecting a field off
/// it (`project_struct_literal`) drops the rest. Restricted to `&` references
/// by the caller.
fn is_inline_pure_aggregate(body: &Body, id: ExprId) -> bool {
    matches!(&body.exprs[id].kind, ExprKind::StructLiteral { .. }) && is_pure_expr(body, id)
}

/// An expression is a valid referent if it's a pure read of a local — either
/// a bare `Local` or a chain of `FieldAccess` bottoming out at one.
fn is_valid_referent(body: &Body, id: ExprId) -> bool {
    match &body.exprs[id].kind {
        ExprKind::Local { .. } => true,
        // A promoted `Operand::Value` receiver is not a pure local-read chain.
        ExprKind::FieldAccess { expr: inner, .. } => inner
            .as_expr()
            .is_some_and(|ie| is_valid_referent(body, ie)),
        _ => false,
    }
}

/// Local indices bound by more than one `Let`. The inliner may reuse an index
/// when expanding mutually-exclusive branches; a second `Let` would otherwise
/// overwrite the first binding's referent, so such locals are skipped.
fn find_rebound_locals(body: &Body) -> IndexSet<u32> {
    let mut seen: IndexSet<u32> = IndexSet::default();
    let mut rebound: IndexSet<u32> = IndexSet::default();
    body.for_each_reachable_node(|node| {
        if let NodeRef::Stmt(s) = node
            && let StmtKind::Let { local_index, .. } = &body.stmts[s].kind
            && !seen.insert(*local_index)
        {
            rebound.insert(*local_index);
        }
    });
    rebound
}

/// A place that may replace a captured handle, tagged with the pre-order
/// statement position it occurs at (for the capture-interval check) and whether
/// it reaches the handle directly (`Assign`, replaces `q ⊑ referent`) or through
/// a `&mut` alias (reassigns only a *strictly* enclosed field, `q ⊏ referent`).
struct Replacement {
    place: Place,
    pos: usize,
    /// `true` for a `&mut` (strict-prefix), `false` for a direct `Assign`.
    via_mut_ref: bool,
}

/// Per-body positional facts for the capture-at-binding guard: each tracked ref's
/// binding position and last-use position, plus every handle replacement. Ref
/// captures are snapshots, so a replacement invalidates a fold only when it falls
/// in the open-closed interval `(binding, last_use]`; a replacement before the
/// binding predates the capture and one after the last use can't reach it.
struct CaptureFacts {
    binding_pos: IndexMap<u32, usize>,
    last_use: IndexMap<u32, usize>,
    replacements: Vec<Replacement>,
    /// The statement position of every node the walk numbered.
    positions: IndexMap<NodeRef, usize>,
    /// Position range `[entry, exit]` of every `Loop` body (inclusive). Pre-order
    /// numbering makes a loop's statements a contiguous range, so a position `p`
    /// is inside the loop iff `entry <= p <= exit`. Used to extend a captured
    /// ref's live region across a loop's back-edge: a use inside a loop is
    /// re-evaluated every iteration, so a write later in the loop body (in
    /// pre-order) still precedes that use on the next iteration.
    loops: Vec<(usize, usize)>,
}

/// Walk the body in pre-order, numbering statements, and collect the
/// [`CaptureFacts`]. An in-place mutation (method call, index / element write)
/// leaves the handle and is recorded in neither replacement form; a `&mut` or
/// write of a place deeper than a referent is never a prefix and never counts.
fn collect_capture_facts(body: &Body, refs: &IndexMap<u32, RefInfo>) -> CaptureFacts {
    let mut facts = CaptureFacts {
        binding_pos: IndexMap::default(),
        last_use: IndexMap::default(),
        replacements: Vec::new(),
        positions: IndexMap::default(),
        loops: Vec::new(),
    };
    let mut pos = 0;
    capture_walk(
        body,
        NodeRef::Block(body.root()),
        0,
        &mut pos,
        refs,
        &mut facts,
    );
    facts
}

fn capture_walk(
    body: &Body,
    node: NodeRef,
    enclosing: usize,
    pos: &mut usize,
    refs: &IndexMap<u32, RefInfo>,
    facts: &mut CaptureFacts,
) {
    let mut loop_start: Option<usize> = None;
    let here = match node {
        NodeRef::Stmt(s) => {
            let p = *pos;
            *pos += 1;
            match &body.stmts[s].kind {
                StmtKind::Let { local_index, .. } if refs.contains_key(local_index) => {
                    facts.binding_pos.insert(*local_index, p);
                }
                StmtKind::Loop { .. } => loop_start = Some(p),
                _ => {}
            }
            p
        }
        _ => enclosing,
    };
    facts.positions.insert(node, here);
    if let NodeRef::Expr(id) = node {
        match &body.exprs[id].kind {
            ExprKind::Assign { target, .. } => {
                if let Some(place) = place_path(body, *target) {
                    facts.replacements.push(Replacement {
                        place,
                        pos: here,
                        via_mut_ref: false,
                    });
                }
            }
            ExprKind::Unary {
                op: NirUnaryOp::MutRef,
                expr: inner,
            } => {
                if let Some(place) = inner.as_expr().and_then(|e| place_path(body, e)) {
                    facts.replacements.push(Replacement {
                        place,
                        pos: here,
                        via_mut_ref: true,
                    });
                }
            }
            // A use of a tracked ref local (its `let` is not a use — the value is
            // `&E`, never the ref itself). Extends the ref's capture interval.
            ExprKind::Local { index, .. } if refs.contains_key(index) => {
                let slot = facts.last_use.entry(*index).or_insert(here);
                *slot = (*slot).max(here);
            }
            _ => {}
        }
    }
    body.for_each_child(node, |c| capture_walk(body, c, here, pos, refs, facts));
    if let Some(start) = loop_start {
        facts.loops.push((start, pos.saturating_sub(1)));
    }
}

/// Whether `replacement` replaces the handle observed through a reference to
/// `referent`: an `Assign` to the referent or an enclosing field (`q ⊑ referent`),
/// or a `&mut` alias of a *strictly* enclosing field through which a later
/// `*m = …` / `m.f = …` can reassign it (`q ⊏ referent`). `&mut referent` itself
/// is in-place mutation (`arr[i] = …`), which the shared handle folds soundly.
fn replaces_capture(r: &Replacement, referent: &Place) -> bool {
    if r.via_mut_ref {
        &r.place != referent && is_place_prefix(&r.place, referent)
    } else {
        is_place_prefix(&r.place, referent)
    }
}

/// A captured ref's live region ends at its last use, extended across every
/// enclosing loop whose entry follows the binding: a use inside such a loop is
/// re-evaluated each iteration, so the ref is effectively live through the whole
/// loop body (a later-in-pre-order write reaches the use on the back-edge). A
/// loop that also contains the binding is *not* extended — the binding re-runs
/// each iteration, so a fresh capture observes any earlier write.
fn extended_live_end(binding: usize, last_use: usize, loops: &[(usize, usize)]) -> usize {
    let mut end = last_use;
    for &(entry, exit) in loops {
        if entry <= last_use && last_use <= exit && binding < entry {
            end = end.max(exit);
        }
    }
    end
}

/// Whether a store through another handle, or a call, may put a new object on
/// the referent's path while ref `local` is live.
fn replaced_through_heap(
    body: &Body,
    heap: &LazyHeapFrame,
    local: u32,
    info: &RefInfo,
    refs: &IndexMap<u32, RefInfo>,
    facts: &CaptureFacts,
) -> bool {
    let mut crossed = vec![local];
    let Some((root, path)) = referent_path(body, info.referent_e, refs, &mut crossed) else {
        return true;
    };
    if path.is_empty() {
        return false;
    }
    let whole_body = crossed.iter().any(|r| refs[r].inherited);
    let window = facts.last_use.get(&local).map(|&last_use| {
        let binding = crossed
            .iter()
            .map(|r| facts.binding_pos.get(r).copied().unwrap_or(0))
            .min()
            .expect("holds `local`");
        (binding, extended_live_end(binding, last_use, &facts.loops))
    });
    let live = |pos: usize| whole_body || window.is_some_and(|(from, to)| from < pos && pos <= to);
    heap.get(body)
        .place_replaced(heap.effects, body, root, &path, |site| {
            facts.positions.get(&site).is_none_or(|&pos| live(pos))
        })
}

/// The local a referent starts from, and each object on its path with the field
/// taken from it. Adds each tracked ref the path runs through to `crossed`.
fn referent_path(
    body: &Body,
    e: ExprId,
    refs: &IndexMap<u32, RefInfo>,
    crossed: &mut Vec<u32>,
) -> Option<(u32, Vec<(TypeId, u32)>)> {
    let (base, mut path) = field_path(body, e)?;
    let ExprKind::Local { index, .. } = &body.exprs[base].kind else {
        return None;
    };
    let Some(info) = refs.get(index) else {
        return Some((*index, path));
    };
    crossed.push(*index);
    let (root, inner) = referent_path(body, info.referent_e, refs, crossed)?;
    path.extend(inner);
    Some((root, path))
}

/// Whether replacement `r` invalidates ref `local`'s capture, making the
/// `r.field` → re-read fold unsound. An unused ref has no live region; a missing
/// binding position is read as body entry. A direct `Assign` invalidates only
/// within `binding < pos <= end`, while a `&mut` alias does so from anywhere
/// `pos <= end`, staying live past its creation to write at any later point.
fn invalidates_capture(r: &Replacement, local: u32, facts: &CaptureFacts) -> bool {
    let Some(&last_use) = facts.last_use.get(&local) else {
        return false;
    };
    let binding = facts.binding_pos.get(&local).copied().unwrap_or(0);
    let end = extended_live_end(binding, last_use, &facts.loops);
    if r.via_mut_ref {
        r.pos <= end
    } else {
        binding < r.pos && r.pos <= end
    }
}

// ──────────────────────────────────────────────────────────────────────────────
// Pass 1: collect ref bindings + classify every use of each binding.
// ──────────────────────────────────────────────────────────────────────────────

struct Analysis<'a> {
    body: &'a Body,
    rebound: &'a IndexSet<u32>,
    type_table: &'a TypeTable,
}

impl Analysis<'_> {
    fn analyze_block(&self, block: BlockId, refs: &mut IndexMap<u32, RefInfo>) {
        for s in &self.body.blocks[block].stmts {
            self.analyze_stmt(*s, refs);
        }
    }

    fn analyze_stmt(&self, stmt: StmtId, refs: &mut IndexMap<u32, RefInfo>) {
        let body = self.body;
        if let StmtKind::Let {
            local_index, value, ..
        } = &body.stmts[stmt].kind
            && let Some(ve) = value.and_then(Operand::as_expr)
        {
            self.register_let_binding(*local_index, ve, refs);
        }
        // Then classify uses in the statement's children (the value, nested blocks).
        let mut kids = Vec::new();
        body.for_each_child(NodeRef::Stmt(stmt), |c| kids.push(c));
        for c in kids {
            self.analyze_node(c, refs);
        }
    }

    fn register_let_binding(
        &self,
        local_index: u32,
        value: ExprId,
        refs: &mut IndexMap<u32, RefInfo>,
    ) {
        let body = self.body;
        if self.rebound.contains(&local_index) {
            return;
        }
        // Pattern (1): `let r = &E` / `let r = &mut E` with E a pure-read referent,
        // or `let r = &E` (shared only) with E a pure inline aggregate (e.g. the
        // inlined `len(&self)` binds `self = &String { … }`). Substituting a pure
        // aggregate at each `r.field` use lets `project_struct_literal` fold it; a
        // `&mut` to a temporary aggregate is excluded since separate substituted
        // copies would not share a write.
        if let ExprKind::Unary { op, expr } = &body.exprs[value].kind
            && matches!(op, NirUnaryOp::Ref | NirUnaryOp::MutRef)
            && let Some(referent_e) = expr.as_expr()
        {
            let is_place = is_valid_referent(body, referent_e);
            if is_place
                || (matches!(op, NirUnaryOp::Ref) && is_inline_pure_aggregate(body, referent_e))
            {
                let not_cell = self
                    .type_table
                    .cell_payload(body.exprs[value].type_id)
                    .is_none();
                refs.insert(
                    local_index,
                    RefInfo {
                        referent_e,
                        eliminable: true,
                        inherited: false,
                        borrow: *op,
                        passes_whole: matches!(body.exprs[referent_e].kind, ExprKind::Local { .. })
                            && not_cell,
                        derefs_to_place: is_place && not_cell,
                    },
                );
                return;
            }
        }
        // Pattern (2): `let r = s` where s is itself a tracked ref local.
        if let ExprKind::Local { index, .. } = &body.exprs[value].kind
            && let Some(info) = refs.get(index)
        {
            let inherited = RefInfo {
                referent_e: info.referent_e,
                eliminable: info.eliminable,
                inherited: true,
                borrow: info.borrow,
                passes_whole: info.passes_whole,
                derefs_to_place: info.derefs_to_place,
            };
            refs.insert(local_index, inherited);
        }
    }

    fn analyze_node(&self, node: NodeRef, refs: &mut IndexMap<u32, RefInfo>) {
        match node {
            NodeRef::Expr(id) => self.analyze_expr(id, refs),
            NodeRef::Block(b) => self.analyze_block(b, refs),
            NodeRef::Stmt(s) => self.analyze_stmt(s, refs),
            NodeRef::Pat(_) => {
                // Patterns may carry a `ConstantValue` sub-expression; classify it.
                let mut kids = Vec::new();
                self.body.for_each_child(node, |c| kids.push(c));
                for c in kids {
                    self.analyze_node(c, refs);
                }
            }
        }
    }

    fn analyze_expr_operand(&self, op: Operand, refs: &mut IndexMap<u32, RefInfo>) {
        if let Some(e) = op.as_expr() {
            self.analyze_expr(e, refs);
        }
    }

    fn analyze_expr(&self, id: ExprId, refs: &mut IndexMap<u32, RefInfo>) {
        let body = self.body;
        match &body.exprs[id].kind {
            // Field access on a tracked ref local: the pattern we optimize — an
            // acceptable use, so do not mark non-eliminable. Recurse into a
            // non-Local inner so nested ref uses are still classified.
            ExprKind::FieldAccess { expr: inner, .. } => {
                let inner = *inner;
                // A promoted `Operand::Value` inner is a constant, not a tracked ref.
                if let Some(ie) = inner.as_expr()
                    && let ExprKind::Local { index, .. } = &body.exprs[ie].kind
                    && refs.contains_key(index)
                {
                    return;
                }
                self.analyze_expr_operand(inner, refs);
            }
            // `*r` reads the place `r` names.
            ExprKind::Unary {
                op: NirUnaryOp::Deref,
                expr: inner,
            } => {
                let inner = *inner;
                if let Some(ie) = inner.as_expr()
                    && let ExprKind::Local { index, .. } = &body.exprs[ie].kind
                    && refs.get(index).is_some_and(|info| info.derefs_to_place)
                {
                    return;
                }
                self.analyze_expr_operand(inner, refs);
            }
            // A call handed `r` whole takes `&E` in its place where `r` passes whole.
            ExprKind::Call { args, .. } => {
                for arg in args.iter().map(|a| a.expr) {
                    if let Some(ae) = arg.as_expr()
                        && let ExprKind::Local { index, .. } = &body.exprs[ae].kind
                        && refs.get(index).is_some_and(|info| info.passes_whole)
                    {
                        continue;
                    }
                    self.analyze_expr_operand(arg, refs);
                }
            }
            // Any other use of a tracked ref local: non-eliminable.
            ExprKind::Local { index, .. } => {
                let index = *index;
                if let Some(info) = refs.get_mut(&index) {
                    info.eliminable = false;
                }
            }
            _ => {
                let mut kids = Vec::new();
                body.for_each_child(NodeRef::Expr(id), |c| kids.push(c));
                for c in kids {
                    self.analyze_node(c, refs);
                }
            }
        }
    }
}

// ──────────────────────────────────────────────────────────────────────────────
// Deref-only elision: `let r = &StructLit; ... *r ...` → bind the literal by value.
// ──────────────────────────────────────────────────────────────────────────────

/// A local bound to a freshly built aggregate and only ever read back through
/// `*x`. Freshness is what lets a binding by value stand for the reference.
struct DerefOnlyRef {
    source_e: ExprId,
    eliminable: bool,
}

fn deref_collect_block(
    body: &Body,
    block: BlockId,
    rebound: &IndexSet<u32>,
    refs: &mut IndexMap<u32, DerefOnlyRef>,
) {
    for s in &body.blocks[block].stmts {
        deref_collect_stmt(body, *s, rebound, refs);
    }
}

fn deref_collect_stmt(
    body: &Body,
    stmt: StmtId,
    rebound: &IndexSet<u32>,
    refs: &mut IndexMap<u32, DerefOnlyRef>,
) {
    if let StmtKind::Let {
        local_index, value, ..
    } = &body.stmts[stmt].kind
        && !rebound.contains(local_index)
        && let Some(ve) = value.and_then(Operand::as_expr)
        && let Some(src_e) = deref_only_source(body, ve)
    {
        refs.insert(
            *local_index,
            DerefOnlyRef {
                source_e: src_e,
                eliminable: true,
            },
        );
    }
    let mut kids = Vec::new();
    body.for_each_child(NodeRef::Stmt(stmt), |c| kids.push(c));
    for c in kids {
        deref_collect_node(body, c, rebound, refs);
    }
}

/// The freshly built aggregate a `let` binds, either as `&Literal` or as the
/// literal itself.
fn deref_only_source(body: &Body, value_e: ExprId) -> Option<ExprId> {
    let candidate = match &body.exprs[value_e].kind {
        ExprKind::Unary {
            op: NirUnaryOp::Ref | NirUnaryOp::MutRef,
            expr,
        } => expr.as_expr()?,
        _ => value_e,
    };
    matches!(
        body.exprs[candidate].kind,
        ExprKind::StructLiteral { .. }
            | ExprKind::TupleLiteral { .. }
            | ExprKind::ArrayLiteral { .. }
    )
    .then_some(candidate)
}

fn deref_collect_node(
    body: &Body,
    node: NodeRef,
    rebound: &IndexSet<u32>,
    refs: &mut IndexMap<u32, DerefOnlyRef>,
) {
    match node {
        NodeRef::Expr(id) => deref_collect_expr(body, id, rebound, refs),
        NodeRef::Block(b) => deref_collect_block(body, b, rebound, refs),
        NodeRef::Stmt(s) => deref_collect_stmt(body, s, rebound, refs),
        NodeRef::Pat(_) => {
            let mut kids = Vec::new();
            body.for_each_child(node, |c| kids.push(c));
            for c in kids {
                deref_collect_node(body, c, rebound, refs);
            }
        }
    }
}

fn deref_collect_expr_operand(
    body: &Body,
    op: Operand,
    rebound: &IndexSet<u32>,
    refs: &mut IndexMap<u32, DerefOnlyRef>,
) {
    if let Some(e) = op.as_expr() {
        deref_collect_expr(body, e, rebound, refs);
    }
}

fn deref_collect_expr(
    body: &Body,
    id: ExprId,
    rebound: &IndexSet<u32>,
    refs: &mut IndexMap<u32, DerefOnlyRef>,
) {
    match &body.exprs[id].kind {
        // `*r` where r is a deref-only candidate: an acceptable use.
        ExprKind::Unary {
            op: NirUnaryOp::Deref,
            expr: inner,
        } => {
            let inner = *inner;
            // A promoted `Operand::Value` inner names no local candidate.
            if let Some(ie) = inner.as_expr()
                && let ExprKind::Local { index, .. } = &body.exprs[ie].kind
                && refs.contains_key(index)
            {
                return;
            }
            deref_collect_expr_operand(body, inner, rebound, refs);
        }
        // Any other bare use of r disqualifies it.
        ExprKind::Local { index, .. } => {
            let index = *index;
            if let Some(info) = refs.get_mut(&index) {
                info.eliminable = false;
            }
        }
        _ => {
            let mut kids = Vec::new();
            body.for_each_child(NodeRef::Expr(id), |c| kids.push(c));
            for c in kids {
                deref_collect_node(body, c, rebound, refs);
            }
        }
    }
}
