//! Loop-Invariant Code Motion for Wado NIR. Two kinds of candidate move to the
//! pre-header: a field access on a variable the loop does not modify (legality
//! via [`ModifiedVars`]), and a pure-arithmetic subtree whose `Local` leaves are
//! pre-header-stable, deduped by structural identity ([`ArithKey`]). Runs as a
//! [`Rule`] whose `apply_block` fires once and covers every loop in the body.

use std::cell::Cell;
use std::ops::ControlFlow;

use crate::compiler_trace;

use crate::hashmap::{IndexMap, IndexSet};
use crate::intrinsic::Intrinsic;
use crate::name::{LICM_HOIST, is_licm_hoist, minted_what};
use crate::nir::{FuncId, FuncParts, NirBinaryOp, NirUnaryOp, StructDecls};
use crate::nir_arena::{
    BlockId, Body, ExprId, ExprKind, NodeRef, Operand, PatKind, StmtId, StmtKind,
};
use crate::nir_engine::{Engine, Rule};
use crate::nir_package::NirPackage;
use crate::nir_value_graph::{ConstIdentity, ValueId, ValueKind};
use crate::tir::{ResolvedType, TypeId};
use crate::token::Span;
use crate::type_table::TypeTable;

use cranelift_entity::EntityRef;
use indexmap::map::Entry;

use super::gate::{FunctionGate, GatedPass};
use crate::nir::NirLocal;
use crate::nir_arena::PatId;
use crate::nir_value_graph::ValuePool;
use crate::optimize::arena_query::{
    PureShape, body_contains_loop, is_hoistable_binop, is_hoistable_unop, is_loop, is_pure_operand,
    local_available_at, operand_local, stmt_diverges, storage_root,
};
use crate::optimize::condition_implication::{eliminate_at_root, may_hold_checks};
use crate::optimize::heap_effect::{
    Effect, FrameParam, HeapEffects, HeapEffectsCache, LazyHeapFrame,
};

/// Field writes by pointee type, each with the local the write goes through
/// where its receiver is one.
#[derive(Default)]
struct FieldWrites(IndexMap<(TypeId, u32), IndexSet<Option<u32>>>);

impl FieldWrites {
    fn insert(&mut self, pointee: TypeId, field_idx: u32, receiver: Option<u32>) {
        self.0
            .entry((pointee, field_idx))
            .or_default()
            .insert(receiver);
    }

    /// Whether a write may reach `root`'s object: one through no local, or
    /// through a local whose objects `shares` does not rule apart from it.
    fn reach(&self, pointee: TypeId, field_idx: u32, shares: impl Fn(u32) -> bool) -> bool {
        self.0.get(&(pointee, field_idx)).is_some_and(|receivers| {
            receivers
                .iter()
                .any(|receiver| receiver.is_none_or(&shares))
        })
    }
}

/// Tracks which variables and fields are modified within a loop.
///
/// Distinguishes between full-object modification (e.g., `buf = new_string`, `&mut buf`)
/// and field-level modification (e.g., `buf.len = buf.len + 1`), enabling LICM to
/// hoist field accesses like `buf.repr` even when `buf.len` is modified.
///
/// Also tracks GC reference aliases: when `let a = b` copies a GC struct reference,
/// `a` and `b` point to the same heap object. Modifications through one alias must
/// prevent hoisting field accesses on the other.
#[derive(Default)]
struct ModifiedVars {
    /// Locals that are fully modified (assigned as a whole, borrowed `&mut`
    /// outside a call argument, a cell passed `&mut`, etc.).
    /// Membership poisons the whole alias set: a full modification of one alias
    /// may write the shared heap object every alias points at.
    fully: IndexSet<u32>,
    /// Alias locals (re)bound by an in-loop `let x = y` / `let r = &y`: the
    /// local itself is not pre-header-stable (its binding runs inside the
    /// loop), but the binding writes only the local slot, never the pointee —
    /// so, unlike `fully`, membership does not poison the alias set.
    rebound: IndexSet<u32>,
    /// (`local_index`, `field_index`) pairs where only a specific field is modified.
    fields: IndexSet<(u32, u32)>,
    /// GC alias pairs: if `(a, b)` is present, `a` and `b` may point to the same object.
    aliases: Vec<(u32, u32)>,
    /// Every field written in the loop, by pointee type. Wado references alias,
    /// so a write through one `&T` is seen through any other; the
    /// `(local, field)` tracking above misses writes via a different alias.
    /// Used by `is_field_aliasing_written`.
    field_writes: FieldWrites,
    /// Every direct and indirect call in the loop.
    call_sites: Vec<ExprId>,
    /// The loop's [`exit_blocks`], which the collection skips: what they write
    /// reaches no later iteration. A hoist serves a read in one only ahead of
    /// such a write ([`replace_in_exit_block`]).
    spared: IndexSet<BlockId>,
    /// The [`emptiable_locals`] the loop asks `is_moved` of outside `spared`. One
    /// may be the null a move leaves, and reading a field of that traps, so a
    /// field of one stays behind the question.
    maybe_moved: IndexSet<u32>,
}

impl ModifiedVars {
    fn insert_full(&mut self, local_idx: u32) {
        self.fully.insert(local_idx);
    }

    fn insert_rebound(&mut self, local_idx: u32) {
        self.rebound.insert(local_idx);
    }

    fn insert_field(&mut self, local_idx: u32, field_idx: u32) {
        self.fields.insert((local_idx, field_idx));
    }

    /// Whether a field write in the loop may reach `root.field_idx`. A write
    /// through a local whose objects the body's [`HeapFrame`] keeps apart from
    /// `root`'s cannot: `stack.used = …` on a list the body built leaves a
    /// parameter's `used` alone.
    ///
    /// [`HeapFrame`]: crate::optimize::heap_effect::HeapFrame
    fn field_written(
        &self,
        ctx: &LicmCtx,
        body: &Body,
        root: u32,
        root_type: TypeId,
        field_idx: u32,
    ) -> bool {
        let pointee = ctx.type_table.peel_spelled_refs(root_type);
        self.field_writes.reach(pointee, field_idx, |receiver| {
            ctx.heap.get(body).locals_may_share(receiver, root)
        })
    }

    /// True when hoisting `root.field_idx` is unsound: another handle on the
    /// object writes that field in the loop, directly or inside a call.
    fn is_field_aliasing_written(
        &self,
        ctx: &LicmCtx,
        body: &Body,
        root: u32,
        root_type: TypeId,
        field_idx: u32,
    ) -> bool {
        self.field_written(ctx, body, root, root_type, field_idx)
            || self.call_writes_field(ctx, body, root, root_type, field_idx)
    }

    /// True when a call in the loop may write `root.field_idx`.
    fn call_writes_field(
        &self,
        ctx: &LicmCtx,
        body: &Body,
        root: u32,
        root_type: TypeId,
        field_idx: u32,
    ) -> bool {
        let Some(key) = ctx.type_table.heap_object_key(root_type) else {
            return false;
        };
        let watch = Watch {
            key,
            root,
            field: field_idx,
        };
        self.call_sites
            .iter()
            .any(|&call| ctx.call_writes_field(body, call, watch))
    }

    fn add_alias(&mut self, a: u32, b: u32) {
        self.aliases.push((a, b));
    }

    /// Collect all locals that alias with `local_idx` (transitively).
    fn alias_set(&self, local_idx: u32) -> IndexSet<u32> {
        let mut set = IndexSet::default();
        set.insert(local_idx);
        let mut changed = true;
        while changed {
            changed = false;
            for &(a, b) in &self.aliases {
                if set.contains(&a) && set.insert(b) {
                    changed = true;
                }
                if set.contains(&b) && set.insert(a) {
                    changed = true;
                }
            }
        }
        set
    }

    /// Returns true if hoisting `local_idx.field_idx` to the pre-header is
    /// legal: the local itself is not (re)bound inside the loop (a rebound
    /// local is out of scope at the pre-header), it is not fully modified,
    /// the specific field is not field-modified, and it holds an object for
    /// sure — considering all aliases of the local. A `rebound` alias does not
    /// block: its binding rewrites only the alias slot, never the shared
    /// pointee.
    fn is_field_hoistable(&self, local_idx: u32, field_idx: u32) -> bool {
        if self.rebound.contains(&local_idx) {
            return false;
        }
        let aliases = self.alias_set(local_idx);
        for &idx in &aliases {
            if self.fully.contains(&idx)
                || self.fields.contains(&(idx, field_idx))
                || self.maybe_moved.contains(&idx)
            {
                return false;
            }
        }
        true
    }

    /// Whether `local_idx`'s value can change inside the loop — i.e. it is
    /// **not** loop-invariant: it is (re)bound by an in-loop `let`, or it (or
    /// any alias) is fully modified.
    fn local_modified(&self, local_idx: u32) -> bool {
        self.rebound.contains(&local_idx)
            || self
                .alias_set(local_idx)
                .iter()
                .any(|idx| self.fully.contains(idx))
    }
}

/// Apply Loop-Invariant Code Motion to all functions in the project.
pub fn apply_licm(
    project: &mut NirPackage,
    gate: &mut FunctionGate,
    heap: &mut HeapEffectsCache,
) -> bool {
    let type_table = project.type_table.borrow();
    let facts = gate.engine_facts(project, &type_table);
    let effects = heap.effects(project, &type_table, gate.exec());
    let is_moved = project.intrinsic_func_id(Intrinsic::IsMoved);
    let structs = StructDecls::new(&project.structs);
    let functions = &project.functions;
    gate.run_gated_par(GatedPass::Licm, functions.len(), |buffers, fid| {
        let mut func = functions[fid.index()].borrow_mut();
        let Some(body) = &func.body else {
            return false;
        };
        let has_checks = may_hold_checks(body);
        if !has_checks && !body_contains_loop(body) {
            return false;
        }
        let params = FrameParam::of(&func.params);
        let rule = LicmRule {
            structs: &structs,
            is_moved,
            effects: &effects,
            params: &params,
            applied: Cell::new(false),
        };
        let id = func.id;
        let FuncParts {
            body,
            locals,
            params,
            address_taken_locals,
            name,
            ..
        } = func.parts();
        let body = body.expect("checked above");
        let mut engine = facts.engine(id, body, buffers, locals, params, address_taken_locals);
        let licm_changed = engine.run(&[&rule]);
        // Condition implication shares licm's session: licm hoists only
        // loop-invariant, move-safe code, so values are preserved.
        // cond-impl runs after licm here — the same
        // document order as the standalone passes — so it still sees the hoisted
        // body.
        let cond_changed = has_checks && eliminate_at_root(&mut engine);
        if licm_changed || cond_changed {
            compiler_trace!(
                "opt_loop",
                "licm changed {name} (licm={licm_changed} cond={cond_changed})"
            );
        }
        licm_changed || cond_changed
    })
}

/// Standalone-session rule whose single `apply_block` performs the whole-
/// function LICM walk at the body root.
pub(super) struct LicmRule<'a> {
    structs: &'a StructDecls<'a>,
    is_moved: Option<FuncId>,
    effects: &'a HeapEffects<'a>,
    params: &'a [FrameParam],
    applied: Cell<bool>,
}

impl Rule for LicmRule<'_> {
    fn apply_block(&self, engine: &mut Engine, block: BlockId) -> bool {
        if engine.parent_of(NodeRef::Block(block)).is_some() {
            return false;
        }
        if self.applied.replace(true) {
            return false;
        }
        let root = engine.body.root();
        let mut ctx = LicmCtx::new(
            engine.type_table(),
            self.structs,
            self.is_moved,
            engine.body,
            self.effects,
            self.params,
            engine.locals(),
        );
        let mut outer_aliases: Vec<(u32, u32)> = Vec::new();
        licm_block(engine, root, &mut ctx, &mut outer_aliases)
    }
}

/// The locals that may hold the null a move leaves in the place it empties: one
/// assigned whole, or bound to what may itself be empty. A parameter is handed
/// an object, a literal builds one, and a local bound to a local holds what that
/// one does.
fn emptiable_locals(body: &Body) -> IndexSet<u32> {
    let mut emptiable = IndexSet::default();
    let mut copies: Vec<(u32, u32)> = Vec::new();
    body.for_each_reachable_node(|node| match node {
        NodeRef::Stmt(s) => {
            if let StmtKind::Let {
                local_index,
                value: Some(value),
                ..
            } = &body.stmts[s].kind
            {
                let literal = value.as_expr().is_some_and(|e| {
                    matches!(
                        body.exprs[e].kind,
                        ExprKind::StructLiteral { .. }
                            | ExprKind::TupleLiteral { .. }
                            | ExprKind::ArrayLiteral { .. }
                    )
                });
                if let Some(source) = operand_local(body, *value) {
                    copies.push((*local_index, source));
                } else if !literal {
                    emptiable.insert(*local_index);
                }
            }
        }
        NodeRef::Expr(e) => {
            if let ExprKind::Assign { target, .. } = &body.exprs[e].kind {
                emptiable.extend(operand_local(body, (*target).into()));
            }
        }
        NodeRef::Pat(p) => {
            if let PatKind::Binding { local_index, .. } = &body.pats[p].kind {
                emptiable.insert(*local_index);
            }
        }
        NodeRef::Block(_) => {}
    });
    let mut grew = true;
    while grew {
        grew = false;
        for &(copy, source) in &copies {
            grew |= emptiable.contains(&source) && emptiable.insert(copy);
        }
    }
    emptiable
}

/// What an invariant arithmetic hoist is minted under, beside a field hoist's
/// field name.
const ARITH_HOIST: &str = "arith";

/// Per-function LICM session state, threaded through the whole walk.
struct LicmCtx<'a> {
    type_table: &'a TypeTable,
    structs: &'a StructDecls<'a>,
    /// `None` in a program that moves nothing.
    is_moved: Option<FuncId>,
    /// The [`emptiable_locals`], this session's hoists among them.
    emptiable: IndexSet<u32>,
    /// A local minted after the first query has no heap class and is answered
    /// for conservatively.
    heap: LazyHeapFrame<'a, 'a>,
    /// Locals created by a LICM hoist. Every hoist in this session inserts
    /// its fresh local; at session start the set is seeded from
    /// [`is_licm_hoist`] — the only marker that persists on hoist locals
    /// surviving from a prior pass invocation.
    hoist_locals: IndexSet<u32>,
}

impl<'a> LicmCtx<'a> {
    fn new(
        type_table: &'a TypeTable,
        structs: &'a StructDecls<'a>,
        is_moved: Option<FuncId>,
        body: &Body,
        effects: &'a HeapEffects<'a>,
        params: &'a [FrameParam],
        locals: &[NirLocal],
    ) -> Self {
        let hoist_locals = locals
            .iter()
            .enumerate()
            .filter(|(_, l)| is_licm_hoist(&l.name))
            .map(|(i, _)| i as u32)
            .collect();
        Self {
            type_table,
            structs,
            is_moved,
            emptiable: is_moved.map_or_else(IndexSet::default, |_| emptiable_locals(body)),
            heap: LazyHeapFrame::new(effects, params.to_vec()),
            hoist_locals,
        }
    }

    /// [`Self::alloc_hoist`] of the field `candidate` reads, named after it.
    fn alloc_field_hoist(
        &mut self,
        engine: &mut Engine,
        candidate: &HoistCandidate,
        is_mut: bool,
    ) -> u32 {
        let field = self.structs.field_name(
            candidate.object_type,
            candidate.field_index,
            self.type_table,
        );
        self.alloc_hoist(engine, &field, candidate.type_id, is_mut)
    }

    /// Allocate a hoist local minted as [`LICM_HOIST`] narrowed by `what`,
    /// recording it as one of this session's hoists.
    fn alloc_hoist(&mut self, engine: &mut Engine, what: &str, ty: TypeId, is_mut: bool) -> u32 {
        let index = engine.alloc_minted_local(&minted_what(LICM_HOIST, what), ty, is_mut);
        self.hoist_locals.insert(index);
        // It holds a field, which a move may have emptied.
        self.emptiable.insert(index);
        index
    }

    /// Whether `call` may write field `field` of a `key` object that `root`
    /// holds.
    fn call_writes_field(&self, body: &Body, call: ExprId, watch: Watch) -> bool {
        let Watch { key, root, field } = watch;
        self.heap
            .get(body)
            .call_may(self.heap.effects, body, call, Effect::Write, key, root)
            && self
                .heap
                .effects
                .call_may_write_field(body, call, key, field)
    }
}

/// Collect a node's children into a buffer, so a mutating walk can recurse
/// without holding the [`Body::for_each_child`] borrow across the mutation.
fn child_nodes(body: &Body, node: NodeRef) -> Vec<NodeRef> {
    let mut children = Vec::new();
    body.for_each_child(node, |c| children.push(c));
    children
}

/// Apply LICM to all loops in a block.
///
/// `outer_aliases` accumulates `let x = y` (and `&y` / `&mut y` / labeled-
/// or plain-block tail equivalents) pairs from let-statements that
/// precede each loop. The fixpoint loop in `licm_loop` consumes these so
/// that a write to one alias inside the loop body invalidates hoist
/// candidates targeting the other alias.
fn licm_block(
    engine: &mut Engine,
    block: BlockId,
    ctx: &mut LicmCtx,
    outer_aliases: &mut Vec<(u32, u32)>,
) -> bool {
    let mut changed = false;
    let mut new_stmts = Vec::new();

    // Iterate a clone, not `mem::take`: `hoist_invariant_arith` walks from
    // the body root mid-walk, so ancestor blocks must stay populated.
    for s in engine.body.blocks[block].stmts.clone() {
        // Classify without holding the borrow across the mutable recursion.
        let loop_body = match &engine.body.stmts[s].kind {
            StmtKind::Loop { body: lb } => Some(*lb),
            StmtKind::Let {
                local_index, value, ..
            } => {
                // Track outer-scope aliases so a subsequent loop's LICM can
                // see them.
                if let Some(ve) = value.and_then(Operand::as_expr)
                    && let Some(src_idx) = extract_alias_source(engine.body, ve)
                    && is_gc_heap_type(engine.body.exprs[ve].type_id, ctx.type_table)
                {
                    outer_aliases.push((*local_index, src_idx));
                }
                None
            }
            StmtKind::Expr(_)
            | StmtKind::Return { .. }
            | StmtKind::If { .. }
            | StmtKind::LabeledBlock { .. }
            | StmtKind::Break { .. }
            | StmtKind::Continue
            | StmtKind::LetDestructure { .. } => None,
        };

        if let Some(lb) = loop_body {
            changed |= share_preheader_reads(engine, &new_stmts);
            let preheader = preheader_field_hoists(engine.body, &new_stmts);
            let (hoist_stmts, loop_changed) = licm_loop(engine, lb, ctx, outer_aliases, &preheader);
            changed |= loop_changed;
            new_stmts.extend(hoist_stmts);
        } else {
            // Recurse into every nested block — `if`/`match`/`switch` arms,
            // labeled blocks, expression blocks in a `let` value — so loops
            // anywhere under this statement are visited. Sharing the alias
            // accumulator across sibling branches is safe: aliasing is
            // monotone-correct (extra aliases only cause conservative misses,
            // never wrong hoists).
            changed |= licm_children(engine, NodeRef::Stmt(s), ctx, outer_aliases);
        }
        new_stmts.push(s);
    }

    engine.set_block_stmts(block, new_stmts);
    changed
}

/// Recurse `licm_block` into every block child under `node` (a statement or
/// expression), descending expression children to find them.
fn licm_children(
    engine: &mut Engine,
    node: NodeRef,
    ctx: &mut LicmCtx,
    outer_aliases: &mut Vec<(u32, u32)>,
) -> bool {
    let mut changed = false;
    for c in child_nodes(engine.body, node) {
        match c {
            NodeRef::Block(b) => changed |= licm_block(engine, b, ctx, outer_aliases),
            NodeRef::Expr(e) => {
                changed |= licm_children(engine, NodeRef::Expr(e), ctx, outer_aliases);
            }
            NodeRef::Pat(_) => {}
            NodeRef::Stmt(_) => panic!("statement child outside a block"),
        }
    }
    changed
}

/// Apply LICM to a single loop, returning hoisting statement ids to prepend and
/// whether anything under the loop changed.
fn licm_loop(
    engine: &mut Engine,
    loop_body: BlockId,
    ctx: &mut LicmCtx,
    outer_aliases: &[(u32, u32)],
    preheader: &[HoistedField],
) -> (Vec<StmtId>, bool) {
    let mut all_hoist_stmts = Vec::new();

    // Nested loops first, so what they hoist into this body is a candidate here
    // in the same walk: one walk carries an invariant out of a whole nest. The
    // nested `licm_block` accumulates aliases from this loop's `let`s itself.
    let mut nested_aliases: Vec<(u32, u32)> = outer_aliases.to_vec();
    let mut changed = licm_block(engine, loop_body, ctx, &mut nested_aliases);

    let spared = exit_blocks(engine.body, loop_body, ctx.type_table);

    // Run LICM iteratively until no more candidates are found (second-level
    // hoisting), bounded to avoid pathological cases.
    const MAX_LICM_ITERATIONS: usize = 10;
    for _iteration in 0..MAX_LICM_ITERATIONS {
        // Step 1: Collect the variables an iteration modifies for a later one.
        let modified_vars = modified_in(engine.body, loop_body, outer_aliases, &spared, ctx);

        // Step 2: Collect immutable reference bindings for look-through, then
        // keep only bindings whose local provably holds `&source` at every
        // in-loop use: bound by exactly one `let` (a second binding could
        // retarget it) and never reassigned or `&mut`-escaped (`fully`).
        let mut ref_bindings =
            collect_immutable_ref_bindings(engine.body, loop_body, ctx.type_table);
        ref_bindings.retain(|local, binding| {
            binding.let_count == 1 && !modified_vars.fully.contains(local)
        });

        // Step 3: Find field accesses that can be hoisted, deduped by
        // (local, field); locals are allocated in step 4.
        let mut candidates = Vec::new();
        let mut seen = IndexSet::default();
        find_hoist_candidates(
            engine.body,
            NodeRef::Block(loop_body),
            &modified_vars,
            &ref_bindings,
            &mut candidates,
            &mut seen,
        );

        // Step 3.5: Drop `x.f` candidates another handle on `x`'s object may
        // write in the loop, directly or inside a call (#1472 cascade).
        candidates.retain(|c| {
            let root_ty = candidate_root_ty(engine, c.local_index, c.type_id);
            !modified_vars.is_field_aliasing_written(
                ctx,
                engine.body,
                c.local_index,
                root_ty,
                c.field_index,
            )
        });

        if candidates.is_empty() {
            // Field-hoisting has converged for this loop. Try hoisting maximal
            // pre-header-stable pure-arithmetic subexpressions (e.g. the
            // `$licm_end - $licm_start` a scan loop recomputes in its guard
            // every iteration). Runs here, after field-hoisting, so the
            // `$licm_*` locals it created are visible as stable operands. It
            // rewrites every read, so it sees every write.
            let every_write = modified_in(
                engine.body,
                loop_body,
                outer_aliases,
                &IndexSet::default(),
                ctx,
            );
            if hoist_invariant_arith(engine, loop_body, &every_write, &mut all_hoist_stmts, ctx) {
                changed = true;
                continue;
            }
            break;
        }

        // Step 4: Create hoisting statements. The allocated name travels with
        // the replacement so every rewritten read reuses it verbatim.
        let mut replacements = Vec::with_capacity(candidates.len());
        for candidate in candidates {
            if let Some(held) = preheader.iter().find(|h| {
                h.local_index == candidate.local_index
                    && h.field_index == candidate.field_index
                    && !modified_vars.fully.contains(&h.new_local_index)
                    && !modified_vars.rebound.contains(&h.new_local_index)
            }) {
                replacements.push(held.clone());
                continue;
            }
            let local_type_id = {
                let locals = engine.locals();
                if (candidate.local_index as usize) < locals.len() {
                    locals[candidate.local_index as usize].type_id
                } else {
                    candidate.type_id
                }
            };

            let new_local_index =
                ctx.alloc_field_hoist(engine, &candidate, /* is_mut */ false);
            let hoist_name = engine.local_name(new_local_index);

            // Build `local.field` as fresh arena nodes via the engine.
            let local_expr = engine.alloc_expr(
                ExprKind::Local {
                    index: candidate.local_index,
                    name: candidate.local_name.clone(),
                },
                local_type_id,
                Span::new(0, 0, 0, 0),
            );
            let field_access_expr = engine.alloc_expr(
                ExprKind::FieldAccess {
                    expr: local_expr.into(),
                    field_index: candidate.field_index,
                },
                candidate.type_id,
                Span::new(0, 0, 0, 0),
            );
            let hoist_stmt = engine.alloc_stmt(
                StmtKind::Let {
                    name: hoist_name.clone(),
                    local_index: new_local_index,
                    is_mut: false,
                    type_id: candidate.type_id,
                    value: Some(field_access_expr.into()),
                    skip_value_copy: true,
                },
                Span::new(0, 0, 0, 0),
            );
            all_hoist_stmts.push(hoist_stmt);
            replacements.push(HoistedField {
                local_index: candidate.local_index,
                field_index: candidate.field_index,
                new_local_index,
                name: hoist_name,
            });
        }

        // Step 5: Replace field accesses in the loop body with the hoisted
        // locals. A read served by a preheader hoist changes the body too,
        // though it adds no statement.
        changed = true;
        replace_hoisted(
            engine,
            NodeRef::Block(loop_body),
            &replacements,
            &ref_bindings,
            &HoistScope {
                ctx,
                loop_writes: &modified_vars,
            },
        );
    }

    // Step 6: reloadable field-load hoisting.
    hoist_reloadable_field_loads(engine, loop_body, ctx, outer_aliases, &mut all_hoist_stmts);

    changed |= !all_hoist_stmts.is_empty();
    (all_hoist_stmts, changed)
}

/// The immutable `let x = r.f`s in the run of pure `let`s directly ahead of a
/// loop, an earlier hoist or the program's own (`let n = xs.len()` inlined).
/// Nothing in the run writes, so each still holds what a new hoist of the same
/// field would read, as long as no later `let` in it rebinds `r` or `x`.
/// Reusing it keeps the guard and the checks it dominates reading one local.
fn preheader_field_hoists(body: &Body, ahead: &[StmtId]) -> Vec<HoistedField> {
    let mut rebound: Vec<u32> = Vec::new();
    let mut held = Vec::new();
    for &s in pure_let_run(body, ahead).iter().rev() {
        let StmtKind::Let {
            name,
            local_index,
            is_mut,
            value: Some(value),
            ..
        } = &body.stmts[s].kind
        else {
            unreachable!("the run holds only valued `let`s");
        };
        // A mutable `let` is a reload target, rewritten inside the loop.
        if !*is_mut
            && !rebound.contains(local_index)
            && let Some(value) = value.as_expr()
            && let ExprKind::FieldAccess {
                expr, field_index, ..
            } = &body.exprs[value].kind
            && let Some(root) = expr.as_expr()
            && let ExprKind::Local { index, .. } = body.exprs[root].kind
            && !rebound.contains(&index)
        {
            held.push(HoistedField {
                local_index: index,
                field_index: *field_index,
                new_local_index: *local_index,
                name: name.clone(),
            });
        }
        rebound.push(*local_index);
    }
    held
}

/// The `let`s of pure values that end `ahead`.
fn pure_let_run<'a>(body: &Body, ahead: &'a [StmtId]) -> &'a [StmtId] {
    let start = ahead
        .iter()
        .rposition(|&s| {
            !matches!(
                &body.stmts[s].kind,
                StmtKind::Let { value: Some(value), .. } if is_pure_operand(body, *value)
            )
        })
        .map_or(0, |i| i + 1);
    &ahead[start..]
}

/// Turn a later immutable `let` of [`preheader_field_hoists`]'s run that
/// computes what an earlier one does into a copy of it. Nothing in the run
/// writes, so equal [`PureShape`]s are equal values. A hoist made while its
/// value was still out of sight (inside a range literal a value copy took, or
/// a contract's `len()`) lands beside the program's own, and a guard reading
/// one and a check the other never meet.
fn share_preheader_reads(engine: &mut Engine, ahead: &[StmtId]) -> bool {
    let body = &*engine.body;
    let mut run = RunNumbering::default();
    let mut shares: Vec<(ExprId, u32, String)> = Vec::new();
    for &s in pure_let_run(body, ahead) {
        let StmtKind::Let {
            name,
            local_index,
            is_mut,
            type_id,
            value: Some(value),
            ..
        } = &body.stmts[s].kind
        else {
            unreachable!("the run holds only valued `let`s");
        };
        if !run.bind(*local_index) {
            break;
        }
        if *is_mut {
            continue;
        }
        let Some(key) = PureShape::of(body, *value, &mut |local| run.leaf(local))
            .filter(|key| key.size() <= MAX_RUN_SHAPE)
        else {
            continue;
        };
        match run.first.entry((key.clone(), *type_id)) {
            Entry::Occupied(first) => {
                let (first, first_name) = first.get();
                if let Some(e) = value.as_expr()
                    && !matches!(body.exprs[e].kind, ExprKind::Local { .. })
                {
                    shares.push((e, *first, first_name.clone()));
                }
            }
            Entry::Vacant(slot) => {
                slot.insert((*local_index, name.clone()));
            }
        }
        run.numbered.insert(*local_index, key);
    }
    let changed = !shares.is_empty();
    for (e, index, name) in shares {
        engine.replace_expr_kind(e, ExprKind::Local { index, name });
    }
    changed
}

/// The most nodes a value of [`share_preheader_reads`]'s run is numbered by. A
/// local stands for the whole tree it binds, so a chain of `let`s each reading
/// the one before twice doubles the tree at every step.
const MAX_RUN_SHAPE: usize = 64;

/// The run ahead of a loop, numbered: each run-bound local stands for the
/// value it binds.
#[derive(Default)]
struct RunNumbering {
    /// The value each immutable `let` of the run binds.
    numbered: IndexMap<u32, PureShape>,
    bound: IndexSet<u32>,
    /// The locals a value reads that the run does not bind.
    outside: IndexSet<u32>,
    first: IndexMap<(PureShape, TypeId), (u32, String)>,
}

impl RunNumbering {
    /// Record a `let` of `local`, or `false` where it rebinds a local the
    /// numbering already relies on.
    fn bind(&mut self, local: u32) -> bool {
        !self.outside.contains(&local) && self.bound.insert(local)
    }

    fn leaf(&mut self, local: u32) -> Option<PureShape> {
        match self.numbered.get(&local) {
            Some(value) => Some(value.clone()),
            None if self.bound.contains(&local) => None,
            None => {
                self.outside.insert(local);
                Some(PureShape::Local(local))
            }
        }
    }
}

/// Type of the source local a candidate reads, falling back to the field type
/// for a synthetic (not-yet-allocated) local index.
fn candidate_root_ty(engine: &Engine, local_index: u32, fallback: TypeId) -> TypeId {
    let locals = engine.locals();
    if (local_index as usize) < locals.len() {
        locals[local_index as usize].type_id
    } else {
        fallback
    }
}

/// Hoist a field read `s.f` blocked *only* by an opaque `&mut`-call clobber of
/// `s`'s pointee type — a may-alias the compiler cannot rule out (e.g.
/// `write_escaped_string(&mut buf, &s)` where a caller could pass `buf === s`).
/// Such a read is invariant on every clobber-free path, so it moves to the
/// pre-header and is reloaded after each clobbering statement: the common path
/// reads the pre-header local, a genuine alias still observes the fresh field.
fn hoist_reloadable_field_loads(
    engine: &mut Engine,
    loop_body: BlockId,
    ctx: &mut LicmCtx,
    outer_aliases: &[(u32, u32)],
    all_hoist_stmts: &mut Vec<StmtId>,
) {
    let modified_vars = modified_in(
        engine.body,
        loop_body,
        outer_aliases,
        &IndexSet::default(),
        ctx,
    );

    // A loop without a call has nothing to reload after.
    if modified_vars.call_sites.is_empty() {
        return;
    }

    let mut ref_bindings = collect_immutable_ref_bindings(engine.body, loop_body, ctx.type_table);
    ref_bindings
        .retain(|local, binding| binding.let_count == 1 && !modified_vars.fully.contains(local));

    let mut candidates = Vec::new();
    let mut seen = IndexSet::default();
    find_hoist_candidates(
        engine.body,
        NodeRef::Block(loop_body),
        &modified_vars,
        &ref_bindings,
        &mut candidates,
        &mut seen,
    );

    // Keep only candidates whose sole obstacle is a call that may write the
    // object, and whose hoist saves loads.
    candidates.retain(|c| {
        let root_ty = candidate_root_ty(engine, c.local_index, c.type_id);
        if modified_vars.field_written(ctx, engine.body, c.local_index, root_ty, c.field_index)
            || !modified_vars.call_writes_field(
                ctx,
                engine.body,
                c.local_index,
                root_ty,
                c.field_index,
            )
        {
            return false;
        }
        let Some(watch) = c.watch(engine, ctx) else {
            return false;
        };
        let mut readers = vec![c.local_index];
        readers.extend(
            ref_bindings
                .iter()
                .filter(|(_, binding)| binding.source_index == c.local_index)
                .map(|(&local, _)| local),
        );
        let gain = ReloadGain {
            ctx,
            body: engine.body,
            readers: &readers,
            field_index: c.field_index,
            clobbers: &Clobbers {
                watched: [watch].into_iter().collect(),
            },
        };
        gain.pays(loop_body)
    });

    if candidates.is_empty() {
        return;
    }

    // The calls that force a reload: each may write some candidate's field.
    let clobbers = Clobbers {
        watched: candidates
            .iter()
            .filter_map(|c| c.watch(engine, ctx))
            .collect(),
    };

    // Reads the gate must track: the source fields plus every immutable
    // ref-binding alias `replace_hoisted` also rewrites (`r.field` where `r`
    // aliases the source).
    let mut read_specs: Vec<(u32, u32)> = candidates
        .iter()
        .map(|c| (c.local_index, c.field_index))
        .collect();
    for (&ref_local, binding) in &ref_bindings {
        for c in &candidates {
            if binding.source_index == c.local_index {
                read_specs.push((ref_local, c.field_index));
            }
        }
    }
    if !reload_gate_ok(ctx, engine.body, loop_body, &read_specs, &clobbers) {
        return;
    }
    // A clobbering call that is the value-producing tail of a value-block would
    // have its (non-unit) value dropped by an appended reload — bail on those.
    if has_nonunit_clobber_value_tail(ctx, engine.body, NodeRef::Block(loop_body), &clobbers)
        || reload_skipped_by_jump(ctx, engine.body, loop_body, &clobbers)
    {
        return;
    }

    // Materialise the hoists (mutable, so reloads can rebind them).
    let mut specs = Vec::with_capacity(candidates.len());
    for candidate in &candidates {
        let local_type_id = candidate_root_ty(engine, candidate.local_index, candidate.type_id);
        let watch = candidate
            .watch(engine, ctx)
            .expect("a candidate's call clobber was found by its object key");
        let new_local_index = ctx.alloc_field_hoist(engine, candidate, /* is_mut */ true);
        let hoist_name = engine.local_name(new_local_index);

        let hoist_value = build_field_access(
            engine,
            candidate.local_index,
            &candidate.local_name,
            local_type_id,
            candidate.field_index,
            candidate.type_id,
        );
        let hoist_stmt = engine.alloc_stmt(
            StmtKind::Let {
                name: hoist_name.clone(),
                local_index: new_local_index,
                is_mut: true,
                type_id: candidate.type_id,
                value: Some(hoist_value.into()),
                skip_value_copy: true,
            },
            Span::new(0, 0, 0, 0),
        );
        all_hoist_stmts.push(hoist_stmt);
        specs.push(ReloadSpec {
            source_local: candidate.local_index,
            source_name: candidate.local_name.clone(),
            source_type: local_type_id,
            field_index: candidate.field_index,
            field_type: candidate.type_id,
            watch,
            hoist_local: new_local_index,
            hoist_name,
        });
    }

    // Replace genuine reads with the hoisted locals, *then* insert reloads (so
    // the reload's own `source.field` read is not itself rewritten to the local).
    let hoisted: Vec<HoistedField> = specs
        .iter()
        .map(|s| HoistedField {
            local_index: s.source_local,
            field_index: s.field_index,
            new_local_index: s.hoist_local,
            name: s.hoist_name.clone(),
        })
        .collect();
    replace_hoisted(
        engine,
        NodeRef::Block(loop_body),
        &hoisted,
        &ref_bindings,
        &HoistScope {
            ctx,
            loop_writes: &modified_vars,
        },
    );
    insert_reloads(ctx, engine, loop_body, &specs, &clobbers);
}

/// The least and the most loads the paths of one kind save; `None` when no
/// path is of that kind.
type Saved = Option<[i64; 2]>;

fn either(a: Saved, b: Saved) -> Saved {
    match (a, b) {
        (Some([al, am]), Some([bl, bm])) => Some([al.min(bl), am.max(bm)]),
        (one, None) | (None, one) => one,
    }
}

fn then_saves(a: Saved, b: Saved) -> Saved {
    Some([a?[0] + b?[0], a?[1] + b?[1]])
}

/// The paths through a statement or block that iterate again: those that fall
/// off its end, those a `continue` takes to the next iteration, and those a
/// `break` takes to the end of an enclosing block (by label) or inner loop
/// (`None`). A path leaving the loop runs once, so what it saves is not
/// counted.
#[derive(Clone, Default)]
struct IterationPaths {
    fall: Saved,
    next: Saved,
    broken: Vec<(Option<String>, [i64; 2])>,
}

impl IterationPaths {
    fn falling(saved: i64) -> Self {
        Self {
            fall: Some([saved, saved]),
            ..Self::default()
        }
    }

    /// These paths, each preceded by one saving `prefix`.
    fn after(self, prefix: [i64; 2]) -> Self {
        let prefix = Some(prefix);
        Self {
            fall: then_saves(prefix, self.fall),
            next: then_saves(prefix, self.next),
            broken: self
                .broken
                .into_iter()
                .filter_map(|(label, saved)| Some((label, then_saves(prefix, Some(saved))?)))
                .collect(),
        }
    }

    fn or(mut self, other: Self) -> Self {
        self.fall = either(self.fall, other.fall);
        self.next = either(self.next, other.next);
        self.broken.extend(other.broken);
        self
    }

    /// The paths that leave by a `break` to `label`, which land after it.
    fn landing(&mut self, label: Option<&str>) -> Saved {
        let mut landed = None;
        self.broken.retain(|(l, saved)| {
            let lands = l.as_deref() == label;
            if lands {
                landed = either(landed, Some(*saved));
            }
            !lands
        });
        landed
    }
}

/// What a reloadable hoist of one field saves in one iteration: each read it
/// serves from the local saves a load, and each reload after a clobbering
/// statement costs one. The hoist pays when no path through the body loses and
/// some path gains; a clobber run as often as the read only moves the load.
struct ReloadGain<'a> {
    ctx: &'a LicmCtx<'a>,
    body: &'a Body,
    /// The source local and every immutable ref binding of it, whose reads of
    /// the field the hoist also serves.
    readers: &'a [u32],
    field_index: u32,
    /// The candidate's object alone.
    clobbers: &'a Clobbers,
}

impl ReloadGain<'_> {
    /// Whether the hoist pays over the paths of one iteration of `loop_body`.
    /// A `break` to a label outside the loop leaves it, like a `return`.
    fn pays(&self, loop_body: BlockId) -> bool {
        let paths = self.of_block(loop_body, 0);
        either(paths.fall, paths.next).is_some_and(|[least, most]| least >= 0 && most > 0)
    }

    /// The paths through `block`, `depth` loops inside the loop body.
    fn of_block(&self, block: BlockId, depth: usize) -> IterationPaths {
        let mut paths = IterationPaths::falling(0);
        for &s in &self.body.blocks[block].stmts {
            let Some(so_far) = paths.fall.take() else {
                break;
            };
            paths = paths.or(self.of_stmt(s, depth).after(so_far));
        }
        paths
    }

    fn of_stmt(&self, s: StmtId, depth: usize) -> IterationPaths {
        match &self.body.stmts[s].kind {
            StmtKind::If {
                condition,
                then_block,
                else_block,
            } => {
                let own = condition
                    .as_expr()
                    .map_or(0, |e| self.flat(NodeRef::Expr(e)))
                    - self.reloads_after(NodeRef::Stmt(s));
                let then_paths = self.of_block(*then_block, depth);
                let else_paths =
                    else_block.map_or(IterationPaths::falling(0), |b| self.of_block(b, depth));
                then_paths.or(else_paths).after([own, own])
            }
            // An inner loop's iterations, counted once, end where it does.
            StmtKind::Loop { body: block } => {
                let mut inner = self.of_block(*block, depth + 1);
                let left = inner.landing(None);
                IterationPaths {
                    fall: either(either(inner.fall, inner.next), left),
                    next: None,
                    broken: inner.broken,
                }
            }
            StmtKind::LabeledBlock { label, block } => {
                let mut paths = self.of_block(*block, depth);
                let landed = paths.landing(Some(label));
                paths.fall = either(paths.fall, landed);
                paths
            }
            StmtKind::Continue => IterationPaths {
                next: Some([0, 0]),
                ..IterationPaths::default()
            },
            StmtKind::Return { .. } => IterationPaths::default(),
            StmtKind::Break { label, .. } => {
                let saved = self.flat(NodeRef::Stmt(s));
                if label.is_none() && depth == 0 {
                    return IterationPaths::default();
                }
                IterationPaths {
                    broken: vec![(label.clone(), [saved, saved])],
                    ..IterationPaths::default()
                }
            }
            StmtKind::Let { .. } | StmtKind::Expr(_) | StmtKind::LetDestructure { .. } => {
                IterationPaths::falling(self.flat(NodeRef::Stmt(s)))
            }
        }
    }

    /// Reads minus reloads under `node`, every branch inside it counted.
    fn flat(&self, node: NodeRef) -> i64 {
        let reads: usize = self
            .readers
            .iter()
            .map(|&r| {
                count_genuine_field_reads(
                    self.body,
                    node,
                    r,
                    self.field_index,
                    &self.ctx.hoist_locals,
                )
            })
            .sum();
        let mut reloads = 0;
        self.count_reload_sites(node, &mut reloads);
        reads as i64 - reloads
    }

    fn reloads_after(&self, stmt: NodeRef) -> i64 {
        i64::from(!node_clobbered(self.ctx, self.body, stmt, self.clobbers).is_empty())
    }

    /// The statements under `node`, itself included, that [`insert_reloads`]
    /// would reload after.
    fn count_reload_sites(&self, node: NodeRef, n: &mut i64) {
        if let NodeRef::Stmt(_) = node {
            *n += self.reloads_after(node);
        }
        self.body.for_each_child(node, |c| {
            if !matches!(c, NodeRef::Pat(_)) {
                self.count_reload_sites(c, n);
            }
        });
    }
}

/// A field whose writes the reload path watches for: the `field` of the `key`
/// object the local `root` holds.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Watch {
    key: TypeId,
    root: u32,
    field: u32,
}

/// The fields whose writes the reload path watches for.
struct Clobbers {
    watched: IndexSet<Watch>,
}

impl Clobbers {
    /// The watched fields the call at `e` may write; none for a non-call.
    fn written_by<'s>(
        &'s self,
        ctx: &'s LicmCtx,
        body: &'s Body,
        e: ExprId,
    ) -> impl Iterator<Item = Watch> + 's {
        let is_call = matches!(
            body.exprs[e].kind,
            ExprKind::Call { .. } | ExprKind::IndirectCall { .. }
        );
        self.watched
            .iter()
            .copied()
            .filter(move |&watch| is_call && ctx.call_writes_field(body, e, watch))
    }

    fn hits(&self, ctx: &LicmCtx, body: &Body, e: ExprId) -> IndexSet<Watch> {
        self.written_by(ctx, body, e).collect()
    }

    fn clobbers(&self, ctx: &LicmCtx, body: &Body, e: ExprId) -> bool {
        self.written_by(ctx, body, e).next().is_some()
    }
}

/// A field load hoisted with reload-after-clobber: the pre-header local
/// `hoist_local` serves `source.field`, and a `hoist_local = source.field`
/// reload is emitted after each clobbering statement.
struct ReloadSpec {
    source_local: u32,
    source_name: String,
    source_type: TypeId,
    field_index: u32,
    field_type: TypeId,
    watch: Watch,
    hoist_local: u32,
    hoist_name: String,
}

/// Build a fresh `source.field` field-access expression.
fn build_field_access(
    engine: &mut Engine,
    local_index: u32,
    local_name: &str,
    local_type_id: TypeId,
    field_index: u32,
    field_type_id: TypeId,
) -> ExprId {
    let local_expr = engine.alloc_expr(
        ExprKind::Local {
            index: local_index,
            name: local_name.to_string(),
        },
        local_type_id,
        Span::new(0, 0, 0, 0),
    );
    engine.alloc_expr(
        ExprKind::FieldAccess {
            expr: local_expr.into(),
            field_index,
        },
        field_type_id,
        Span::new(0, 0, 0, 0),
    )
}

/// Append a `hoist_local = source.field` reload after each statement that may
/// write the field's object, recursing into nested blocks first.
fn insert_reloads(
    ctx: &LicmCtx,
    engine: &mut Engine,
    block: BlockId,
    specs: &[ReloadSpec],
    clobbers: &Clobbers,
) {
    let stmts = engine.body.blocks[block].stmts.clone();
    for &s in &stmts {
        let mut child_blocks = Vec::new();
        collect_child_blocks(engine.body, NodeRef::Stmt(s), &mut child_blocks);
        for b in child_blocks {
            insert_reloads(ctx, engine, b, specs, clobbers);
        }
    }

    let mut new_stmts: Vec<StmtId> = Vec::with_capacity(stmts.len());
    let mut changed = false;
    for s in stmts {
        new_stmts.push(s);
        // Only the objects this statement may write can have gone stale, so
        // reload just their specs.
        let hit = node_clobbered(ctx, engine.body, NodeRef::Stmt(s), clobbers);
        if !hit.is_empty() {
            for spec in specs.iter().filter(|sp| hit.contains(&sp.watch)) {
                let value = build_field_access(
                    engine,
                    spec.source_local,
                    &spec.source_name,
                    spec.source_type,
                    spec.field_index,
                    spec.field_type,
                );
                let target = engine.alloc_expr(
                    ExprKind::Local {
                        index: spec.hoist_local,
                        name: spec.hoist_name.clone(),
                    },
                    spec.field_type,
                    Span::new(0, 0, 0, 0),
                );
                let assign = engine.alloc_expr(
                    ExprKind::Assign {
                        target,
                        value: value.into(),
                    },
                    TypeTable::UNIT,
                    Span::new(0, 0, 0, 0),
                );
                let reload =
                    engine.alloc_stmt(StmtKind::Expr(assign.into()), Span::new(0, 0, 0, 0));
                new_stmts.push(reload);
                changed = true;
            }
        }
    }
    if changed {
        engine.set_block_stmts(block, new_stmts);
    }
}

/// Collect the block ids nested directly inside a statement (through its
/// expression children), without descending into those blocks.
fn collect_child_blocks(body: &Body, node: NodeRef, out: &mut Vec<BlockId>) {
    body.for_each_child(node, |c| match c {
        NodeRef::Block(b) => out.push(b),
        NodeRef::Expr(_) | NodeRef::Stmt(_) => collect_child_blocks(body, c, out),
        NodeRef::Pat(_) => {}
    });
}

/// Whether a block under `node` yields a non-unit tail that [`insert_reloads`]
/// would append a reload after, displacing the value.
fn has_nonunit_clobber_value_tail(
    ctx: &LicmCtx,
    body: &Body,
    node: NodeRef,
    clobbers: &Clobbers,
) -> bool {
    if let NodeRef::Expr(_) = node {
        let mut hit = false;
        body.for_each_child(node, |c| {
            if hit {
                return;
            }
            if let NodeRef::Block(b) = c
                && let Some(&last) = body.blocks[b].stmts.last()
                && let StmtKind::Expr(Operand::Expr(e)) = &body.stmts[last].kind
                && body.exprs[*e].type_id != TypeTable::UNIT
                && node_contains_clobber(ctx, body, NodeRef::Stmt(last), clobbers)
            {
                hit = true;
            }
        });
        if hit {
            return true;
        }
    }
    let mut found = false;
    body.for_each_child(node, |c| {
        if !found && !matches!(c, NodeRef::Pat(_)) {
            found = has_nonunit_clobber_value_tail(ctx, body, c, clobbers);
        }
    });
    found
}

/// Whether a statement that may write a watched object can then jump past the
/// reload [`insert_reloads`] appends after it, to a point still inside the loop:
/// the statement is itself a `break` or `continue`, or holds one landing in a
/// block or a loop the loop body holds. Such a jump reaches a read of the
/// hoisted local with nothing reloaded on its way. A jump out of the loop, or a
/// `return`, leaves no read of it behind.
fn reload_skipped_by_jump(
    ctx: &LicmCtx,
    body: &Body,
    loop_body: BlockId,
    clobbers: &Clobbers,
) -> bool {
    let mut inner_labels = IndexSet::default();
    collect_block_labels(body, NodeRef::Block(loop_body), &mut inner_labels);
    clobber_then_jump(
        ctx,
        body,
        NodeRef::Block(loop_body),
        0,
        &inner_labels,
        clobbers,
    )
}

fn collect_block_labels(body: &Body, node: NodeRef, out: &mut IndexSet<String>) {
    match node {
        NodeRef::Stmt(s) => {
            if let StmtKind::LabeledBlock { label, .. } = &body.stmts[s].kind {
                out.insert(label.clone());
            }
        }
        NodeRef::Expr(e) => {
            if let ExprKind::LabeledBlock { label, .. } = &body.exprs[e].kind {
                out.insert(label.clone());
            }
        }
        NodeRef::Block(_) | NodeRef::Pat(_) => {}
    }
    body.for_each_child(node, |c| collect_block_labels(body, c, out));
}

/// The number of loops `node` opens: one for a `loop` statement.
fn loops_opened(body: &Body, node: NodeRef) -> usize {
    usize::from(is_loop(body, node))
}

/// [`reload_skipped_by_jump`] under `node`, `depth` loops inside the loop body.
fn clobber_then_jump(
    ctx: &LicmCtx,
    body: &Body,
    node: NodeRef,
    depth: usize,
    inner_labels: &IndexSet<String>,
    clobbers: &Clobbers,
) -> bool {
    if let NodeRef::Stmt(_) = node
        && node_contains_clobber(ctx, body, node, clobbers)
        && jumps_within_loop(body, node, depth, inner_labels)
    {
        return true;
    }
    let depth = depth + loops_opened(body, node);
    let mut found = false;
    body.for_each_child(node, |c| {
        if !found && !matches!(c, NodeRef::Pat(_)) {
            found = clobber_then_jump(ctx, body, c, depth, inner_labels, clobbers);
        }
    });
    found
}

/// Whether a `break` or `continue` under `node` lands inside the loop body:
/// every `continue` does, as does a `break` to a block the body holds or one
/// out of a loop nested in it.
fn jumps_within_loop(
    body: &Body,
    node: NodeRef,
    depth: usize,
    inner_labels: &IndexSet<String>,
) -> bool {
    if let NodeRef::Stmt(s) = node {
        match &body.stmts[s].kind {
            StmtKind::Continue => return true,
            StmtKind::Break {
                label: Some(label), ..
            } if inner_labels.contains(label) => {
                return true;
            }
            StmtKind::Break { label: None, .. } if depth > 0 => return true,
            StmtKind::Break { .. }
            | StmtKind::Return { .. }
            | StmtKind::Let { .. }
            | StmtKind::Expr(_)
            | StmtKind::If { .. }
            | StmtKind::Loop { .. }
            | StmtKind::LabeledBlock { .. }
            | StmtKind::LetDestructure { .. } => {}
        }
    }
    let depth = depth + loops_opened(body, node);
    let mut found = false;
    body.for_each_child(node, |c| {
        if !found && !matches!(c, NodeRef::Pat(_)) {
            found = jumps_within_loop(body, c, depth, inner_labels);
        }
    });
    found
}

/// The watched objects a statement's own expression tree may write, stopping
/// at nested blocks as [`node_contains_clobber`] does.
fn node_clobbered(
    ctx: &LicmCtx,
    body: &Body,
    node: NodeRef,
    clobbers: &Clobbers,
) -> IndexSet<Watch> {
    let mut hit = IndexSet::default();
    collect_clobbered(ctx, body, node, clobbers, &mut hit);
    hit
}

fn collect_clobbered(
    ctx: &LicmCtx,
    body: &Body,
    node: NodeRef,
    clobbers: &Clobbers,
    hit: &mut IndexSet<Watch>,
) {
    if let NodeRef::Expr(e) = node {
        hit.extend(clobbers.hits(ctx, body, e));
    }
    body.for_each_child(node, |c| {
        if !matches!(c, NodeRef::Pat(_) | NodeRef::Block(_)) {
            collect_clobbered(ctx, body, c, clobbers, hit);
        }
    });
}

/// Whether `node`'s own expression tree, stopping at nested blocks, holds a
/// clobbering call. A nested block reloads after its own statements.
fn node_contains_clobber(ctx: &LicmCtx, body: &Body, node: NodeRef, clobbers: &Clobbers) -> bool {
    if let NodeRef::Expr(e) = node
        && clobbers.clobbers(ctx, body, e)
    {
        return true;
    }
    let mut found = false;
    body.for_each_child(node, |c| {
        if !found && !matches!(c, NodeRef::Pat(_) | NodeRef::Block(_)) {
            found = node_contains_clobber(ctx, body, c, clobbers);
        }
    });
    found
}

/// True when `e` is directly `source.field` for one of the `(source, field)`
/// specs.
fn expr_is_spec_read(body: &Body, e: ExprId, specs: &[(u32, u32)]) -> bool {
    if let ExprKind::FieldAccess {
        expr: inner,
        field_index,
        ..
    } = &body.exprs[e].kind
        && let Some(ie) = inner.as_expr()
        && let ExprKind::Local { index, .. } = &body.exprs[ie].kind
    {
        specs
            .iter()
            .any(|&(src, fld)| src == *index && fld == *field_index)
    } else {
        false
    }
}

/// Soundness gate. A hoisted local goes stale the moment a clobber runs and
/// stays stale until the next reload, which `insert_reloads` emits *after* each
/// statement carrying a direct clobber. So the only unsound read is one
/// evaluated after a clobber but before that statement ends. This walks the
/// loop in evaluation order threading a `poison` flag (set at a clobbering call,
/// which happens after its own arguments; cleared after a direct-clobber
/// statement's reload) and rejects if a field read is reached while poisoned. A
/// read inside a clobbering call's arguments stays safe (evaluated first), so
/// e.g. `traverse(node.children[i], …)` remains hoistable.
fn reload_gate_ok(
    ctx: &LicmCtx,
    body: &Body,
    block: BlockId,
    specs: &[(u32, u32)],
    clobbers: &Clobbers,
) -> bool {
    !gate_eval_block(ctx, body, block, false, specs, clobbers).0
}

/// Sequence `block`'s statements, threading poison; a direct-clobber statement's
/// trailing reload clears poison for the rest. Returns
/// `(found_stale_read, poison_after_block)`.
fn gate_eval_block(
    ctx: &LicmCtx,
    body: &Body,
    block: BlockId,
    mut poison: bool,
    specs: &[(u32, u32)],
    clobbers: &Clobbers,
) -> (bool, bool) {
    for &s in &body.blocks[block].stmts {
        let (bad, p) = gate_eval_node(ctx, body, NodeRef::Stmt(s), poison, specs, clobbers);
        if bad {
            return (true, poison);
        }
        poison = if node_contains_clobber(ctx, body, NodeRef::Stmt(s), clobbers) {
            false
        } else {
            p
        };
    }
    (false, poison)
}

/// Evaluate a node's subtree in evaluation order (operand children before the
/// node's own operation; nested blocks via [`gate_eval_block`] so their trailing
/// reloads are modelled). Returns `(found_stale_read, poison_after)`.
fn gate_eval_node(
    ctx: &LicmCtx,
    body: &Body,
    node: NodeRef,
    mut poison: bool,
    specs: &[(u32, u32)],
    clobbers: &Clobbers,
) -> (bool, bool) {
    if let NodeRef::Block(b) = node {
        return gate_eval_block(ctx, body, b, poison, specs, clobbers);
    }
    let mut children = Vec::new();
    body.for_each_child(node, |c| {
        if !matches!(c, NodeRef::Pat(_)) {
            children.push(c);
        }
    });
    for c in children {
        let (bad, p) = gate_eval_node(ctx, body, c, poison, specs, clobbers);
        if bad {
            return (true, poison);
        }
        poison = p;
    }
    if let NodeRef::Expr(e) = node {
        if poison && expr_is_spec_read(body, e, specs) {
            return (true, poison);
        }
        if clobbers.clobbers(ctx, body, e) {
            poison = true;
        }
    }
    (false, poison)
}

/// Count field reads `source.field` under `node` that are *genuine* uses, i.e.
/// not the value of a reload assignment `$licm_x = source.field` a prior run
/// (or an earlier candidate) already inserted. Zero genuine reads means the
/// hoist already happened — skipping keeps the rule idempotent across the
/// optimizer's fixed-point iterations.
fn count_genuine_field_reads(
    body: &Body,
    node: NodeRef,
    source_local: u32,
    field_index: u32,
    hoist_locals: &IndexSet<u32>,
) -> usize {
    // Skip a reload `_licm = source.field`: its read is bookkeeping, not a use.
    if let NodeRef::Expr(e) = node
        && let ExprKind::Assign { target, .. } = &body.exprs[e].kind
        && let ExprKind::Local { index, .. } = &body.exprs[*target].kind
        && hoist_locals.contains(index)
    {
        return 0;
    }
    let mut n = 0;
    if let NodeRef::Expr(e) = node
        && let ExprKind::FieldAccess {
            expr: inner,
            field_index: fi,
            ..
        } = &body.exprs[e].kind
        && *fi == field_index
        && let Some(ie) = inner.as_expr()
        && let ExprKind::Local { index, .. } = &body.exprs[ie].kind
        && *index == source_local
    {
        n += 1;
    }
    body.for_each_child(node, |c| {
        if !matches!(c, NodeRef::Pat(_)) {
            n += count_genuine_field_reads(body, c, source_local, field_index, hoist_locals);
        }
    });
    n
}

// ---------------------------------------------------------------------------
// Modified-variable collection (special-cased walk)
// ---------------------------------------------------------------------------

/// What the loop at `loop_body` modifies, outside the `spared` blocks.
fn modified_in(
    body: &Body,
    loop_body: BlockId,
    outer_aliases: &[(u32, u32)],
    spared: &IndexSet<BlockId>,
    ctx: &LicmCtx,
) -> ModifiedVars {
    let mut modified = ModifiedVars {
        aliases: outer_aliases.to_vec(),
        spared: spared.clone(),
        ..ModifiedVars::default()
    };
    collect_modified_vars_in_block(body, loop_body, &mut modified, ctx.type_table);
    body.walk_nodes_under::<()>(NodeRef::Block(loop_body), |node| {
        match node {
            NodeRef::Block(b) if spared.contains(&b) => {
                return ControlFlow::Continue(false);
            }
            NodeRef::Expr(e) => {
                if let ExprKind::Call { func_id, args, .. } = &body.exprs[e].kind
                    && Some(*func_id) == ctx.is_moved
                {
                    let asked = args.iter().filter_map(|arg| operand_local(body, arg.expr));
                    let emptiable = asked.filter(|local| ctx.emptiable.contains(local));
                    modified.maybe_moved.extend(emptiable);
                }
            }
            NodeRef::Block(_) | NodeRef::Stmt(_) | NodeRef::Pat(_) => {}
        }
        ControlFlow::Continue(true)
    });
    modified
}

/// The blocks of `loop_body`, outside its nested loops, that every path leaves
/// the loop from: each ends in a statement that never falls through, and no
/// jump in it lands back inside the loop.
fn exit_blocks(body: &Body, loop_body: BlockId, type_table: &TypeTable) -> IndexSet<BlockId> {
    let mut loop_labels = IndexSet::default();
    collect_block_labels(body, NodeRef::Block(loop_body), &mut loop_labels);
    let mut exits = IndexSet::default();
    body.for_each_child(NodeRef::Block(loop_body), |c| {
        collect_exit_blocks(body, c, &loop_labels, type_table, &mut exits);
    });
    exits
}

fn collect_exit_blocks(
    body: &Body,
    node: NodeRef,
    loop_labels: &IndexSet<String>,
    type_table: &TypeTable,
    exits: &mut IndexSet<BlockId>,
) {
    if matches!(node, NodeRef::Pat(_)) || is_loop(body, node) {
        return;
    }
    if let NodeRef::Block(b) = node
        && leaves_loop(body, b, loop_labels, type_table)
    {
        exits.insert(b);
        return;
    }
    body.for_each_child(node, |c| {
        collect_exit_blocks(body, c, loop_labels, type_table, exits);
    });
}

/// Whether every path through `block`, which no nested loop holds, leaves the
/// loop whose body holds the `loop_labels`.
fn leaves_loop(
    body: &Body,
    block: BlockId,
    loop_labels: &IndexSet<String>,
    type_table: &TypeTable,
) -> bool {
    let mut own_labels = IndexSet::default();
    collect_block_labels(body, NodeRef::Block(block), &mut own_labels);
    let outside: IndexSet<String> = loop_labels.difference(&own_labels).cloned().collect();
    body.blocks[block]
        .stmts
        .last()
        .is_some_and(|&last| stmt_diverges(body, last, type_table))
        && !jumps_within_loop(body, NodeRef::Block(block), 0, &outside)
}

fn collect_modified_vars_in_block(
    body: &Body,
    block: BlockId,
    modified: &mut ModifiedVars,
    type_table: &TypeTable,
) {
    if modified.spared.contains(&block) {
        return;
    }
    for s in &body.blocks[block].stmts {
        collect_modified_vars_in_stmt(body, *s, modified, type_table);
    }
}

/// Walk through reference wrappers and tail-return blocks to find the source
/// local a let-binding aliases. Alias-precision-only: missing an alias is a
/// soundness bug, extra aliases are at worst a missed optimisation.
fn extract_alias_source(body: &Body, e: ExprId) -> Option<u32> {
    match &body.exprs[e].kind {
        ExprKind::Local { index, .. } => Some(*index),
        ExprKind::Unary {
            op: NirUnaryOp::Ref | NirUnaryOp::MutRef,
            expr: inner,
        } => inner
            .as_expr()
            .and_then(|ie| extract_alias_source(body, ie)),
        ExprKind::LabeledBlock { .. } => body
            .block_yield(e)
            .and_then(Operand::as_expr)
            .and_then(|inner| extract_alias_source(body, inner)),
        _ => None,
    }
}

/// Check if a type is a GC heap type whose fields can be mutated by a callee.
fn is_gc_heap_type(type_id: TypeId, type_table: &TypeTable) -> bool {
    match type_table.get(type_id) {
        ResolvedType::Struct { .. } | ResolvedType::Tuple(_) => true,
        ResolvedType::Variant { type_args, .. } => !type_args.is_empty(),
        ResolvedType::Ref(inner) | ResolvedType::MutRef(inner) => {
            type_table.cell_payload(type_id).is_some() || is_gc_heap_type(*inner, type_table)
        }
        _ => false,
    }
}

fn mark_local_as_fully_modified_operand(body: &Body, op: Operand, modified: &mut ModifiedVars) {
    if let Some(e) = op.as_expr() {
        mark_local_as_fully_modified(body, e, modified);
    }
}

/// Mark a local as fully modified, traversing through unary ops and nested
/// field accesses to the root.
fn mark_local_as_fully_modified(body: &Body, e: ExprId, modified: &mut ModifiedVars) {
    match &body.exprs[e].kind {
        ExprKind::Local { index, .. } => {
            modified.insert_full(*index);
        }
        ExprKind::FieldAccess { expr: inner, .. } | ExprKind::Unary { expr: inner, .. } => {
            mark_local_as_fully_modified_operand(body, *inner, modified);
        }
        _ => {}
    }
}

/// A chain of field accesses bottoming out at a `Local` (`a`, `a.b`, `a.b.c`),
/// with no `Index`, deref, or call.
fn is_pure_field_chain(body: &Body, e: ExprId) -> bool {
    match &body.exprs[e].kind {
        ExprKind::Local { .. } => true,
        // A promoted `Operand::Value` receiver is not a pure local-read chain.
        ExprKind::FieldAccess { expr: inner, .. } => inner
            .as_expr()
            .is_some_and(|e| is_pure_field_chain(body, e)),
        _ => false,
    }
}

fn record_field_write(
    body: &Body,
    target: ExprId,
    modified: &mut ModifiedVars,
    type_table: &TypeTable,
) {
    if let ExprKind::FieldAccess {
        expr: inner,
        field_index,
        ..
    } = &body.exprs[target].kind
        // A write place's receiver is never a promoted `Operand::Value`.
        && let Some(inner_e) = inner.as_expr()
    {
        let pointee = type_table.peel_spelled_refs(body.exprs[inner_e].type_id);
        let receiver = if let ExprKind::Local { index, .. } = &body.exprs[inner_e].kind {
            Some(*index)
        } else {
            None
        };
        modified
            .field_writes
            .insert(pointee, *field_index, receiver);
    }
}

/// Mark what is modified by an assignment target.
fn mark_assignment_target_as_modified(
    body: &Body,
    e: ExprId,
    modified: &mut ModifiedVars,
    type_table: &TypeTable,
) {
    match &body.exprs[e].kind {
        ExprKind::Local { index, .. } => {
            modified.insert_full(*index);
        }
        ExprKind::FieldAccess {
            expr: inner,
            field_index,
            ..
        } => {
            let inner = *inner;
            let field_index = *field_index;
            record_field_write(body, e, modified, type_table);
            if let Some(inner_e) = inner.as_expr()
                && let ExprKind::Local { index, .. } = &body.exprs[inner_e].kind
            {
                modified.insert_field(*index, field_index);
            } else if inner
                .as_expr()
                .is_some_and(|ie| is_pure_field_chain(body, ie))
            {
                // `a.b.c = x` mutates `*a.b`, not a field of the root `a`.
            } else {
                // A promoted-value receiver (or other shape) falls back to the
                // conservative whole-local invalidation.
                mark_local_as_fully_modified_operand(body, inner, modified);
            }
        }
        ExprKind::Unary { expr: inner, .. } => {
            mark_local_as_fully_modified_operand(body, *inner, modified);
        }
        _ => {}
    }
}

fn collect_modified_vars_in_stmt(
    body: &Body,
    s: StmtId,
    modified: &mut ModifiedVars,
    type_table: &TypeTable,
) {
    match &body.stmts[s].kind {
        StmtKind::Let {
            local_index, value, ..
        } => {
            let local_index = *local_index;
            let value = *value;
            // An alias-shaped `let` (a GC reference copy) rebinds only the
            // local slot: record it as `rebound` plus an alias edge, so the
            // source's fields stay hoistable while anything rooted at the
            // rebound local (or written through it) is still blocked. Any
            // other `let` fully modifies the bound local.
            if let Some(ve) = value.and_then(Operand::as_expr)
                && let Some(src_idx) = extract_alias_source(body, ve)
                && is_gc_heap_type(body.exprs[ve].type_id, type_table)
            {
                modified.insert_rebound(local_index);
                modified.add_alias(local_index, src_idx);
            } else {
                modified.insert_full(local_index);
            }
            if let Some(value) = value {
                collect_modified_vars_in_operand(body, value, modified, type_table);
            }
        }
        StmtKind::Expr(expr) => {
            collect_modified_vars_in_operand(body, *expr, modified, type_table);
        }
        StmtKind::Return { value } => {
            if let Some(v) = value {
                collect_modified_vars_in_operand(body, *v, modified, type_table);
            }
        }
        StmtKind::If {
            condition,
            then_block,
            else_block,
        } => {
            let condition = *condition;
            let then_block = *then_block;
            let else_block = *else_block;
            collect_modified_vars_in_operand(body, condition, modified, type_table);
            collect_modified_vars_in_block(body, then_block, modified, type_table);
            if let Some(eb) = else_block {
                collect_modified_vars_in_block(body, eb, modified, type_table);
            }
        }
        StmtKind::Loop { body: lb } => {
            collect_modified_vars_in_block(body, *lb, modified, type_table);
        }
        StmtKind::LabeledBlock { block, .. } => {
            collect_modified_vars_in_block(body, *block, modified, type_table);
        }
        StmtKind::Break { value, .. } => {
            if let Some(v) = value {
                collect_modified_vars_in_operand(body, *v, modified, type_table);
            }
        }
        StmtKind::Continue => {}
        StmtKind::LetDestructure { pattern, value, .. } => {
            let pattern = *pattern;
            let value = *value;
            collect_pattern_bindings(body, pattern, modified);
            collect_modified_vars_in_operand(body, value, modified, type_table);
        }
    }
}

/// Collect all local variable indices bound by a pattern.
fn collect_pattern_bindings(body: &Body, pat: PatId, modified: &mut ModifiedVars) {
    match &body.pats[pat].kind {
        PatKind::Binding { local_index, .. } => {
            modified.insert_full(*local_index);
        }
        PatKind::Variant { bindings, .. } => {
            let bindings = bindings.clone();
            for b in bindings {
                collect_pattern_bindings(body, b, modified);
            }
        }
        PatKind::Tuple(patterns, _) => {
            let patterns = patterns.clone();
            for p in patterns {
                collect_pattern_bindings(body, p, modified);
            }
        }
        PatKind::Struct { fields, .. } => {
            let fields: Vec<_> = fields.iter().map(|f| f.pattern).collect();
            for p in fields {
                collect_pattern_bindings(body, p, modified);
            }
        }
        PatKind::Or(alternatives) => {
            let alternatives = alternatives.clone();
            for p in alternatives {
                collect_pattern_bindings(body, p, modified);
            }
        }
        PatKind::Wildcard
        | PatKind::Literal(_)
        | PatKind::Enum { .. }
        | PatKind::ConstantValue { .. }
        | PatKind::Range { .. } => {}
    }
}

fn collect_modified_vars_in_operand(
    body: &Body,
    op: Operand,
    modified: &mut ModifiedVars,
    type_table: &TypeTable,
) {
    if let Some(e) = op.as_expr() {
        collect_modified_vars_in_expr(body, e, modified, type_table);
    }
}

fn collect_modified_vars_in_expr(
    body: &Body,
    e: ExprId,
    modified: &mut ModifiedVars,
    type_table: &TypeTable,
) {
    match &body.exprs[e].kind {
        ExprKind::Assign { target, value } => {
            let target = *target;
            let value = *value;
            mark_assignment_target_as_modified(body, target, modified, type_table);
            collect_modified_vars_in_expr(body, target, modified, type_table);
            collect_modified_vars_in_operand(body, value, modified, type_table);
        }
        ExprKind::Binary { left, right, .. } => {
            let left = *left;
            let right = *right;
            collect_modified_vars_in_operand(body, left, modified, type_table);
            collect_modified_vars_in_operand(body, right, modified, type_table);
        }
        ExprKind::Unary { op, expr: inner } => {
            let inner = *inner;
            if let Some(ie) = inner.as_expr()
                && matches!(op, NirUnaryOp::MutRef)
                && matches!(body.exprs[ie].kind, ExprKind::Local { .. })
            {
                mark_local_as_fully_modified(body, ie, modified);
            }
            collect_modified_vars_in_operand(body, inner, modified, type_table);
        }
        ExprKind::Cast { expr: inner, .. } => {
            collect_modified_vars_in_operand(body, *inner, modified, type_table);
        }
        // A call's writes through an argument are asked field by field
        // (`call_writes_field`), so the call leaves the argument unmarked here,
        // a `&mut local` included where the reference is the local's handle
        // rather than a cell the call could replace the value in.
        ExprKind::Call { args, .. } => {
            modified.call_sites.push(e);
            let arg_ids: Vec<ExprId> = args.iter().filter_map(|a| a.expr.as_expr()).collect();
            for a in arg_ids {
                if let ExprKind::Unary {
                    op: NirUnaryOp::MutRef,
                    expr: inner,
                } = &body.exprs[a].kind
                    && inner
                        .as_expr()
                        .is_some_and(|ie| matches!(body.exprs[ie].kind, ExprKind::Local { .. }))
                    && type_table.cell_payload(body.exprs[a].type_id).is_none()
                {
                    continue;
                }
                collect_modified_vars_in_expr(body, a, modified, type_table);
            }
        }
        // A closure's captures ride the callee, the heap summary's parameter 0.
        ExprKind::IndirectCall { callee, args, .. } => {
            modified.call_sites.push(e);
            let operands: Vec<Operand> = std::iter::once(*callee).chain(args.clone()).collect();
            for a in operands {
                collect_modified_vars_in_operand(body, a, modified, type_table);
            }
        }
        ExprKind::CmRawCall { args, .. } => {
            let arg_ids = args.clone();
            for a in arg_ids {
                collect_modified_vars_in_operand(body, a, modified, type_table);
            }
        }
        ExprKind::FieldAccess { expr: inner, .. } => {
            collect_modified_vars_in_operand(body, *inner, modified, type_table);
        }
        ExprKind::Index { expr: inner, index } => {
            let inner = *inner;
            let index = *index;
            collect_modified_vars_in_operand(body, inner, modified, type_table);
            collect_modified_vars_in_operand(body, index, modified, type_table);
        }
        ExprKind::If {
            condition,
            then_branch,
            else_branch,
        } => {
            let condition = *condition;
            let then_branch = *then_branch;
            let else_branch = *else_branch;
            collect_modified_vars_in_operand(body, condition, modified, type_table);
            collect_modified_vars_in_block(body, then_branch, modified, type_table);
            if let Some(eb) = else_branch {
                collect_modified_vars_in_block(body, eb, modified, type_table);
            }
        }
        ExprKind::StructLiteral { fields, .. } => {
            let vals: Vec<ExprId> = fields.iter().filter_map(|f| f.value.as_expr()).collect();
            for v in vals {
                collect_modified_vars_in_expr(body, v, modified, type_table);
            }
        }
        ExprKind::TupleLiteral { elements } | ExprKind::ArrayLiteral { elements } => {
            let elements = elements.clone();
            for el in elements {
                collect_modified_vars_in_operand(body, el, modified, type_table);
            }
        }
        ExprKind::ClosureToCanonical { functor, .. } => {
            collect_modified_vars_in_operand(body, *functor, modified, type_table);
        }
        ExprKind::VariantConstruct { payload, .. } => {
            collect_modified_vars_in_operand(body, *payload, modified, type_table);
        }
        ExprKind::LabeledBlock { block, .. } => {
            collect_modified_vars_in_block(body, *block, modified, type_table);
        }
        ExprKind::GlobalVarSet { value, .. } => {
            collect_modified_vars_in_operand(body, *value, modified, type_table);
        }
        ExprKind::VariantTag { expr } | ExprKind::VariantTest { expr, .. } => {
            collect_modified_vars_in_operand(body, *expr, modified, type_table);
        }
        ExprKind::VariantPayload { expr, .. } => {
            collect_modified_vars_in_operand(body, *expr, modified, type_table);
        }
        ExprKind::Switch {
            scrutinee,
            arms,
            default,
            ..
        } => {
            let scrutinee = *scrutinee;
            let arms = arms.clone();
            let default = *default;
            collect_modified_vars_in_operand(body, scrutinee, modified, type_table);
            for arm in arms {
                collect_modified_vars_in_block(body, arm, modified, type_table);
            }
            collect_modified_vars_in_block(body, default, modified, type_table);
        }
        ExprKind::PackedArray(_)
        | ExprKind::Dead
        | ExprKind::Local { .. }
        | ExprKind::GlobalVarGet { .. }
        | ExprKind::EnumConstruct { .. } => {}
        ExprKind::Match { expr, arms } => {
            let expr = *expr;
            let arm_data: Vec<(PatId, Option<ExprId>, Option<ExprId>)> = arms
                .iter()
                .map(|a| {
                    (
                        a.pattern,
                        a.guard.and_then(Operand::as_expr),
                        a.body.as_expr(),
                    )
                })
                .collect();
            collect_modified_vars_in_operand(body, expr, modified, type_table);
            for (pattern, guard, body_expr) in arm_data {
                collect_pattern_bindings(body, pattern, modified);
                if let Some(g) = guard {
                    collect_modified_vars_in_expr(body, g, modified, type_table);
                }
                if let Some(be) = body_expr {
                    collect_modified_vars_in_expr(body, be, modified, type_table);
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Immutable-reference binding collection
// ---------------------------------------------------------------------------

/// An in-loop binding a field read sees through to its source: the immutable
/// reference `let ref_var: &T = &source_var`, or the GC alias
/// `let ref_var = source_var`, which a hoist out of a nested loop leaves behind.
/// Valid for look-through only when `ref_var` provably holds `&source_var` at
/// every in-loop use: bound by exactly one in-loop `let` (`let_count == 1`;
/// any second binding could retarget it) and never reassigned or
/// `&mut`-escaped (checked against `ModifiedVars::fully` by the caller).
#[derive(Debug, Clone)]
struct LicmRefBinding {
    source_index: u32,
    source_name: String,
    /// Total in-loop `let` statements binding this local (ref-shaped or not).
    let_count: u32,
}

fn collect_immutable_ref_bindings(
    body: &Body,
    block: BlockId,
    type_table: &TypeTable,
) -> IndexMap<u32, LicmRefBinding> {
    let mut bindings = IndexMap::default();
    let mut let_counts: IndexMap<u32, u32> = IndexMap::default();
    collect_licm_ref_bindings(
        body,
        NodeRef::Block(block),
        type_table,
        &mut bindings,
        &mut let_counts,
    );
    for (local, binding) in &mut bindings {
        binding.let_count = let_counts[local];
    }
    bindings
}

fn collect_licm_ref_bindings(
    body: &Body,
    node: NodeRef,
    type_table: &TypeTable,
    bindings: &mut IndexMap<u32, LicmRefBinding>,
    let_counts: &mut IndexMap<u32, u32>,
) {
    // `let x: &T = &y` (immutable ref to a local) and the GC alias `let x = y`
    // record `x -> y`; every `let` counts toward its local's binding total.
    if let NodeRef::Stmt(s) = node
        && let StmtKind::Let {
            local_index,
            value,
            type_id,
            ..
        } = &body.stmts[s].kind
    {
        *let_counts.entry(*local_index).or_insert(0) += 1;
        let source = value
            .and_then(Operand::as_expr)
            .and_then(|ve| match &body.exprs[ve].kind {
                ExprKind::Unary {
                    op: NirUnaryOp::Ref,
                    expr: source,
                } if matches!(type_table.get(*type_id), ResolvedType::Ref(_)) => source.as_expr(),
                ExprKind::Local { .. } if is_gc_heap_type(*type_id, type_table) => Some(ve),
                _ => None,
            });
        if let Some(se) = source
            && let ExprKind::Local {
                index: source_idx,
                name: source_name,
            } = &body.exprs[se].kind
        {
            bindings.insert(
                *local_index,
                LicmRefBinding {
                    source_index: *source_idx,
                    source_name: source_name.clone(),
                    let_count: 0,
                },
            );
        }
    }
    body.for_each_child(node, |c| {
        if !matches!(c, NodeRef::Pat(_)) {
            collect_licm_ref_bindings(body, c, type_table, bindings, let_counts);
        }
    });
}

// ---------------------------------------------------------------------------
// Hoist-candidate detection
// ---------------------------------------------------------------------------

/// A hoistable `local.field` access found in the loop body.
#[derive(Debug)]
struct HoistCandidate {
    local_index: u32,
    local_name: String,
    /// The type the field is read off.
    object_type: TypeId,
    field_index: u32,
    type_id: TypeId,
}

impl HoistCandidate {
    /// The field the candidate reads, as the reload path watches for writes to
    /// it; none where the root is no heap object.
    fn watch(&self, engine: &Engine, ctx: &LicmCtx) -> Option<Watch> {
        let root_ty = candidate_root_ty(engine, self.local_index, self.type_id);
        Some(Watch {
            key: ctx.type_table.heap_object_key(root_ty)?,
            root: self.local_index,
            field: self.field_index,
        })
    }
}

/// A hoist performed in step 4: the (source local, field) pair now served by
/// the pre-header local `new_local_index`, whose allocated `name` every
/// rewritten read reuses.
#[derive(Clone)]
struct HoistedField {
    local_index: u32,
    field_index: u32,
    new_local_index: u32,
    name: String,
}

fn find_hoist_candidates(
    body: &Body,
    node: NodeRef,
    modified_vars: &ModifiedVars,
    ref_bindings: &IndexMap<u32, LicmRefBinding>,
    candidates: &mut Vec<HoistCandidate>,
    seen: &mut IndexSet<(u32, u32)>,
) {
    if let NodeRef::Block(b) = node
        && modified_vars.spared.contains(&b)
    {
        return;
    }
    // The key pattern: field access on a loop-invariant local.
    if let NodeRef::Expr(e) = node
        && let ExprKind::FieldAccess {
            expr: inner,
            field_index,
        } = &body.exprs[e].kind
        && let Some(inner_e) = inner.as_expr()
        && let ExprKind::Local { index, name } = &body.exprs[inner_e].kind
    {
        let field_index = *field_index;
        // Case 1: direct access on a loop-invariant local.
        if modified_vars.is_field_hoistable(*index, field_index) {
            if seen.insert((*index, field_index)) {
                candidates.push(HoistCandidate {
                    local_index: *index,
                    local_name: name.clone(),
                    object_type: body.exprs[inner_e].type_id,
                    field_index,
                    type_id: body.exprs[e].type_id,
                });
            }
        }
        // Case 2: access through an immutable reference or a GC alias to a
        // loop-invariant local.
        else if let Some(ref_binding) = ref_bindings.get(index)
            && modified_vars.is_field_hoistable(ref_binding.source_index, field_index)
            && seen.insert((ref_binding.source_index, field_index))
        {
            candidates.push(HoistCandidate {
                local_index: ref_binding.source_index,
                local_name: ref_binding.source_name.clone(),
                object_type: body.exprs[inner_e].type_id,
                field_index,
                type_id: body.exprs[e].type_id,
            });
        }
    }
    body.for_each_child(node, |c| {
        if !matches!(c, NodeRef::Pat(_)) {
            find_hoist_candidates(body, c, modified_vars, ref_bindings, candidates, seen);
        }
    });
}

// ---------------------------------------------------------------------------
// Loop-invariant pure-arithmetic hoisting
// ---------------------------------------------------------------------------

/// Whether `e`'s shape fits the hoistable-arithmetic grammar: a tree of pure,
/// total ops over `Local` leaves, every cast among them. A promoted
/// (`Operand::Value`) leaf has no skeleton expr and is treated as hoistable.
fn is_hoistable_arith_shape(body: &Body, e: ExprId) -> bool {
    match &body.exprs[e].kind {
        ExprKind::Local { .. } => true,
        ExprKind::Binary { left, op, right } => {
            is_hoistable_binop(*op)
                && left
                    .as_expr()
                    .is_none_or(|e| is_hoistable_arith_shape(body, e))
                && right
                    .as_expr()
                    .is_none_or(|e| is_hoistable_arith_shape(body, e))
        }
        ExprKind::Unary { op, expr } => {
            is_hoistable_unop(*op)
                && expr
                    .as_expr()
                    .is_none_or(|e| is_hoistable_arith_shape(body, e))
        }
        ExprKind::Cast { expr, .. } => expr
            .as_expr()
            .is_none_or(|e| is_hoistable_arith_shape(body, e)),
        _ => false,
    }
}

/// Collect every `Local` leaf of a hoistable-arithmetic tree.
fn collect_arith_local_leaves(body: &Body, e: ExprId, out: &mut Vec<(ExprId, u32)>) {
    match &body.exprs[e].kind {
        ExprKind::Local { index, .. } => out.push((e, *index)),
        ExprKind::Binary { left, right, .. } => {
            if let Some(le) = left.as_expr() {
                collect_arith_local_leaves(body, le, out);
            }
            if let Some(re) = right.as_expr() {
                collect_arith_local_leaves(body, re, out);
            }
        }
        ExprKind::Unary { expr, .. } | ExprKind::Cast { expr, .. } => {
            if let Some(ie) = expr.as_expr() {
                collect_arith_local_leaves(body, ie, out);
            }
        }
        _ => {}
    }
}

/// A structural identity key for a hoistable-arith tree: kind / op / leaf-local
/// / promoted-operand-value, with commutative operands sorted so `a + b` and
/// `b + a` agree (matching the pool's hash-cons). Once a tree's `Local`
/// leaves are all loop-invariant, two trees with the same key denote the same
/// value, which is what the hoist dedups on.
///
/// Ops are stored as their discriminants (the enums are fieldless, so `as u8`
/// is exact identity), which lets the key derive `Ord` for the commutative
/// operand sort without an `Ord` on the op enums.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum ArithKey {
    Local(u32),
    /// A promoted operand is a frozen value: equal ids denote equal values.
    Value(u32),
    Constant(ConstIdentity),
    /// Any other shape is not part of a hoistable-arith tree; key it by expr
    /// id so it never spuriously dedups with another node.
    Opaque(u32),
    Unary(u8, Box<ArithKey>),
    Binary(u8, Box<ArithKey>, Box<ArithKey>),
    /// A cast by its target: `x as i32 as i64` and `x as u32 as i64` differ
    /// only there.
    Cast(TypeId, Box<ArithKey>),
}

fn arith_structural_key(body: &Body, types: &TypeTable, e: ExprId) -> ArithKey {
    match &body.exprs[e].kind {
        ExprKind::Binary { left, op, right } => {
            let mut l = arith_operand_key(body, types, *left);
            let mut r = arith_operand_key(body, types, *right);
            // Commutative ops: order-independent so `a+b` ≡ `b+a`.
            if matches!(
                op,
                NirBinaryOp::Add
                    | NirBinaryOp::Mul
                    | NirBinaryOp::BitAnd
                    | NirBinaryOp::BitOr
                    | NirBinaryOp::BitXor
            ) && r < l
            {
                std::mem::swap(&mut l, &mut r);
            }
            ArithKey::Binary(*op as u8, Box::new(l), Box::new(r))
        }
        ExprKind::Unary { op, expr } => {
            ArithKey::Unary(*op as u8, Box::new(arith_operand_key(body, types, *expr)))
        }
        ExprKind::Cast { expr, target_type } => ArithKey::Cast(
            *target_type,
            Box::new(arith_operand_key(body, types, *expr)),
        ),
        ExprKind::Local { index, .. } => ArithKey::Local(*index),
        ExprKind::Assign { .. }
        | ExprKind::Call { .. }
        | ExprKind::CmRawCall { .. }
        | ExprKind::IndirectCall { .. }
        | ExprKind::ClosureToCanonical { .. }
        | ExprKind::FieldAccess { .. }
        | ExprKind::Index { .. }
        | ExprKind::If { .. }
        | ExprKind::Match { .. }
        | ExprKind::Switch { .. }
        | ExprKind::LabeledBlock { .. }
        | ExprKind::StructLiteral { .. }
        | ExprKind::TupleLiteral { .. }
        | ExprKind::ArrayLiteral { .. }
        | ExprKind::VariantConstruct { .. }
        | ExprKind::VariantTag { .. }
        | ExprKind::VariantTest { .. }
        | ExprKind::VariantPayload { .. }
        | ExprKind::EnumConstruct { .. }
        | ExprKind::GlobalVarGet { .. }
        | ExprKind::GlobalVarSet { .. }
        | ExprKind::PackedArray(_)
        | ExprKind::Dead => ArithKey::Opaque(e.index() as u32),
    }
}

fn arith_operand_key(body: &Body, types: &TypeTable, op: Operand) -> ArithKey {
    match op {
        Operand::Expr(e) => arith_structural_key(body, types, e),
        Operand::Value(v) => body
            .values
            .constant_identity(v)
            .map_or(ArithKey::Value(v.index()), ArithKey::Constant),
    }
}

/// Inputs shared by the arithmetic-hoist candidate walk.
struct ArithHoist<'a> {
    /// Locals bound by hoist `let`s whose statements are not in the tree
    /// yet (the caller prepends them after `licm_loop` returns): no entry
    /// value, but read-only pre-header temps are stable by construction.
    pending_hoist_locals: &'a IndexSet<u32>,
    /// Address-taken locals — writes through references are not modelled, so
    /// their use-site values cannot be trusted as loop-invariant.
    address_taken: &'a IndexSet<u32>,
    /// Loop-modified locals — a leaf is invariant iff none of its aliases are
    /// here.
    modified: &'a ModifiedVars,
    types: &'a TypeTable,
}

impl ArithHoist<'_> {
    /// Whether `e` is a compound arithmetic expression that may move to
    /// the pre-header, returning its structural key for dedup. Each `Local`
    /// leaf's use-site value must equal the pre-header entry value, so the
    /// hoisted clone computes what every occurrence reads — cross-iteration
    /// invariance alone would wrongly admit `loop { x = 5; … x + n … }`.
    fn candidate(&self, body: &Body, e: ExprId) -> Option<ArithKey> {
        let compound = matches!(
            &body.exprs[e].kind,
            ExprKind::Binary { .. } | ExprKind::Unary { .. } | ExprKind::Cast { .. }
        );
        if !compound || !is_hoistable_arith_shape(body, e) {
            return None;
        }
        let mut leaves: Vec<(ExprId, u32)> = Vec::new();
        collect_arith_local_leaves(body, e, &mut leaves);
        // A constant-only tree is left for constant folding.
        if leaves.is_empty() {
            return None;
        }
        for (_leaf, idx) in leaves {
            if self.pending_hoist_locals.contains(&idx) {
                continue;
            }
            if self.address_taken.contains(&idx) {
                return None;
            }
            // The leaf must be loop-invariant.
            if self.modified.local_modified(idx) {
                return None;
            }
        }
        // With every `Local` leaf invariant, the structural key is exact
        // value-identity for the dedup.
        Some(arith_structural_key(body, self.types, e))
    }

    /// Collect the maximal hoistable arithmetic subexpressions under `node`,
    /// paired with their structural keys. "Maximal" means a hoistable expression
    /// whose parent is not itself hoistable, so each whole tree is hoisted
    /// once. Nested loops are skipped — the recursive `licm_loop` call
    /// hoists each nested loop's own invariants into that loop's pre-header.
    fn collect(&self, body: &Body, node: NodeRef, out: &mut Vec<(ExprId, ArithKey)>) {
        if let NodeRef::Stmt(s) = node
            && matches!(body.stmts[s].kind, StmtKind::Loop { .. })
        {
            return;
        }
        if let NodeRef::Expr(e) = node
            && let Some(key) = self.candidate(body, e)
        {
            out.push((e, key));
            return; // maximal: do not recurse into a hoisted tree's children.
        }
        body.for_each_child(node, |c| {
            if !matches!(c, NodeRef::Pat(_)) {
                self.collect(body, c, out);
            }
        });
    }
}

/// Hoist maximal pre-header-stable pure-arithmetic subexpressions out of
/// `loop_body`, one temp per distinct `ValueId` (so copies share: `let t =
/// x; … t + y … x + y …`). The `let`s are appended to `all_hoist_stmts`,
/// which the caller prepends before the loop.
fn hoist_invariant_arith(
    engine: &mut Engine,
    loop_body: BlockId,
    modified: &ModifiedVars,
    all_hoist_stmts: &mut Vec<StmtId>,
    ctx: &mut LicmCtx,
) -> bool {
    // Earlier hoist rounds may have changed which locals are address-taken;
    // refresh that scan.
    engine.invalidate_address_taken();

    let mut pending_hoist_locals: IndexSet<u32> = IndexSet::default();
    for &s in all_hoist_stmts.iter() {
        if let StmtKind::Let { local_index, .. } = &engine.body.stmts[s].kind {
            pending_hoist_locals.insert(*local_index);
        }
    }
    let address_taken: IndexSet<u32> = engine.body_address_taken().clone();

    let walk = ArithHoist {
        pending_hoist_locals: &pending_hoist_locals,
        address_taken: &address_taken,
        modified,
        types: ctx.type_table,
    };
    let mut found: Vec<(ExprId, ArithKey)> = Vec::new();
    walk.collect(engine.body, NodeRef::Block(loop_body), &mut found);
    if found.is_empty() {
        // No skeleton arith trees, but operand promotion may have left the
        // invariant as a bare `Operand::Value` slot (no skeleton expr) — hoist
        // those.
        let mut c = hoist_invariant_value_operands(engine, loop_body, all_hoist_stmts, ctx);
        c |= cse_loop_body(engine, loop_body, modified, ctx.type_table);
        return c;
    }

    // Group occurrences by (structural key, type): structurally-equal invariant
    // trees of equal type share one temp. The type key is belt-and-braces —
    // same-key trees over a shared `Local` leaf already agree on types.
    let mut groups: Vec<(ArithKey, TypeId, Vec<ExprId>)> = Vec::new();
    'next: for (e, key) in found {
        let ty = engine.body.exprs[e].type_id;
        for g in &mut groups {
            if g.0 == key && g.1 == ty {
                g.2.push(e);
                continue 'next;
            }
        }
        groups.push((key, ty, vec![e]));
    }

    for (_, type_id, occ) in groups {
        let rep = occ[0];
        let new_idx = ctx.alloc_hoist(engine, ARITH_HOIST, type_id, /* is_mut */ false);
        let name = engine.local_name(new_idx);

        // Clone the representative into the pre-header `let` *before* rewriting
        // the in-loop occurrences (which include `rep` itself) to a `Local`.
        let value = engine.clone_expr(rep);
        let let_stmt = engine.alloc_stmt(
            StmtKind::Let {
                name: name.clone(),
                local_index: new_idx,
                is_mut: false,
                type_id,
                value: Some(value.into()),
                skip_value_copy: true,
            },
            Span::new(0, 0, 0, 0),
        );
        all_hoist_stmts.push(let_stmt);

        for o in occ {
            engine.replace_expr_kind(
                o,
                ExprKind::Local {
                    index: new_idx,
                    name: name.clone(),
                },
            );
        }
    }

    hoist_invariant_value_operands(engine, loop_body, all_hoist_stmts, ctx);
    cse_loop_body(engine, loop_body, modified, ctx.type_table);
    true
}

/// Whether `idx` holds a value in the pre-header of the loop whose body is
/// `loop_body`.
fn bound_before_loop(engine: &Engine, loop_body: BlockId, idx: u32) -> bool {
    let Some(NodeRef::Stmt(loop_stmt)) = engine.parent_of(NodeRef::Block(loop_body)) else {
        panic!("[NIR] licm: a loop body must hang off its `Loop` statement");
    };
    local_available_at(engine, idx, loop_stmt)
}

/// Whether `idx` is in scope at the CSE insertion point (before `min_i`): it is
/// bound before the loop, or by a top-level `let` of the loop body earlier.
fn cse_local_available(
    engine: &mut Engine,
    idx: u32,
    min_i: usize,
    toplevel_lets: &[(usize, u32)],
    loop_body: BlockId,
) -> bool {
    toplevel_lets.iter().any(|(i, l)| *i < min_i && *l == idx)
        || bound_before_loop(engine, loop_body, idx)
}

/// Whether cloning skeleton `e` at the insertion point is sound: every `Local`
/// leaf it reads is in scope there (see [`cse_local_available`]).
fn cse_clone_in_scope(
    engine: &mut Engine,
    e: ExprId,
    min_i: usize,
    toplevel_lets: &[(usize, u32)],
    loop_body: BlockId,
) -> bool {
    enum K {
        Local(u32),
        Bin(Operand, Operand),
        Un(Operand),
        Lit,
        No,
    }
    let k = match &engine.body.exprs[e].kind {
        ExprKind::Local { index, .. } => K::Local(*index),
        ExprKind::Binary { left, right, .. } => K::Bin(*left, *right),
        ExprKind::Unary { expr, .. } | ExprKind::Cast { expr, .. } => K::Un(*expr),
        ExprKind::PackedArray(_) => K::Lit,
        _ => K::No,
    };
    match k {
        K::Local(idx) => cse_local_available(engine, idx, min_i, toplevel_lets, loop_body),
        K::Bin(l, r) => {
            cse_operand_in_scope(engine, l, min_i, toplevel_lets, loop_body)
                && cse_operand_in_scope(engine, r, min_i, toplevel_lets, loop_body)
        }
        K::Un(o) => cse_operand_in_scope(engine, o, min_i, toplevel_lets, loop_body),
        K::Lit => true,
        K::No => false,
    }
}

fn cse_operand_in_scope(
    engine: &mut Engine,
    op: Operand,
    min_i: usize,
    toplevel_lets: &[(usize, u32)],
    loop_body: BlockId,
) -> bool {
    match op {
        Operand::Expr(e) => cse_clone_in_scope(engine, e, min_i, toplevel_lets, loop_body),
        Operand::Value(v) => {
            let mut leaves: IndexSet<u32> = IndexSet::default();
            engine.body.values.collect_opaque_locals(v, &mut leaves);
            leaves
                .iter()
                .all(|&idx| cse_local_available(engine, idx, min_i, toplevel_lets, loop_body))
        }
    }
}

/// Common-subexpression elimination inside a loop body: hash-consing dedups a
/// repeated pure subexpression to one `ValueId` but cannot *materialise* it, so
/// each occurrence is still re-emitted. Binding a clone to a temp before the
/// earliest occurrence's statement dominates them all, and their shared leaves
/// are in scope there. Trap-prone ops are excluded, so hoisting cannot trap.
fn cse_loop_body(
    engine: &mut Engine,
    loop_body: BlockId,
    modified: &ModifiedVars,
    types: &TypeTable,
) -> bool {
    let stmts = engine.body.blocks[loop_body].stmts.clone();
    // Occurrences of each materialisable arith value, keyed by a structural
    // key, as (top-level stmt index, expr) in first-seen order.
    // Two structurally-equal trees denote the same value exactly when their
    // leaves hold the same values at both points; the per-run split below (no
    // leaf assigned across the span) establishes that. Nested loops are
    // not descended.
    let mut occ: IndexMap<ArithKey, Vec<(usize, ExprId)>> = IndexMap::default();
    for (i, &s) in stmts.iter().enumerate() {
        let mut exprs = Vec::new();
        collect_cse_exprs(engine.body, NodeRef::Stmt(s), &mut exprs);
        for e in exprs {
            if !is_cse_candidate_expr(engine.body, e) {
                continue;
            }
            let mut leaves: Vec<(ExprId, u32)> = Vec::new();
            collect_arith_local_leaves(engine.body, e, &mut leaves);
            // A constant-only tree is left to const folding.
            if leaves.is_empty() {
                continue;
            }
            occ.entry(arith_structural_key(engine.body, types, e))
                .or_default()
                .push((i, e));
        }
    }

    // Locals bound by a top-level `let` of the loop body, with their statement
    // index — the in-scope set at the insertion point grows as these precede it.
    let toplevel_lets: Vec<(usize, u32)> = stmts
        .iter()
        .enumerate()
        .filter_map(|(i, &s)| match engine.body.stmts[s].kind {
            StmtKind::Let { local_index, .. } => Some((i, local_index)),
            _ => None,
        })
        .collect();
    let address_taken: IndexSet<u32> = engine.body_address_taken().clone();

    // (stmt index, let) inserts and per-expr redirects, computed before any
    // mutation so indices stay stable.
    let mut inserts: Vec<(usize, StmtId)> = Vec::new();
    for (_key, occs) in occ {
        if occs.len() < 2 {
            continue;
        }
        // Leaves of this group (same key ⇒ same structure ⇒ same leaf locals).
        let mut leaves: Vec<(ExprId, u32)> = Vec::new();
        collect_arith_local_leaves(engine.body, occs[0].1, &mut leaves);
        let leaf_ids: Vec<u32> = leaves.iter().map(|(_, idx)| *idx).collect();
        // Address-taken leaves can be mutated through an alias at an unknown
        // point, which per-statement assignment tracking does not see — so an
        // address-taken leaf must be loop-**invariant** (never modified) for the
        // value to be stable. If any is modified, skip the whole group.
        if leaf_ids
            .iter()
            .any(|idx| address_taken.contains(idx) && modified.local_modified(*idx))
        {
            continue;
        }
        // Split the occurrences (in statement order) into maximal **runs** within
        // which no non-address-taken leaf is directly assigned across the span —
        // each run computes one value, soundly CSE'd into one temp (`p*p` before
        // `p += 1` is one value; after, a new one).
        let mut occs = occs;
        occs.sort_by_key(|(i, _)| *i);
        let mut runs: Vec<Vec<(usize, ExprId)>> = Vec::new();
        for (i, e) in occs {
            let start_new = match runs.last() {
                Some(run) => {
                    let lo = run[0].0;
                    (lo..=i).any(|si| {
                        let s = stmts[si];
                        leaf_ids.iter().any(|idx| {
                            !address_taken.contains(idx)
                                && local_assigned_in(engine.body, NodeRef::Stmt(s), *idx)
                        })
                    })
                }
                None => true,
            };
            if start_new {
                runs.push(vec![(i, e)]);
            } else {
                runs.last_mut().unwrap().push((i, e));
            }
        }
        for occs in runs {
            if occs.len() < 2 {
                continue;
            }
            let ty = engine.body.exprs[occs[0].1].type_id;
            let min_i = occs.iter().map(|(i, _)| *i).min().unwrap();
            // Clone an occurrence whose skeleton is in scope at the insertion point
            // (before `min_i`): every `Local` leaf must be bound before the loop or
            // by a top-level `let` before `min_i`. The run split already
            // proved every occurrence equal, so any in-scope occurrence computes the
            // right value; cloning a bare alias read of an inner-scope local (e.g.
            // `let $cse = a` where `a` is bound inside a nested block) would read a
            // stale loop-carried value. Skip the value if none qualifies.
            let Some(&(_, src_expr)) = occs
                .iter()
                .find(|(_, e)| cse_clone_in_scope(engine, *e, min_i, &toplevel_lets, loop_body))
            else {
                continue;
            };
            let span = engine.body.exprs[src_expr].span;
            let temp = engine.alloc_minted_local("cse", ty, /* is_mut */ false);
            let name = engine.local_name(temp);
            // Clone the chosen occurrence's skeleton subtree for the temp's value
            // (the value itself is a sourceless-Opaque tree the extractor can not
            // re-emit; the skeleton can).
            let cloned = engine.clone_expr(src_expr);
            let let_stmt = engine.alloc_stmt(
                StmtKind::Let {
                    name: name.clone(),
                    local_index: temp,
                    is_mut: false,
                    type_id: ty,
                    value: Some(Operand::Expr(cloned)),
                    skip_value_copy: true,
                },
                span,
            );
            // Redirect each occurrence to a *skeleton* `local.get $cse` (not a
            // promoted value): the temp is reassigned every iteration, so a value
            // operand `Opaque(Local($cse))` would read as loop-invariant to the
            // arith hoist. A skeleton read is treated as loop-carried.
            let mut any = false;
            for (_, e) in &occs {
                let lread = engine.alloc_expr(
                    ExprKind::Local {
                        index: temp,
                        name: name.clone(),
                    },
                    ty,
                    span,
                );
                any |= engine.redirect_expr(*e, Operand::Expr(lread));
            }
            if any {
                inserts.push((min_i, let_stmt));
            }
        }
    }
    if inserts.is_empty() {
        return false;
    }
    // Splice the temps in, each before its target statement.
    let mut new_stmts: Vec<StmtId> = Vec::new();
    for (i, &s) in stmts.iter().enumerate() {
        for (_, let_stmt) in inserts.iter().filter(|(mi, _)| *mi == i) {
            new_stmts.push(*let_stmt);
        }
        new_stmts.push(s);
    }
    engine.set_block_stmts(loop_body, new_stmts);
    true
}

/// Collect every expression under `node`, descending through blocks but
/// **not** into nested `Loop` bodies (keeping occurrences within one loop's
/// dominance scope).
fn collect_cse_exprs(body: &Body, node: NodeRef, out: &mut Vec<ExprId>) {
    if let NodeRef::Stmt(s) = node
        && matches!(body.stmts[s].kind, StmtKind::Loop { .. })
    {
        return;
    }
    if let NodeRef::Expr(e) = node {
        out.push(e);
    }
    body.for_each_child(node, |c| {
        if !matches!(c, NodeRef::Pat(_)) {
            collect_cse_exprs(body, c, out);
        }
    });
}

/// Whether the subtree under `node` assigns local `idx`: `idx = …` (an
/// `Assign` rooting at `idx`), `let idx = …`, or a pattern binding of `idx`
/// (`let [idx, …] = …`, a `match` arm). For a **non-address-taken** local
/// these are the only paths that change its value (no reference can alias it,
/// and a call cannot reach a non-escaping local) — so a `cse_loop_body`
/// occurrence span free of such assignments reads the same leaf value at every
/// occurrence. The whole subtree is searched, **including** nested `Loop`
/// bodies: occurrences are collected only outside them, but an assignment
/// inside one still changes what a later occurrence reads.
fn local_assigned_in(body: &Body, node: NodeRef, idx: u32) -> bool {
    match node {
        NodeRef::Stmt(s) => {
            if let StmtKind::Let { local_index, .. } = &body.stmts[s].kind
                && *local_index == idx
            {
                return true;
            }
        }
        NodeRef::Expr(e) => {
            if let ExprKind::Assign { target, .. } = &body.exprs[e].kind
                && storage_root(body, *target) == Some(idx)
            {
                return true;
            }
        }
        NodeRef::Pat(p) => {
            if let PatKind::Binding { local_index, .. } = &body.pats[p].kind
                && *local_index == idx
            {
                return true;
            }
        }
        NodeRef::Block(_) => {}
    }
    let mut found = false;
    body.for_each_child(node, |c| {
        if !found {
            found = local_assigned_in(body, c, idx);
        }
    });
    found
}

/// Whether `e` is a pure arithmetic compound worth CSE-materialising: a
/// `Binary` / `Unary` with a non-trap-prone op, or a cast, checked structurally.
/// The leaves need no availability check here — see
/// [`cse_loop_body`]'s soundness note (shared scope of ≥2 occurrences) — only
/// the root must be a compound, not a bare leaf.
fn is_cse_candidate_expr(body: &Body, e: ExprId) -> bool {
    match &body.exprs[e].kind {
        ExprKind::Binary { op, .. } => is_hoistable_binop(*op),
        ExprKind::Unary { op, .. } => is_hoistable_unop(*op),
        ExprKind::Cast { .. } => true,
        _ => false,
    }
}

/// Hoist loop-invariant promoted *value* operands into a pre-header
/// `let $licm_arith_N`. Operand promotion can leave a loop-invariant compound
/// (e.g. `hi - lo`, born as a value before the loop) as a bare `Operand::Value`
/// slot with no skeleton expr, so [`ArithHoist`] (which scans skeleton trees)
/// never sees it. Materialise each distinct invariant value once in the
/// pre-header and redirect its in-loop slots to a read of the temp.
fn hoist_invariant_value_operands(
    engine: &mut Engine,
    loop_body: BlockId,
    all_hoist_stmts: &mut Vec<StmtId>,
    ctx: &mut LicmCtx,
) -> bool {
    let (expr_ids, stmt_ids) = collect_loop_subtree(engine.body, loop_body);

    // Phase 1: snapshot every operand slot in the subtree, in a fixed order.
    // `map_operands` is the canonical slot walk, so `StmtKind::Expr` is in the
    // set now — a discarded pure value, which `elide_local` deletes before this
    // pass runs.
    let mut ops: Vec<Operand> = Vec::new();
    for &e in &expr_ids {
        engine.map_operands(NodeRef::Expr(e), &mut |op| {
            ops.push(op);
            op
        });
    }
    for &s in &stmt_ids {
        engine.map_operands(NodeRef::Stmt(s), &mut |op| {
            ops.push(op);
            op
        });
    }

    // Locals available at the loop pre-header, where the hoisted `let` lands.
    // A value whose `Opaque(Local)` leaf names a local *bound inside* the loop
    // (a pattern / while-let / nested binding) holds a value per iteration, so
    // hoisting it would compute the wrong thing. Collect the candidate leaves
    // first, then keep only the ones bound before the loop — soundness gate for
    // the hoist.
    let mut leaf_locals: IndexSet<u32> = IndexSet::default();
    for op in &ops {
        if let Operand::Value(v) = *op {
            engine
                .body
                .values
                .collect_opaque_locals(v, &mut leaf_locals);
        }
    }
    let mut entry_locals: IndexSet<u32> = IndexSet::default();
    for idx in leaf_locals {
        if bound_before_loop(engine, loop_body, idx) {
            entry_locals.insert(idx);
        }
    }

    // Phase 2: pick the distinct invariant compound value reps, in first-seen
    // order, and materialise a pre-header temp + read value for each.
    let mut rep_read: IndexMap<ValueId, ValueId> = IndexMap::default();
    for op in &ops {
        let Operand::Value(rep) = *op else { continue };
        if rep_read.contains_key(&rep)
            || !is_hoistable_value(&engine.body.values, rep, &entry_locals)
        {
            continue;
        }
        let Some(ty) = engine.body.values.type_of(rep) else {
            continue;
        };
        let temp = ctx.alloc_hoist(engine, ARITH_HOIST, ty, /* is_mut */ false);
        let name = engine.local_name(temp);
        let read = engine.body.values.fresh_opaque_local(temp);
        engine.body.values.set_type(read, ty);
        let let_stmt = engine.alloc_stmt(
            StmtKind::Let {
                name,
                local_index: temp,
                is_mut: false,
                type_id: ty,
                value: Some(Operand::Value(rep)),
                skip_value_copy: true,
            },
            Span::new(0, 0, 0, 0),
        );
        all_hoist_stmts.push(let_stmt);
        rep_read.insert(rep, read);
    }
    if rep_read.is_empty() {
        return false;
    }

    // Phase 3: precompute the new operand for each snapshot slot, then re-apply
    // in the same order (the closure touches no `Body` field, so no borrow
    // conflicts with the map).
    let new_ops: Vec<Operand> = ops
        .iter()
        .map(|op| match *op {
            Operand::Value(v) => match rep_read.get(&v) {
                Some(&read) => Operand::Value(read),
                None => *op,
            },
            _ => *op,
        })
        .collect();
    let mut i = 0;
    for &e in &expr_ids {
        engine.map_operands(NodeRef::Expr(e), &mut |_| {
            let r = new_ops[i];
            i += 1;
            r
        });
    }
    for &s in &stmt_ids {
        engine.map_operands(NodeRef::Stmt(s), &mut |_| {
            let r = new_ops[i];
            i += 1;
            r
        });
    }
    true
}

/// Collect every expression and statement id reachable from `loop_body` (the
/// whole loop subtree, including nested loops — a pre-header temp dominates
/// them, so rewriting their slots stays sound). Patterns are excluded: their
/// one operand slot holds a match constant, which names no local and so is
/// never a hoist candidate.
fn collect_loop_subtree(body: &Body, loop_body: BlockId) -> (Vec<ExprId>, Vec<StmtId>) {
    let mut expr_ids = Vec::new();
    let mut stmt_ids = Vec::new();
    body.walk_nodes_under::<()>(NodeRef::Block(loop_body), |node| {
        match node {
            NodeRef::Expr(e) => expr_ids.push(e),
            NodeRef::Stmt(s) => stmt_ids.push(s),
            NodeRef::Block(_) => {}
            NodeRef::Pat(_) => return ControlFlow::Continue(false),
        }
        ControlFlow::Continue(true)
    });
    (expr_ids, stmt_ids)
}

/// Whether `v` is a loop-invariant arithmetic compound worth hoisting: a
/// `Binary` / `Unary` root over leaves that are constants or `Opaque(Local)`
/// reads of pre-header-available locals (`entry_locals`), with at least one such
/// local leaf (a constant-only tree is left to const folding). Trap-prone ops
/// (`Div` / `Mod`) and flow-merge / heap kinds (`LoopPhi` / `Select` /
/// `FieldAccess` / `Opaque(Expr)` / `Cast`) are excluded — the same shape
/// `ArithHoist` admits.
fn is_hoistable_value(pool: &ValuePool, v: ValueId, entry_locals: &IndexSet<u32>) -> bool {
    let compound = matches!(
        pool.kind(v),
        ValueKind::Binary { .. } | ValueKind::Unary { .. }
    );
    if !compound || !value_is_invariant(pool, v, entry_locals) {
        return false;
    }
    let mut leaves = IndexSet::default();
    pool.collect_opaque_locals(v, &mut leaves);
    !leaves.is_empty()
}

fn value_is_invariant(pool: &ValuePool, v: ValueId, entry_locals: &IndexSet<u32>) -> bool {
    match pool.kind(v) {
        k if k.is_operand_constant() => true,
        ValueKind::Opaque(oid) => pool
            .opaque_local(*oid)
            .is_some_and(|idx| entry_locals.contains(&idx)),
        ValueKind::Binary { op, lhs, rhs, .. } => {
            is_hoistable_binop(*op)
                && value_is_invariant(pool, *lhs, entry_locals)
                && value_is_invariant(pool, *rhs, entry_locals)
        }
        ValueKind::Unary { op, operand, .. } => {
            is_hoistable_unop(*op) && value_is_invariant(pool, *operand, entry_locals)
        }
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// Replace hoisted field accesses with the hoisted locals
// ---------------------------------------------------------------------------

/// What the hoists of one loop were judged against: its writes outside the
/// exit blocks, and the context that judges a write inside one.
struct HoistScope<'a, 'c> {
    ctx: &'a LicmCtx<'c>,
    loop_writes: &'a ModifiedVars,
}

fn replace_hoisted(
    engine: &mut Engine,
    node: NodeRef,
    hoisted: &[HoistedField],
    ref_bindings: &IndexMap<u32, LicmRefBinding>,
    scope: &HoistScope,
) {
    if let NodeRef::Block(b) = node
        && scope.loop_writes.spared.contains(&b)
    {
        replace_in_exit_block(engine, b, hoisted, ref_bindings, scope);
        return;
    }
    // First, check if this expression matches a hoisted access.
    let matched = if let NodeRef::Expr(e) = node
        && let ExprKind::FieldAccess {
            expr: inner,
            field_index,
            ..
        } = &engine.body.exprs[e].kind
        && let Some(inner_e) = inner.as_expr()
        && let ExprKind::Local { index, .. } = &engine.body.exprs[inner_e].kind
    {
        let index = *index;
        let field_index = *field_index;
        // Case 1: direct match — local.field where local is the hoisted source.
        let direct = hoisted
            .iter()
            .find(|h| h.local_index == index && h.field_index == field_index);
        if let Some(h) = direct {
            Some((e, h))
        } else if let Some(ref_binding) = ref_bindings.get(&index) {
            // Case 2: look through immutable reference — ref_var.field.
            hoisted
                .iter()
                .find(|h| h.local_index == ref_binding.source_index && h.field_index == field_index)
                .map(|h| (e, h))
        } else {
            None
        }
    } else {
        None
    };
    if let Some((e, h)) = matched {
        engine.replace_expr_kind(
            e,
            ExprKind::Local {
                index: h.new_local_index,
                name: h.name.clone(),
            },
        );
        return;
    }

    // Recurse into sub-expressions / sub-blocks.
    for c in child_nodes(engine.body, node) {
        if !matches!(c, NodeRef::Pat(_)) {
            replace_hoisted(engine, c, hoisted, ref_bindings, scope);
        }
    }
}

/// Serve the reads of an exit block from the hoists, statement by statement,
/// until the block writes what a hoist holds: a read after that write sees the
/// new value.
fn replace_in_exit_block(
    engine: &mut Engine,
    block: BlockId,
    hoisted: &[HoistedField],
    ref_bindings: &IndexMap<u32, LicmRefBinding>,
    scope: &HoistScope,
) {
    let mut written = ModifiedVars {
        aliases: scope.loop_writes.aliases.clone(),
        ..ModifiedVars::default()
    };
    for s in engine.body.blocks[block].stmts.clone() {
        collect_modified_vars_in_stmt(engine.body, s, &mut written, scope.ctx.type_table);
        let unchanged: Vec<HoistedField> = hoisted
            .iter()
            .filter(|h| {
                let root_ty = engine.locals()[h.local_index as usize].type_id;
                written.is_field_hoistable(h.local_index, h.field_index)
                    && !written.is_field_aliasing_written(
                        scope.ctx,
                        engine.body,
                        h.local_index,
                        root_ty,
                        h.field_index,
                    )
            })
            .cloned()
            .collect();
        if unchanged.is_empty() {
            return;
        }
        let still_bound: IndexMap<u32, LicmRefBinding> = ref_bindings
            .iter()
            .filter(|&(&r, _)| !written.local_modified(r))
            .map(|(&r, b)| (r, b.clone()))
            .collect();
        replace_hoisted(engine, NodeRef::Stmt(s), &unchanged, &still_bound, scope);
    }
}
