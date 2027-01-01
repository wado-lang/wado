//! NIR rewrite engine: a worklist driving local rewrites over one function's
//! [`Body`] to a fixed point, visiting a node only when it might be reducible
//! rather than re-walking the whole tree per pass. Provides the session — parent
//! map, local use index and worklist, built once per function — the edit API
//! that keeps both coherent, the [`Rule`] trait, and `run`. See WEP 2026-06-05.

use std::cell::OnceCell;
use std::collections::VecDeque;
use std::sync::Arc;

use cranelift_entity::EntityRef;

use crate::compiler_trace;
use crate::const_eval::Value;
use crate::hashmap::{IndexMap, IndexSet};
use crate::name::copied_local_what;
use crate::nir::{FuncId, FuncParts, NirLocal, NirParam};
use crate::nir_arena::{
    BlockId, BlockNode, Body, ExprId, ExprKind, ExprNode, NodeRef, Operand, PatId, PatKind,
    PatNode, StmtId, StmtKind, StmtNode, SubtreeCopy, Tracked,
};
use crate::nir_package::NirPackage;
use crate::nir_value_graph::builder::{AliasSets, FieldFacts, ParamField};
use crate::nir_value_graph::{HeapVersion, ValueId, ValueKind, ValuePool, builder, constant_kind};
use crate::niri::CtfeBuiltinMap;
use crate::optimize::arena_query::operand_local;
use crate::parallel::Executor;
use crate::tir::{ObjectTypes, ResolvedType, TypeId};
use crate::token::Span;
use crate::type_table::TypeTable;

/// A live-pool representative per field read, plus the versions a placement
/// needs: a representative's `heap_ver` proves its *uses* see one load, not
/// that an insertion point does. Both versions are in the scratch walk's
/// numbering, the only one they compare in.
#[derive(Default)]
pub struct FieldValues {
    pub reads: Vec<(ExprId, ValueId)>,
    walk_version: IndexMap<ValueId, HeapVersion>,
    stmt_entry_version: IndexMap<StmtId, HeapVersion>,
}

impl FieldValues {
    /// Whether pinning `rep`'s load before `stmt` still reads what its uses
    /// read — false when a mutation earlier in that statement wrote the slot.
    /// Unknown is refused.
    pub fn pinnable_before(&self, rep: ValueId, stmt: StmtId) -> bool {
        match (
            self.walk_version.get(&rep),
            self.stmt_entry_version.get(&stmt),
        ) {
            (Some(v), Some(mark)) => v < mark,
            _ => false,
        }
    }
}

/// Where [`Engine::place_stmt`] puts a statement, relative to its anchor.
#[derive(Clone, Copy)]
pub enum Beside {
    Before,
    After,
    /// In the anchor's place, which leaves the block.
    Instead,
}

/// Per-local use information: where the local is defined and every node that
/// reads it. Used by the engine to re-enqueue a local's uses when its
/// definition is rewritten (copy propagation, const-fold through a `Let`, …).
#[derive(Default, Debug)]
pub struct LocalUses {
    /// The first `Let` statement binding the local, if any. Parameters have
    /// none, and neither does a pattern binding.
    def: Option<StmtId>,
    /// Every `Let` statement and pattern binding that binds the local; a second
    /// is a second version.
    binders: Vec<NodeRef>,
    /// Every `Local { index }` expression node that names this local. (The
    /// place-form distinction — read vs write — is refined when a rule needs
    /// it; for re-enqueue purposes every mention is a use.)
    reads: Vec<ExprId>,
}

/// Route `node` to its slot among 4 parallel per-arena-kind slices. The
/// shared dispatch behind every dense per-node buffer in this module (parent
/// links, in-worklist bits): a `NodeRef` names one of 4 arenas, so a lookup
/// always reduces to "pick the matching slice, index by the id".
fn arena_slot<'a, T>(
    node: NodeRef,
    exprs: &'a [T],
    stmts: &'a [T],
    blocks: &'a [T],
    pats: &'a [T],
) -> &'a T {
    match node {
        NodeRef::Expr(id) => &exprs[id.index()],
        NodeRef::Stmt(id) => &stmts[id.index()],
        NodeRef::Block(id) => &blocks[id.index()],
        NodeRef::Pat(id) => &pats[id.index()],
    }
}

/// Mutable counterpart of [`arena_slot`].
fn arena_slot_mut<'a, T>(
    node: NodeRef,
    exprs: &'a mut [T],
    stmts: &'a mut [T],
    blocks: &'a mut [T],
    pats: &'a mut [T],
) -> &'a mut T {
    match node {
        NodeRef::Expr(id) => &mut exprs[id.index()],
        NodeRef::Stmt(id) => &mut stmts[id.index()],
        NodeRef::Block(id) => &mut blocks[id.index()],
        NodeRef::Pat(id) => &mut pats[id.index()],
    }
}

/// A parent edge and the session that wrote it. Older stamps read as absent, so
/// a session starts by bumping the stamp rather than by clearing the map.
#[derive(Clone, Copy, Default)]
struct ParentSlot {
    epoch: u64,
    parent: Option<NodeRef>,
    /// An edit dropped the node from its parent. A node allocated this session
    /// and not placed yet has no parent either, but a rule may still place it.
    dropped: bool,
}

/// The reusable scratch buffers an [`Engine`] session needs: the parent map,
/// use index, and worklist. Constructing an engine for every dirty function in
/// every engine-based pass — `peephole` twice per fixed-point iteration,
/// `match_to_switch`, … — happens tens of thousands of times on a large
/// program, so these containers are owned by the caller once and lent to each
/// session via [`Engine::new`], which stamps and right-sizes them. Reusing the
/// allocations keeps the optimizer off the global allocator's hot path.
#[derive(Default)]
pub struct EngineBuffers {
    /// This session's stamp, bumped by [`Self::reset_for`]. `0` is no session,
    /// so a freshly grown slot starts absent. See [`ParentSlot`].
    epoch: u64,
    expr_parent: Vec<ParentSlot>,
    stmt_parent: Vec<ParentSlot>,
    block_parent: Vec<ParentSlot>,
    pat_parent: Vec<ParentSlot>,
    /// Indexed directly by local index (dense, `0..locals.len()` — same
    /// invariant `LocalSet` relies on elsewhere), not hashed: a local-keyed
    /// `IndexMap` here would pay a hash + probe for every read/def recorded by
    /// `build_indices`, run on every one of the tens-of-thousands of sessions.
    uses: Vec<LocalUses>,
    /// Every `uses` entry at or past this index is already reset.
    dirty_uses: usize,
    worklist: VecDeque<NodeRef>,
    /// Traversal scratch for [`Engine::build_indices`], owned here for the same
    /// reason as everything else in this struct: a session per pass per
    /// function means the walk runs tens of thousands of times per compile.
    walk_stack: Vec<(NodeRef, bool)>,
    walk_children: Vec<NodeRef>,
    /// Dense in-worklist stamp per node, one `Vec` per arena kind (mirrors the
    /// `*_parent` vecs above) — same dense-index rationale as `uses`:
    /// `enqueue`/`pop` run on nearly every rewrite edit, the engine's hottest
    /// path, so a `NodeRef`-keyed `IndexSet` here would pay a hash + probe on
    /// every one of them instead of a plain array index. A node is queued while
    /// its slot holds the current [`Self::epoch`].
    expr_queued: Vec<u64>,
    stmt_queued: Vec<u64>,
    block_queued: Vec<u64>,
    pat_queued: Vec<u64>,
    /// Locals whose defining binding a rule deleted this session, audited once
    /// at [`Engine::run`]'s end. Only written under debug assertions — the
    /// audit is the sole reader. See [`Engine::note_elided_local`].
    elided_locals: Vec<u32>,
    /// What the running rule allocated, for [`Self::drop_unplaced`].
    unplaced: Vec<NodeRef>,
}

/// Extend a per-node map to cover `len` nodes, leaving the entries already there
/// for the session stamp to rule absent.
fn grow<T: Copy + Default>(v: &mut Vec<T>, len: usize) {
    if v.len() < len {
        v.resize(len, T::default());
    }
}

impl EngineBuffers {
    /// Ready the buffers for a fresh session over `body`: bump the stamp, then
    /// extend the parent, in-worklist and use-index maps to cover its counts.
    ///
    /// The maps are indexed by arena position. After a round of inlining the
    /// arenas run far ahead of the live tree [`Engine::build_indices`] walks,
    /// so clearing the maps would cost more than the walk they serve. The stamp
    /// rules the leftovers absent instead.
    fn reset_for(&mut self, body: &Body, local_count: usize) {
        self.epoch += 1;
        grow(&mut self.expr_parent, body.exprs.len());
        grow(&mut self.stmt_parent, body.stmts.len());
        grow(&mut self.block_parent, body.blocks.len());
        grow(&mut self.pat_parent, body.pats.len());
        grow(&mut self.expr_queued, body.exprs.len());
        grow(&mut self.stmt_queued, body.stmts.len());
        grow(&mut self.block_queued, body.blocks.len());
        grow(&mut self.pat_queued, body.pats.len());
        // Not `clear()`: that frees every Vec `build_indices` then
        // reallocates. Entries past `local_count` stay reset, which every
        // `uses.get` reads as absent.
        for entry in &mut self.uses[..self.dirty_uses] {
            entry.def = None;
            entry.binders.clear();
            entry.reads.clear();
        }
        if self.uses.len() < local_count {
            self.uses.resize_with(local_count, LocalUses::default);
        }
        self.dirty_uses = local_count;
        self.worklist.clear();
        self.elided_locals.clear();
        self.unplaced.clear();
    }

    /// Mutable access to local `index`'s use record, growing `uses` on demand
    /// (a session may allocate past the count `reset_for` saw).
    fn uses_entry(&mut self, index: u32) -> &mut LocalUses {
        let i = index as usize;
        if self.uses.len() <= i {
            self.uses.resize_with(i + 1, LocalUses::default);
        }
        self.dirty_uses = self.dirty_uses.max(i + 1);
        &mut self.uses[i]
    }

    /// Whether `node` is currently on the worklist.
    fn is_queued(&self, node: NodeRef) -> bool {
        *arena_slot(
            node,
            &self.expr_queued,
            &self.stmt_queued,
            &self.block_queued,
            &self.pat_queued,
        ) == self.epoch
    }

    /// Put `node` on the worklist unless it already is. Lives here rather than
    /// on [`Engine`] so a walk holding `&Engine::body` can still enqueue — the
    /// two are disjoint fields.
    fn enqueue(&mut self, node: NodeRef) {
        if !self.is_queued(node) {
            self.set_queued(node, true);
            self.worklist.push_back(node);
        }
    }

    /// Mark `node` on or off the worklist.
    fn set_queued(&mut self, node: NodeRef, value: bool) {
        let epoch = self.epoch;
        *arena_slot_mut(
            node,
            &mut self.expr_queued,
            &mut self.stmt_queued,
            &mut self.block_queued,
            &mut self.pat_queued,
        ) = if value { epoch } else { 0 };
    }

    /// The parent this session recorded for `node`, or `None` for the body root
    /// and for a node it never reached.
    fn parent(&self, node: NodeRef) -> Option<NodeRef> {
        let slot = arena_slot(
            node,
            &self.expr_parent,
            &self.stmt_parent,
            &self.block_parent,
            &self.pat_parent,
        );
        (slot.epoch == self.epoch).then_some(slot.parent).flatten()
    }

    /// Whether an edit this session dropped `node` from its parent and nothing
    /// placed it again.
    fn is_dropped(&self, node: NodeRef) -> bool {
        let slot = arena_slot(
            node,
            &self.expr_parent,
            &self.stmt_parent,
            &self.block_parent,
            &self.pat_parent,
        );
        slot.epoch == self.epoch && slot.dropped
    }

    /// Record `node`'s parent for this session.
    fn set_parent(&mut self, node: NodeRef, parent: Option<NodeRef>) {
        self.write_parent(node, parent, false);
    }

    /// Record that an edit took `node` out of its parent.
    fn drop_parent(&mut self, node: NodeRef) {
        self.write_parent(node, None, true);
    }

    /// Drop what the rule that just ran allocated and left unplaced: no later
    /// rule places it, so its mentions are no more the body's than a dropped
    /// subtree's.
    fn drop_unplaced(&mut self) {
        for i in 0..self.unplaced.len() {
            let node = self.unplaced[i];
            if self.parent(node).is_none() {
                self.drop_parent(node);
            }
        }
        self.unplaced.clear();
    }

    fn write_parent(&mut self, node: NodeRef, parent: Option<NodeRef>, dropped: bool) {
        let epoch = self.epoch;
        *arena_slot_mut(
            node,
            &mut self.expr_parent,
            &mut self.stmt_parent,
            &mut self.block_parent,
            &mut self.pat_parent,
        ) = ParentSlot {
            epoch,
            parent,
            dropped,
        };
    }

    /// Cover a node the session just allocated. The maps are never truncated, so
    /// a body smaller than an earlier one leaves entries behind them and a push
    /// would land past the new node rather than on it.
    fn note_alloc(&mut self, node: NodeRef) {
        match node {
            NodeRef::Expr(id) => {
                grow(&mut self.expr_parent, id.index() + 1);
                grow(&mut self.expr_queued, id.index() + 1);
            }
            NodeRef::Stmt(id) => {
                grow(&mut self.stmt_parent, id.index() + 1);
                grow(&mut self.stmt_queued, id.index() + 1);
            }
            NodeRef::Block(id) => {
                grow(&mut self.block_parent, id.index() + 1);
                grow(&mut self.block_queued, id.index() + 1);
            }
            NodeRef::Pat(id) => {
                grow(&mut self.pat_parent, id.index() + 1);
                grow(&mut self.pat_queued, id.index() + 1);
            }
        }
        self.set_parent(node, None);
        self.unplaced.push(node);
        self.set_queued(node, false);
    }
}

/// What a scoped walk reads where the session was told nothing. Empty is
/// conservative — it leaves a call opaque — and shared, so asking costs no map.
static NO_PURE_BUILTINS: std::sync::LazyLock<IndexSet<FuncId>> =
    std::sync::LazyLock::new(IndexSet::default);
static NO_CTFE_BUILTINS: std::sync::LazyLock<CtfeBuiltinMap> =
    std::sync::LazyLock::new(CtfeBuiltinMap::default);

/// The parameters a scoped walk seeds: all of them once a pass asked
/// ([`Engine::seed_params`]), none before.
fn seeded(params: &[u32], seeds: bool) -> &[u32] {
    if seeds { params } else { &[] }
}

/// An engine session over one function body: the arena plus the [`EngineBuffers`]
/// scratch (parent map, use index, and worklist) the worklist discipline needs,
/// and the function's `locals` list so rules can allocate fresh locals.
pub struct Engine<'a> {
    pub body: &'a mut Body,
    buf: &'a mut EngineBuffers,
    /// The function's local list — the single source of truth for the local
    /// count, so `alloc_minted_local` appends here and returns the new index. Sessions
    /// over a body with no owning function (a global initializer, a unit test)
    /// pass a scratch `Vec`; those bodies have no locals and their rules never
    /// allocate, so it stays empty.
    locals: &'a mut Tracked<Vec<NirLocal>>,
    /// Per-session cache of the body's live `&local` / `&mut local` scan
    /// (see [`Body::collect_address_taken_locals`]). Computed on first use,
    /// cleared with [`Engine::invalidate_address_taken`] so a rescan picks up
    /// edits. Consumed by `Local`-read exclusions (`store_load_forward`, licm's
    /// arithmetic hoist).
    body_address_taken: Option<IndexSet<u32>>,
    /// What bounds a scoped walk's heap-write invalidation; aliased locals lose
    /// their fields across writes and calls, the rest get precise
    /// per-`(root, field)` forwarding. Empty unless a pass supplies it via
    /// [`Engine::set_alias_sets`].
    alias: AliasSets,
    /// The owning function's parameter locals, which no `let` binds: what
    /// [`Engine::local_has_one_version`] answers a binding-less local by.
    params: Vec<u32>,
    /// Whether a scoped walk seeds `params` as stable `Opaque`s up front.
    seeds_params: bool,
    /// The locals a clone under way binds afresh: see
    /// [`Engine::clone_block_renaming`].
    clone_renames: IndexMap<u32, u32>,
    /// Each local [`Engine::alloc_local_like`] minted, after the one it copies:
    /// what the owner of the function's per-local annotations must carry over.
    copied_locals: Vec<[u32; 2]>,
    /// Calls that mutate no caller local; the build skips their per-call
    /// `mut_escaped` bump. Empty is conservative.
    pure_calls: IndexSet<ExprId>,
    /// Calls whose callee cannot write through the receiver. Empty is
    /// conservative.
    receiver_immutable_calls: IndexSet<ExprId>,
    /// The object types each call may write that the caller can reach. A call
    /// with no entry may write any. Set via [`Engine::set_call_writes`].
    call_writes: IndexMap<ExprId, ObjectTypes>,
    /// Which sequence builtin each callee id is. `None` leaves every array
    /// length opaque, which costs a fold rather than correctness.
    ctfe_builtins: Option<&'a CtfeBuiltinMap>,
    type_table: &'a TypeTable,
    /// [`FuncId`]s of the diverging panic / `unreachable` builtins, supplied by
    /// `condition_implication` so its bounds-check elimination identifies a
    /// panic block by callee id (not the call node's `FunctionRef`). `None` (the
    /// default) means "no callee is a panic". Set via
    /// [`Engine::set_panic_callee_ids`].
    panic_callee_ids: Option<&'a IndexSet<FuncId>>,
    /// The callees that do nothing a trap would hide, supplied by
    /// `condition_implication`. Set via [`Engine::set_quiet_callee_ids`].
    quiet_callee_ids: Option<&'a IndexSet<FuncId>>,
    /// [`FuncId`]s of pure builtin intrinsics (`array_get_value`, `array_len`, …),
    /// supplied by a pass so a scoped walk knows such a call writes no
    /// heap — the call node no longer carries a `FunctionRef` to classify by.
    /// `None` (the default) is conservative: every call is a heap write. Set via
    /// [`Engine::set_pure_builtin_callees`] before the first value query.
    pure_builtin_callees: Option<&'a IndexSet<FuncId>>,
    /// What the whole package says of struct fields. `None` (the default)
    /// knows nothing. Set via [`Engine::set_field_facts`].
    field_facts: Option<&'a Arc<FieldFacts>>,
    /// See [`builder::CallFacts::param_fields`].
    param_fields: &'a [ParamField],
    /// See [`Engine::param_masks`].
    param_masks: &'a [(u32, i64)],
    /// Memoized promoted-read census ([`Body::promoted_read_counts`]) for the
    /// session. See [`Engine::promoted_read_count`].
    ///
    /// [`Engine::run`]'s audit covers only a session that asked, and only its
    /// final state.
    promoted_reads: OnceCell<IndexMap<u32, usize>>,
}

impl SubtreeCopy for Engine<'_> {
    fn arena(&self) -> &Body {
        self.body
    }

    fn push_expr(&mut self, node: ExprNode) -> ExprId {
        self.alloc_expr(node.kind, node.type_id, node.span)
    }

    fn push_stmt(&mut self, node: StmtNode) -> StmtId {
        self.alloc_stmt(node.kind, node.span)
    }

    fn push_pat(&mut self, node: PatNode) -> PatId {
        self.alloc_pat(node.kind, node.span)
    }

    fn push_block(&mut self, node: BlockNode) -> BlockId {
        self.alloc_block(node.stmts, node.span)
    }

    fn renamed(&self, local: u32, name: String) -> (u32, String) {
        match self.clone_renames.get(&local) {
            Some(&fresh) => (fresh, self.local_name(fresh)),
            None => (local, name),
        }
    }
}

/// `visit` on an engine over each function body of `project`, on `exec`'s
/// threads. Returns whether any visit changed its body.
pub fn visit_every_body(
    project: &NirPackage,
    exec: &Executor,
    visit: impl Fn(&mut Engine) -> bool + Sync + Send,
) -> bool {
    let type_table = project.type_table.borrow();
    let type_table = &*type_table;
    exec.map_init(
        &project.functions,
        EngineBuffers::default,
        |buffers, func| {
            let mut func = func.borrow_mut();
            let FuncParts {
                body,
                locals,
                params,
                ..
            } = func.parts();
            let Some(body) = body else {
                return false;
            };
            visit(&mut Engine::new(body, buffers, locals, params, type_table))
        },
    )
    .into_iter()
    .any(|changed| changed)
}

impl<'a> Engine<'a> {
    /// Build a session over `body`, reusing the caller-owned `buf`: one O(n)
    /// walk populates the parent map and use index and seeds the worklist in
    /// post-order (see `Engine::build_indices`). `locals` is the owning
    /// function's local list (see [`Engine::alloc_minted_local`]), and `params`
    /// its parameters.
    pub fn new(
        body: &'a mut Body,
        buf: &'a mut EngineBuffers,
        locals: &'a mut Tracked<Vec<NirLocal>>,
        params: &[NirParam],
        type_table: &'a TypeTable,
    ) -> Self {
        buf.reset_for(body, locals.len());
        let mut engine = Self {
            body,
            buf,
            locals,
            body_address_taken: None,
            alias: AliasSets::default(),
            params: params.iter().map(|p| p.local_index).collect(),
            seeds_params: false,
            clone_renames: IndexMap::default(),
            copied_locals: Vec::new(),
            pure_calls: IndexSet::default(),
            receiver_immutable_calls: IndexSet::default(),
            call_writes: IndexMap::default(),
            ctfe_builtins: None,
            type_table,
            panic_callee_ids: None,
            quiet_callee_ids: None,
            pure_builtin_callees: None,
            field_facts: None,
            param_fields: &[],
            param_masks: &[],
            promoted_reads: OnceCell::new(),
        };
        engine.build_indices();
        engine
    }

    /// The `ValueId` of `expr`, derived from its operands: arithmetic over
    /// promoted operands and reads of single-version locals. Every other kind,
    /// and any unresolved operand, gives `None`, which is sound as the finest
    /// partition: a consumer skips the expression rather than over-merging it.
    /// A caller needing the values that flow reaches regrows them into a
    /// scratch pool ([`Engine::scoped_const_reads`]).
    pub fn value(&mut self, expr: ExprId) -> Option<ValueId> {
        let kind = self.body.exprs[expr].kind.clone();
        let result_ty = self.body.exprs[expr].type_id;
        let tt = self.type_table;
        let v = match kind {
            // One version-free `ValueId` per local is correct only where the
            // local has one version: a parameter is entry-defined, so its def
            // dominates every use, and unreassigned it holds one value.
            ExprKind::Local { index, .. } => {
                if !self.local_has_one_version(index) {
                    return None;
                }
                self.body.values.canonical_local(index, result_ty)
            }
            ExprKind::Binary { left, op, right } => {
                let lhs = self.operand_value(left)?;
                let rhs = self.operand_value(right)?;
                self.body.values.binary_folded(op, lhs, rhs, result_ty, tt)
            }
            ExprKind::Unary { op, expr: inner } => {
                if !op.is_pooled() {
                    return None;
                }
                let operand = self.operand_value(inner)?;
                self.body.values.unary_folded(op, operand, result_ty, tt)
            }
            ExprKind::Cast {
                expr: inner,
                target_type,
            } => {
                let operand = self.operand_value(inner)?;
                self.body.values.cast_folded(operand, target_type, tt)
            }
            _ => return None,
        };
        Some(v)
    }

    /// The [`ValueId`](ValueId) of an operand: the promoted value directly, or
    /// the skeleton expr's [`Engine::value`].
    pub fn operand_value(&mut self, op: Operand) -> Option<ValueId> {
        match op {
            Operand::Value(v) => Some(v),
            Operand::Expr(e) => self.value(e),
        }
    }

    /// Whether `local` is a parameter of the owning function.
    pub fn is_param(&self, local: u32) -> bool {
        self.params.contains(&local)
    }

    /// Every read whose reaching value the use site can re-emit, recovered by a
    /// scratch re-walk — the same splice-point growth `inline` uses, with no live
    /// rebuild. Covers a `Local` read of anything in `forwardable`, plus a
    /// `FieldAccess` under `include_fields`; being address-taken or
    /// `stores`-aliased disqualifies a local, being an aggregate does not.
    pub fn scoped_const_reads(
        &mut self,
        forwardable: &IndexSet<u32>,
        include_fields: bool,
    ) -> Vec<(ExprId, ValueId)> {
        if forwardable.is_empty() && !include_fields {
            return Vec::new();
        }
        let live_base = self.body.values.len() as u32;
        let mut scratch = self.body.values.clone();
        // The real alias sets, not a maximally-conservative `all`: with `all` as
        // `mut_escaped`, every call would bump every local to a fresh opaque
        // (`bump_call_effects`), destroying a local's reaching value across the
        // calls between its store and a later read. A SROA scalar is
        // non-escaping, so the real sets leave it untouched by calls — exactly
        // the forwarding we need to recover. The per-call verdicts are the real
        // ones for the same reason: a call this walk cannot call pure bumps
        // every escaped local's heap version, and a field read of one then
        // matches no store.
        let scoped = self.walk_body(&mut scratch);
        let vo = builder::reintern_scoped(
            scoped,
            &scratch,
            &mut self.body.values,
            live_base,
            self.type_table,
        );
        let mut fields_seen = 0;
        let mut fields_const = 0;
        let mut out = Vec::new();
        for (e, v) in vo {
            let is_field = matches!(self.body.exprs[e].kind, ExprKind::FieldAccess { .. });
            fields_seen += usize::from(is_field);
            if !builder::is_const_value(&self.body.values, v) {
                continue;
            }
            fields_const += usize::from(is_field);
            let keep = match &self.body.exprs[e].kind {
                ExprKind::Local { index, .. } => forwardable.contains(index),
                ExprKind::FieldAccess { .. } => include_fields,
                // A call reaches a constant only where the walk was taught the
                // builtin it is, and every one it was taught is pure — so the
                // call the constant replaces computes nothing else.
                ExprKind::Call { .. } => true,
                _ => false,
            };
            if keep {
                out.push((e, v));
            }
        }
        compiler_trace!(
            "vg_field",
            "scoped reads: {fields_const} of {fields_seen} field reads are const, {} kept",
            out.len()
        );
        out
    }

    /// A live-pool `FieldAccess` per field read, shared between exactly the
    /// reads a scratch re-walk proves see one load.
    ///
    /// The walk is an equivalence oracle, not a value source — its ids mean
    /// nothing in the live pool — so each class is re-minted over
    /// `canonical_local(i)`, sound only where `i` holds one value, at a version
    /// above `max_heap_version` so it cannot collide with an existing triple.
    pub fn scoped_field_values(&mut self) -> FieldValues {
        let mut scratch = self.body.values.clone();
        let scoped = self.walk_body(&mut scratch);
        // Collected before any live-pool mutation: `local_has_one_version`
        // borrows the engine.
        let mut classes: Vec<(ExprId, ValueId, u32, u32)> = Vec::new();
        for (e, sv) in scoped.values {
            let ExprKind::FieldAccess {
                expr: read_receiver,
                field_index: read_field,
                ..
            } = self.body.exprs[e].kind
            else {
                continue;
            };
            // The extractor re-emits a `StructGet` keyed by field index, which
            // a tuple receiver — where the index means an element — has no
            // re-emission for. Asked nowhere else.
            let ValueKind::FieldAccess {
                receiver,
                field_index,
                ..
            } = *scratch.kind(sv)
            else {
                continue;
            };
            let ValueKind::Opaque(o) = scratch.kind(receiver) else {
                continue;
            };
            let Some(i) = scratch.opaque_local(*o) else {
                continue;
            };
            // A read whose value was forwarded from another slot (`Node { at }.at`
            // is the earlier `cursor.next`) does not load that slot, so its
            // version says nothing about what the slot holds where it is pinned.
            if operand_local(self.body, read_receiver) != Some(i) || read_field != field_index {
                continue;
            }
            if !self.local_is_struct_typed(i) {
                continue;
            }
            classes.push((e, sv, i, field_index));
        }
        let mut found = FieldValues {
            stmt_entry_version: scoped.stmt_entry_version,
            ..FieldValues::default()
        };
        let mut minted: IndexMap<ValueId, ValueId> = IndexMap::default();
        let mut next_ver = self.body.values.max_heap_version().bump();
        for (e, sv, local, field_index) in classes {
            if !self.local_has_one_version(local) {
                continue;
            }
            let recv_ty = self.locals()[local as usize].type_id;
            let live = if let Some(&v) = minted.get(&sv) {
                v
            } else {
                let recv = self.body.values.canonical_local(local, recv_ty);
                let v = self.body.values.field_access(recv, field_index, next_ver);
                next_ver = next_ver.bump();
                minted.insert(sv, v);
                let walk_ver = match scratch.kind(sv) {
                    ValueKind::FieldAccess { heap_ver, .. } => *heap_ver,
                    _ => unreachable!("classes only holds FieldAccess values"),
                };
                found.walk_version.insert(v, walk_ver);
                v
            };
            found.reads.push((e, live));
        }
        found
    }

    /// A scratch walk of the whole body, its values living in `scratch`: which
    /// expressions see one value, and the version counter at each statement's
    /// entry. The ids mean nothing in the live pool.
    pub(crate) fn walk_body(&self, scratch: &mut ValuePool) -> builder::ScopedWalk {
        builder::walk_scoped(
            self.body,
            seeded(&self.params, self.seeds_params),
            &self.alias,
            self.type_table,
            builder::CallFacts {
                pure_builtin: self.pure_builtin_callees.unwrap_or(&NO_PURE_BUILTINS),
                pure: &self.pure_calls,
                receiver_immutable: &self.receiver_immutable_calls,
                ctfe_builtins: self.ctfe_builtins.unwrap_or(&NO_CTFE_BUILTINS),
                writes: &self.call_writes,
                fields: self.field_facts,
                param_fields: self.param_fields,
            },
            scratch,
        )
    }

    /// Drop the session's `&local` address-taken scan so the next
    /// [`Engine::body_address_taken`] recomputes it.
    pub fn invalidate_address_taken(&mut self) {
        self.body_address_taken = None;
    }

    /// The session's cached body scan for live `&local` / `&mut local`
    /// shapes. Rules that exclude such locals (`store_load_forward`, licm's
    /// arithmetic hoist) read this instead of rescanning.
    pub fn body_address_taken(&mut self) -> &IndexSet<u32> {
        if self.body_address_taken.is_none() {
            let mut set = IndexSet::default();
            self.body.collect_address_taken_locals(&mut set);
            // A copy is not attached until the edit minting it places it.
            for &[of, copy] in &self.copied_locals {
                if set.contains(&of) {
                    set.insert(copy);
                }
            }
            self.body_address_taken = Some(set);
        }
        self.body_address_taken.as_ref().unwrap()
    }

    /// Locals that escape by mutable reference — `&mut v`, a `&mut`-arg / `&mut
    /// self` call, or a `stores` stash — so a callee may mutate their fields.
    /// Set by [`Engine::set_alias_sets`]; a pass treating a field read as
    /// loop-/function-invariant must exclude these receivers.
    pub fn mut_escaped(&self) -> &IndexSet<u32> {
        &self.alias.mut_escaped
    }

    /// Locals another handle may reach, so a store through any handle may land
    /// in theirs. Set by [`Engine::set_alias_sets`].
    pub fn aliased(&self) -> &IndexSet<u32> {
        &self.alias.aliased
    }

    /// Have a scoped walk seed the parameters up front.
    pub fn seed_params(&mut self) {
        self.seeds_params = true;
    }

    /// Record the per-call verdicts a scoped walk reads.
    pub fn set_call_verdicts(
        &mut self,
        pure_calls: IndexSet<ExprId>,
        receiver_immutable_calls: IndexSet<ExprId>,
    ) {
        self.pure_calls = pure_calls;
        self.receiver_immutable_calls = receiver_immutable_calls;
    }

    /// Whether the call `e`'s callee cannot write through its receiver, as
    /// [`Self::set_call_verdicts`] recorded.
    pub fn is_receiver_immutable_call(&self, e: ExprId) -> bool {
        self.receiver_immutable_calls.contains(&e)
    }

    /// Record what each call may write behind a reference, for a scoped walk.
    pub fn set_call_writes(&mut self, call_writes: IndexMap<ExprId, ObjectTypes>) {
        self.call_writes = call_writes;
    }

    /// What the call `e` may write behind a reference, `None` where it may
    /// write any object.
    pub fn call_writes(&self, e: ExprId) -> Option<&ObjectTypes> {
        self.call_writes.get(&e)
    }

    /// Record the function's alias sets so a scoped walk invalidates field
    /// forwarding at the right granularity. Without it the walk treats every
    /// receiver as non-aliased — sound only when the function has no reference
    /// aliasing, so a pass that may see aliasing must supply it before it walks.
    pub fn set_alias_sets(&mut self, alias: AliasSets) {
        self.alias = alias;
    }

    /// Supply the panic / `unreachable` callee ids for `condition_implication`'s
    /// panic-block recognizer. See [`Engine::is_panic_callee`].
    pub fn set_panic_callee_ids(&mut self, ids: &'a IndexSet<FuncId>) {
        self.panic_callee_ids = Some(ids);
    }

    /// See [`Engine::is_quiet_callee`].
    pub fn set_quiet_callee_ids(&mut self, ids: &'a IndexSet<FuncId>) {
        self.quiet_callee_ids = Some(ids);
    }

    /// Whether a call to `func_id` either returns with nothing outside the
    /// program observing it, or traps having reported nothing but a failed
    /// contract. `false` when no set was supplied.
    pub fn is_quiet_callee(&self, func_id: FuncId) -> bool {
        self.quiet_callee_ids.is_some_and(|s| s.contains(&func_id))
    }

    /// Supply the pure-builtin callee ids so a scoped walk classifies a call's
    /// heap effect by `func_id`. See `Engine::pure_builtin_callees`.
    pub fn set_pure_builtin_callees(&mut self, ids: &'a IndexSet<FuncId>) {
        self.pure_builtin_callees = Some(ids);
    }

    /// Install what the whole package says of struct fields, before the first
    /// value query; `func` is the function this body is, if any.
    pub fn set_field_facts(&mut self, facts: &'a Arc<FieldFacts>, func: Option<FuncId>) {
        self.field_facts = Some(facts);
        self.param_fields = func.map_or(&[], |f| facts.param_fields(f));
        self.param_masks = func.map_or(&[], |f| facts.param_masks(f));
    }

    /// `(parameter, mask)`: every call passes the parameter a value in
    /// `0..=mask`, and the body never reassigns it.
    pub fn param_masks(&self) -> &'a [(u32, i64)] {
        self.param_masks
    }

    /// Install the sequence-builtin lookup, so `array_len` over an array the
    /// walk saw allocated folds to the length it was given. Without it the
    /// length stays opaque and every capacity guard survives.
    pub fn set_ctfe_builtins(&mut self, map: &'a CtfeBuiltinMap) {
        self.ctfe_builtins = Some(map);
    }

    /// Whether `func_id` is one of the supplied panic / `unreachable` callees.
    /// `false` when no set was supplied.
    pub fn is_panic_callee(&self, func_id: FuncId) -> bool {
        self.panic_callee_ids.is_some_and(|s| s.contains(&func_id))
    }

    /// Whether `func_id` is one of the supplied pure builtins, which write no
    /// heap. `false` when no set was supplied.
    pub fn is_pure_builtin_callee(&self, func_id: FuncId) -> bool {
        self.pure_builtin_callees
            .is_some_and(|s| s.contains(&func_id))
    }

    pub fn type_table(&self) -> &'a TypeTable {
        self.type_table
    }

    /// Report that this rewrite deleted the binding that defined `local`, so
    /// the session end can check no read of it survived.
    ///
    /// A rule must not run that check itself: `Body::surviving_read` walks the
    /// whole body, and per rule application that is quadratic — the cost that
    /// made one fixed-point iteration's `peephole` runs 4.9 s of a 9.5 s loop.
    /// Reporting here pays one walk per session instead, and keeps the audit
    /// independent of the use index and census memo the rewrite decided on.
    pub fn note_elided_local(&mut self, local: u32) {
        #[cfg(debug_assertions)]
        self.buf.elided_locals.push(local);
        #[cfg(not(debug_assertions))]
        let _ = local;
    }

    /// Whether `local` is **single-assignment** — bound once, never written again
    /// — which is what makes `ValuePool::canonical_local`'s one id per index
    /// denote one value. Holds per *execution* of the binding's scope, so a `let`
    /// in a loop body qualifies while naming its value across an iteration needs
    /// its own check (`materialise_point`'s refusal to place outside the loop).
    /// Read off the use index rather than `NirLocal::is_mut`, which a pass minting
    /// a temp sets by hand. `extract`'s `multi_version_locals` is this same
    /// predicate, so the value query and the freeze agree by construction.
    pub fn local_has_one_version(&mut self, local: u32) -> bool {
        let bound_once = match self.local_bindings(local) {
            // Nothing binds it: a parameter.
            0 => {
                self.params.contains(&local)
                    && self.locals().get(local as usize).is_some_and(|l| !l.is_mut)
            }
            1 => true,
            // `labeled_block_fusion` clones a block, `local_index` and all.
            _ => false,
        };
        bound_once
            && self
                .local_assigned_values(local)
                .is_some_and(|mut values| values.next().is_none())
    }

    /// How many `Let` statements and pattern bindings bind `local`.
    pub fn local_bindings(&self, local: u32) -> usize {
        self.local_uses(local).map_or(0, |u| {
            u.binders.iter().filter(|&&b| self.is_indexed(b)).count()
        })
    }

    /// Whether `local` holds a struct or a cell, looking through a reference.
    /// `false` for every other shape a `FieldAccess` can name — a tuple above
    /// all, whose field index means something else entirely.
    fn local_is_struct_typed(&self, local: u32) -> bool {
        let types = self.type_table;
        let Some(l) = self.locals.get(local as usize) else {
            return false;
        };
        let mut ty = l.type_id;
        loop {
            if types.cell_payload(ty).is_some() {
                return true;
            }
            match types.get(ty) {
                ResolvedType::Ref(inner) | ResolvedType::MutRef(inner) => ty = *inner,
                ResolvedType::Struct { .. } => return true,
                _ => return false,
            }
        }
    }

    /// Read-only view of the owning function's local list. Some rules
    /// (`labeled_block_fusion`) need to inspect existing locals' declared types
    /// (e.g. to confirm a pattern's payload binding slot matches the
    /// constructed payload's type).
    pub fn locals(&self) -> &[NirLocal] {
        self.locals
    }

    /// The name local `index` was allocated under.
    pub fn local_name(&self, index: u32) -> String {
        self.locals[index as usize].name.clone()
    }

    /// [`NirLocal::push_minted`] onto this function's locals: named by the index
    /// this step takes, never one a caller read earlier.
    pub fn alloc_minted_local(&mut self, what: &str, type_id: TypeId, is_mut: bool) -> u32 {
        NirLocal::push_minted(self.locals, what, type_id, is_mut)
    }

    /// Edit API: bind `value` to an immutable local minted as
    /// [`Self::alloc_minted_local`] does, returning the `let` and a read of it.
    /// The local carries the value to the read in place of the operand it
    /// came from, so the binding makes no value copy.
    pub fn bind_minted(
        &mut self,
        what: &str,
        value: Operand,
        type_id: TypeId,
        span: Span,
    ) -> (StmtId, ExprId) {
        let local_index = self.alloc_minted_local(what, type_id, false);
        let name = self.local_name(local_index);
        let bound = self.alloc_stmt(
            StmtKind::Let {
                name: name.clone(),
                local_index,
                is_mut: false,
                type_id,
                value: Some(value),
                skip_value_copy: true,
            },
            span,
        );
        let read = self.alloc_expr(
            ExprKind::Local {
                index: local_index,
                name,
            },
            type_id,
            span,
        );
        (bound, read)
    }

    /// Build the session's three indices — parent map, local use index, and
    /// post-order worklist seed — in one walk of the live tree. Not an arena
    /// scan: an orphan still referencing a live node would overwrite its parent
    /// edge. Parents and uses are recorded descending, the worklist ascending,
    /// so leaves fold before their contexts.
    fn build_indices(&mut self) {
        let mut stack = std::mem::take(&mut self.buf.walk_stack);
        let mut children = std::mem::take(&mut self.buf.walk_children);
        stack.clear();
        stack.push((NodeRef::Block(self.body.root()), false));
        while let Some((node, processed)) = stack.pop() {
            if processed {
                self.enqueue(node);
                continue;
            }
            stack.push((node, true));
            match node {
                NodeRef::Expr(id) => {
                    if let ExprKind::Local { index, .. } = &self.body.exprs[id].kind {
                        let index = *index;
                        self.buf.uses_entry(index).reads.push(id);
                    }
                }
                NodeRef::Stmt(id) => {
                    if let StmtKind::Let { local_index, .. } = &self.body.stmts[id].kind {
                        let index = *local_index;
                        // First in source order, not last. A local should have
                        // one `Let`, but cloning a block (`labeled_block_fusion`)
                        // copies `local_index` with it, and `def` feeds
                        // `extract`'s dominance gate — so pick explicitly rather
                        // than let the traversal direction decide.
                        let entry = self.buf.uses_entry(index);
                        entry.binders.push(node);
                        if entry.def.is_none() {
                            entry.def = Some(id);
                        }
                    }
                }
                // A pattern binding gets no `def` (the dominance gate wants a
                // statement) but still counts as a version.
                NodeRef::Pat(id) => {
                    if let PatKind::Binding { local_index, .. } = &self.body.pats[id].kind {
                        let index = *local_index;
                        self.buf.uses_entry(index).binders.push(node);
                    }
                }
                NodeRef::Block(_) => {}
            }
            children.clear();
            self.body.for_each_child(node, |c| children.push(c));
            for &child in &children {
                if let Some(prev) = self.buf.parent(child) {
                    panic!(
                        "[NIR engine] {child:?} has two live parents ({prev:?} and {node:?}): \
                         an edit shared a child id between two nodes — move the kind \
                         (`become_expr`), do not share ids"
                    );
                }
                self.buf.set_parent(child, Some(node));
            }
            for &child in children.iter().rev() {
                stack.push((child, false));
            }
        }
        self.buf.walk_stack = stack;
        self.buf.walk_children = children;
    }

    /// Whether `node` is reachable from the root. Every edit that drops a child
    /// clears its parent edge, so the edges alone answer; [`Engine::run`]
    /// asserts that they do.
    pub fn is_attached(&self, node: NodeRef) -> bool {
        self.topmost_ancestor(node) == NodeRef::Block(self.body.root())
    }

    /// Whether the use index counts `node`: it is in the body, or allocated
    /// this session and not placed yet. A node an edit dropped is neither,
    /// however deep under the dropped node it sits.
    fn is_indexed(&self, node: NodeRef) -> bool {
        let top = self.topmost_ancestor(node);
        top == NodeRef::Block(self.body.root()) || !self.buf.is_dropped(top)
    }

    /// `node`, or the farthest ancestor its parent edges reach.
    fn topmost_ancestor(&self, mut node: NodeRef) -> NodeRef {
        while let Some(parent) = self.parent_of(node) {
            node = parent;
        }
        node
    }

    /// [`Engine::is_attached`] answers as a walk of each parent's children
    /// from the root would. Checked once per run rather than per query: walking
    /// each ancestor's children at every pop cost a dev build of a large
    /// program 3% of its compile time.
    #[cfg(debug_assertions)]
    fn assert_attachment_held(&self) {
        let body = &self.body;
        let mut held = [
            vec![false; body.exprs.len()],
            vec![false; body.stmts.len()],
            vec![false; body.blocks.len()],
            vec![false; body.pats.len()],
        ];
        let slot = |node: NodeRef| match node {
            NodeRef::Expr(id) => (0, id.index()),
            NodeRef::Stmt(id) => (1, id.index()),
            NodeRef::Block(id) => (2, id.index()),
            NodeRef::Pat(id) => (3, id.index()),
        };
        let mut stack = vec![NodeRef::Block(body.root())];
        while let Some(node) = stack.pop() {
            let (arena, i) = slot(node);
            held[arena][i] = true;
            body.for_each_child(node, |child| {
                if self.parent_of(child) == Some(node) {
                    stack.push(child);
                }
            });
        }
        let nodes = (body.exprs.keys_with_orphans().map(NodeRef::Expr))
            .chain(body.stmts.keys_with_orphans().map(NodeRef::Stmt))
            .chain(body.blocks.keys_with_orphans().map(NodeRef::Block))
            .chain(body.pats.keys_with_orphans().map(NodeRef::Pat));
        for node in nodes {
            let (arena, i) = slot(node);
            assert!(
                held[arena][i] || !self.is_attached(node),
                "[NIR engine] {node:?} keeps a parent edge its parent dropped: an edit \
                 wrote the body outside the edit API"
            );
        }
    }

    /// Push a node onto the worklist unless it is already queued.
    pub fn enqueue(&mut self, node: NodeRef) {
        self.buf.enqueue(node);
    }

    /// Pop the next node to process, clearing its in-queue bit.
    pub fn pop(&mut self) -> Option<NodeRef> {
        let node = self.buf.worklist.pop_front()?;
        self.buf.set_queued(node, false);
        Some(node)
    }

    /// The parent of a node (the nearest id-bearing ancestor), or `None` for
    /// the body root.
    pub fn parent_of(&self, node: NodeRef) -> Option<NodeRef> {
        self.buf.parent(node)
    }

    fn local_uses(&self, local: u32) -> Option<&LocalUses> {
        self.buf.uses.get(local as usize)
    }

    /// Every `Local { index }` expression node naming `local`.
    pub fn local_reads(&self, local: u32) -> impl Iterator<Item = ExprId> + '_ {
        let reads = self.local_uses(local).map_or(&[][..], |u| &u.reads);
        reads
            .iter()
            .copied()
            .filter(|&read| self.is_indexed(NodeRef::Expr(read)))
    }

    /// The defining `Let` / `LetDestructure` statement of `local`, if any.
    pub fn local_def(&self, local: u32) -> Option<StmtId> {
        let uses = self.local_uses(local)?;
        let indexed = |stmt: &StmtId| self.is_indexed(NodeRef::Stmt(*stmt));
        uses.def.filter(indexed).or_else(|| {
            uses.binders.iter().find_map(|&binder| match binder {
                NodeRef::Stmt(stmt) => Some(stmt).filter(indexed),
                NodeRef::Pat(_) | NodeRef::Expr(_) | NodeRef::Block(_) => None,
            })
        })
    }

    /// How many reachable promoted operands read `local` — the half of a use
    /// census that lives in the value pool rather than the skeleton, so
    /// [`Engine::local_reads`] cannot see it. A rule deciding a local is unused,
    /// or comparing a whole-body tally against a scoped one, adds this in.
    ///
    /// Memoized for the session and filled on first ask, so a rule that never
    /// gets past its cheaper gates never pays the walk. The census answers for
    /// every local at once because the walk that produces it costs a whole body
    /// either way.
    pub fn promoted_read_count(&self, local: u32) -> usize {
        self.promoted_read_counts()
            .get(&local)
            .copied()
            .unwrap_or(0)
    }

    /// Whether any reachable promoted operand reads `local`
    /// ([`Engine::promoted_read_count`] as a predicate).
    pub fn reads_promoted_local(&self, local: u32) -> bool {
        self.promoted_read_count(local) > 0
    }

    /// Whether a node or a promoted operand outside `e` may name one of
    /// `locals`; nothing the body runs does where `e` is detached. The promoted
    /// census is an upper bound once an edit has run, so `true` may be wrong and
    /// `false` never is.
    pub fn may_name_outside(&self, e: ExprId, locals: &IndexSet<u32>) -> bool {
        let e = NodeRef::Expr(e);
        if !self.is_attached(e) {
            return false;
        }
        let named_outside = |&local: &u32| {
            self.local_reads(local)
                .any(|read| !self.lies_under(NodeRef::Expr(read), e))
        };
        if locals.iter().any(named_outside) {
            return true;
        }
        let mut outside: IndexMap<u32, usize> = locals
            .iter()
            .map(|&local| (local, self.promoted_read_count(local)))
            .filter(|&(_, count)| count > 0)
            .collect();
        if outside.is_empty() {
            return false;
        }
        let mut leaves = IndexSet::default();
        self.body.for_each_node_under(e, |node| {
            self.body.for_each_operand(node, |op| {
                let Some(v) = op.as_value() else {
                    return;
                };
                leaves.clear();
                self.body.values.collect_opaque_locals(v, &mut leaves);
                for local in &leaves {
                    if let Some(count) = outside.get_mut(local) {
                        *count -= 1;
                    }
                }
            });
        });
        outside.values().any(|&count| count > 0)
    }

    /// Whether `node` is `ancestor` or beneath it.
    fn lies_under(&self, node: NodeRef, ancestor: NodeRef) -> bool {
        let mut at = Some(node);
        while let Some(node) = at {
            if node == ancestor {
                return true;
            }
            at = self.parent_of(node);
        }
        false
    }

    fn promoted_read_counts(&self) -> &IndexMap<u32, usize> {
        self.promoted_reads
            .get_or_init(|| self.body.promoted_read_counts())
    }

    /// Record an operand this edit writes into the skeleton.
    ///
    /// A local-naming operand is *added* to the memoized census rather than
    /// dropping it. Nothing reports the operand that left, so the count is an
    /// upper bound from then on — and an upper bound is the safe direction: it
    /// keeps a binding alive, costing an elision and never correctness. Dropping
    /// instead is exact and costs a whole-body walk at the next query, per edit,
    /// which is what made the census 14 % of self CPU the moment local-naming
    /// operands became common.
    fn census_note_operand(&mut self, op: Operand) {
        if self.promoted_reads.get().is_none() {
            return;
        }
        match op {
            Operand::Value(v) => self.census_add_value(v),
            // An `Operand::Expr` attaches a subtree whose own operands may name
            // locals; the walk is over the subtree, not the body.
            Operand::Expr(e) => self.census_add_subtree(NodeRef::Expr(e)),
        }
    }

    /// Add every local named by a value under `node` to the census. Walks what
    /// [`Body::promoted_read_counts`] walks, so the memo can only over-count
    /// against a fresh census, never under.
    fn census_add_subtree(&mut self, node: NodeRef) {
        if self.promoted_reads.get().is_none() {
            return;
        }
        let mut values = Vec::new();
        self.body.for_each_node_under(node, |n| {
            self.body.for_each_operand(n, |op| {
                if let Some(v) = op.as_value() {
                    values.push(v);
                }
            });
        });
        for v in values {
            self.census_add_value(v);
        }
    }

    /// Add the locals `v` names to the memoized census.
    fn census_add_value(&mut self, v: ValueId) {
        if self.promoted_reads.get().is_none() || !self.body.values.names_a_local(v) {
            return;
        }
        let mut leaves = IndexSet::default();
        self.body.values.collect_opaque_locals(v, &mut leaves);
        let counts = self
            .promoted_reads
            .get_mut()
            .expect("checked above; `&mut self` bars a fill in between");
        for idx in leaves {
            *counts.entry(idx).or_default() += 1;
        }
    }

    /// Whether `mention` is the target slot (LHS place) of an `Assign`. Shared by
    /// the optimizer passes that must not treat a write place as a value read.
    pub(super) fn is_assign_target(&self, mention: ExprId) -> bool {
        self.assigned_value(mention).is_some()
    }

    /// The value the assignment whose target is `mention` stores.
    fn assigned_value(&self, mention: ExprId) -> Option<Operand> {
        let Some(NodeRef::Expr(parent)) = self.parent_of(NodeRef::Expr(mention)) else {
            return None;
        };
        let ExprKind::Assign { target, value } = &self.body.exprs[parent].kind else {
            return None;
        };
        (*target == mention).then_some(*value)
    }

    /// The value each assignment to `local` stores, or `None` where a write
    /// through a reference may store one no assignment shows.
    pub fn local_assigned_values(
        &mut self,
        local: u32,
    ) -> Option<impl Iterator<Item = Operand> + '_> {
        if self.body_address_taken().contains(&local) {
            return None;
        }
        let this = &*self;
        Some(
            this.local_reads(local)
                .filter_map(|m| this.assigned_value(m)),
        )
    }

    fn set_parent(&mut self, child: NodeRef, parent: Option<NodeRef>) {
        self.buf.set_parent(child, parent);
    }

    /// Clear the parent edge of each child `node` still owns, ahead of an edit
    /// that replaces its children; the edit re-parents the ones it keeps. A
    /// child already moved under another node keeps that edge.
    fn detach_children(&mut self, node: NodeRef) {
        let Self { body, buf, .. } = self;
        body.for_each_child(node, |c| {
            if buf.parent(c) == Some(node) {
                buf.drop_parent(c);
            }
        });
    }

    /// Edit API: rewrite every operand slot of `node` through `f`.
    ///
    /// For a pass rewriting a whole subtree's slots in one sweep (`licm`'s
    /// pre-header hoist). A promoted value carries no skeleton node, so there is
    /// no parent edge to move and nothing to enqueue — which is also why `f` may
    /// only rewrite one promoted value to another.
    pub fn map_operands(&mut self, node: NodeRef, f: &mut impl FnMut(Operand) -> Operand) {
        // Mapped on a read walk first: a mutable borrow counts as an edit, and
        // a caller may map a slot to itself, as a snapshot does.
        let mut mapped: Vec<Operand> = Vec::new();
        let mut moved = false;
        self.body.for_each_operand(node, |old| {
            let new = f(old);
            assert!(
                new == old || (new.as_expr().is_none() && old.as_expr().is_none()),
                "[NIR engine] map_operands({node:?}) moved a skeleton operand: installing \
                 one is a splice and replacing one orphans its subtree, and either way \
                 the parent map goes stale. Use `redirect_expr` / `replace_expr_kind`."
            );
            moved |= new != old;
            mapped.push(new);
        });
        if moved {
            let mut mapped = mapped.into_iter();
            self.body.for_each_operand_mut(node, |slot| {
                *slot = mapped.next().expect("both walks visit the same slots");
            });
        }
        self.census_add_subtree(node);
    }

    /// Edit API: redirect one operand slot of `node` holding the promoted value
    /// `from` to `new`, returning whether a slot changed. The `Operand::Value`
    /// twin of [`Engine::redirect_expr`], which keys on the `ExprId` a skeleton
    /// operand carries — a promoted value has none.
    ///
    /// One slot per call (see [`Body::replace_value_operand_once`]); loop until
    /// it returns `false` to cover a node that holds `from` twice.
    pub fn redirect_value_operand(&mut self, node: NodeRef, from: ValueId, new: Operand) -> bool {
        if !self.body.replace_value_operand_once(node, from, new) {
            return false;
        }
        self.census_note_operand(new);
        if let Operand::Expr(e) = new {
            self.set_parent(NodeRef::Expr(e), Some(node));
            self.enqueue(NodeRef::Expr(e));
        }
        self.enqueue(node);
        true
    }

    /// Edit API: rewrite an expression node's kind in place. The id is stable,
    /// so parent links and worklist entries survive. Keeps the use index
    /// coherent (if the node was / becomes a `Local`), detaches the old kind's
    /// id children and re-parents the new kind's, and re-enqueues the affected
    /// neighbourhood: the node's parent (its context may now reduce) and the
    /// new children.
    pub fn replace_expr_kind(&mut self, id: ExprId, new_kind: ExprKind) {
        // Drop the old `Local` mention, if any, from the use index.
        if let ExprKind::Local { index, .. } = &self.body.exprs[id].kind {
            let index = *index;
            if let Some(u) = self.buf.uses.get_mut(index as usize) {
                u.reads.retain(|&r| r != id);
            }
        }
        self.detach_children(NodeRef::Expr(id));
        self.body.exprs[id].kind = new_kind;
        self.census_add_subtree(NodeRef::Expr(id));
        // Register a new `Local` mention, if any.
        if let ExprKind::Local { index, .. } = &self.body.exprs[id].kind {
            let index = *index;
            self.buf.uses_entry(index).reads.push(id);
        }
        // Re-parent and re-enqueue the new kind's children.
        // `&self.body` for the walk, `&mut self.buf` for the writes: disjoint
        // fields, so no snapshot is needed to break the callback's borrow.
        let Self { body, buf, .. } = self;
        body.for_each_child(NodeRef::Expr(id), |c| {
            buf.set_parent(c, Some(NodeRef::Expr(id)));
            buf.enqueue(c);
        });
        // The enclosing context may now be reducible.
        if let Some(p) = self.parent_of(NodeRef::Expr(id)) {
            self.enqueue(p);
        }
    }

    /// Edit API: promote the folded constant subtree `id` to an `Operand::Value`
    /// in its parent. Interns `value` width-preserving
    /// (carrying `id`'s recorded type) and swaps the parent's `Operand::Expr(id)`
    /// slot to the promoted value. `id`'s node is left orphaned (later DCE'd); its
    /// own `Local` mention, if any, is dropped from the use index, matching
    /// [`Self::replace_expr_kind`]. Returns `false` (a no-op) when `id` has no
    /// parent, the parent references it through a non-operand slot, or `value` is
    /// an aggregate (the pool models pure scalars only) — the caller then keeps
    /// the skeleton form.
    pub fn replace_expr_with_value(&mut self, id: ExprId, value: Value) -> bool {
        // `null` and `()` are constants the pool can name, but promoting one is
        // an extraction question this path does not answer: `()` has no Wasm
        // representation at all. Keep the skeleton form.
        if !value.is_scalar() || matches!(value, Value::Null | Value::Unit) {
            return false;
        }
        let type_id = self.body.exprs[id].type_id;
        let vid = self
            .body
            .values
            .alloc_unshared(constant_kind(&value, type_id), type_id);
        self.redirect_expr(id, Operand::Value(vid))
    }

    /// Edit API: redirect `id`'s parent operand slot to `new`. Used to splice a promoted constant — or an existing
    /// sub-expression — into the position `id` occupies, orphaning `id`'s node.
    /// Returns `false` (a no-op) when `id` has no parent or the parent references
    /// it through a non-operand slot.
    pub fn redirect_expr(&mut self, id: ExprId, new: Operand) -> bool {
        let Some(parent) = self.parent_of(NodeRef::Expr(id)) else {
            return false;
        };
        if !self.body.replace_operand_to(parent, id, new) {
            return false;
        }
        self.census_note_operand(new);
        if let Operand::Expr(e) = new {
            self.set_parent(NodeRef::Expr(e), Some(parent));
            self.enqueue(NodeRef::Expr(e));
        }
        self.buf.drop_parent(NodeRef::Expr(id));
        self.enqueue(parent);
        true
    }

    /// Edit API: promote `src`'s content into `dst`, leaving `src` a dead `Unit`
    /// — the arena analogue of `*dst = *src` when a rewrite collapses a wrapper
    /// onto a node it contains (`{ expr; }` → `expr`). `dst`'s former subtree is
    /// dropped, and with it its mentions.
    pub fn become_expr(&mut self, dst: ExprId, src: ExprId) {
        if dst == src {
            return;
        }
        let moved = self.body.take_expr(src);
        let (type_id, span, src_kind) = (moved.type_id, moved.span, moved.kind);
        // `src` is now `Dead`; if it named a local, that mention belongs at
        // `dst` after the move, so drop it here — `replace_expr_kind` re-adds it
        // for `dst` when `src_kind` is itself a `Local`.
        if let ExprKind::Local { index, .. } = &src_kind {
            let index = *index;
            if let Some(u) = self.buf.uses.get_mut(index as usize) {
                u.reads.retain(|&r| r != src);
            }
        }
        self.body.exprs[dst].type_id = type_id;
        self.body.exprs[dst].span = span;
        self.replace_expr_kind(dst, src_kind);
    }

    /// Edit API: put `stmt` into `block` beside `anchor`, a statement of it.
    pub fn place_stmt(&mut self, block: BlockId, anchor: StmtId, beside: Beside, stmt: StmtId) {
        let mut stmts = self.body.blocks[block].stmts.clone();
        let at = stmts
            .iter()
            .position(|&s| s == anchor)
            .expect("the anchor is a statement of the block");
        match beside {
            Beside::Before => stmts.insert(at, stmt),
            Beside::After => stmts.insert(at + 1, stmt),
            Beside::Instead => stmts[at] = stmt,
        }
        self.set_block_stmts(block, stmts);
    }

    /// Edit API: replace a block's statement list. Re-parents the new
    /// statements to the block, re-enqueues them, the block, and the block's
    /// parent. Statements dropped from the list become unreachable (dead nodes
    /// are not freed mid-run; the arena → tree lowering only walks the live
    /// tree), and so leave the use index.
    pub fn set_block_stmts(&mut self, block: BlockId, stmts: Vec<StmtId>) {
        // Only a statement the block did not already hold can reach an operand
        // the census has not counted; the ones it keeps were counted when they
        // arrived. Adding just those keeps the walk proportional to the edit
        // rather than to the body, which is what dropping the memo costs.
        let arrived: Vec<StmtId> = if self.promoted_reads.get().is_some() {
            let held: IndexSet<StmtId> = self.body.blocks[block].stmts.iter().copied().collect();
            stmts
                .iter()
                .copied()
                .filter(|s| !held.contains(s))
                .collect()
        } else {
            Vec::new()
        };
        // A write marks the function changed for its memos, so an unchanged
        // list is not written back.
        if self.body.blocks[block].stmts != stmts {
            self.detach_children(NodeRef::Block(block));
            self.body.blocks[block].stmts = stmts;
        }
        for s in arrived {
            self.census_add_subtree(NodeRef::Stmt(s));
        }
        let kids = self.body.blocks[block].stmts.clone();
        for s in &kids {
            self.set_parent(NodeRef::Stmt(*s), Some(NodeRef::Block(block)));
        }
        for s in &kids {
            self.enqueue(NodeRef::Stmt(*s));
        }
        self.enqueue(NodeRef::Block(block));
        if let Some(p) = self.parent_of(NodeRef::Block(block)) {
            self.enqueue(p);
        }
    }

    /// Edit API: allocate a fresh expression node. Sets the parent of its id
    /// children, registers a `Local` mention, and enqueues it (and its
    /// children) so a freshly built subtree is visited.
    pub fn alloc_expr(&mut self, kind: ExprKind, type_id: TypeId, span: Span) -> ExprId {
        let id = self.body.exprs.push(ExprNode {
            kind,
            type_id,
            span,
        });
        // A fresh node is detached, so its operands are not reachable and the
        // census does not count them. The attach that reaches it does.
        self.buf.note_alloc(NodeRef::Expr(id));
        let Self { body, buf, .. } = self;
        body.for_each_child(NodeRef::Expr(id), |c| {
            buf.set_parent(c, Some(NodeRef::Expr(id)));
        });
        if let ExprKind::Local { index, .. } = &self.body.exprs[id].kind {
            let index = *index;
            self.buf.uses_entry(index).reads.push(id);
        }
        self.enqueue(NodeRef::Expr(id));
        id
    }

    /// Edit API: intern a fresh constant value into the function's pool and
    /// return it as an `Operand::Value`. For passes
    /// that synthesize a constant in an operand position (a method arg, an
    /// assigned value) without a source node.
    pub fn const_operand(&mut self, kind: ValueKind, type_id: TypeId) -> Operand {
        Operand::Value(self.body.values.alloc_unshared(kind, type_id))
    }

    /// Edit API: allocate a fresh statement node.
    pub fn alloc_stmt(&mut self, kind: StmtKind, span: Span) -> StmtId {
        let id = self.body.stmts.push(StmtNode { kind, span });
        self.buf.note_alloc(NodeRef::Stmt(id));
        let Self { body, buf, .. } = self;
        body.for_each_child(NodeRef::Stmt(id), |c| {
            buf.set_parent(c, Some(NodeRef::Stmt(id)));
        });
        if let StmtKind::Let { local_index, .. } = &self.body.stmts[id].kind {
            let index = *local_index;
            let entry = self.buf.uses_entry(index);
            entry.binders.push(NodeRef::Stmt(id));
            entry.def = Some(id);
        }
        self.enqueue(NodeRef::Stmt(id));
        id
    }

    /// Edit API: allocate a fresh block node from a statement list.
    pub fn alloc_block(&mut self, stmts: Vec<StmtId>, span: Span) -> BlockId {
        let id = self.body.blocks.push(BlockNode { stmts, span });
        self.buf.note_alloc(NodeRef::Block(id));
        // The block is unreachable until something names it, but its statements
        // may already carry counted operands; adding here is the upper bound the
        // census keeps, and the attach that reaches this block adds nothing new.
        self.census_add_subtree(NodeRef::Block(id));
        let kids: Vec<StmtId> = self.body.blocks[id].stmts.clone();
        for s in kids {
            self.set_parent(NodeRef::Stmt(s), Some(NodeRef::Block(id)));
        }
        self.enqueue(NodeRef::Block(id));
        id
    }

    /// Edit API: allocate a fresh pattern node.
    pub fn alloc_pat(&mut self, kind: PatKind, span: Span) -> PatId {
        let binds = if let PatKind::Binding { local_index, .. } = &kind {
            Some(*local_index)
        } else {
            None
        };
        let id = self.body.pats.push(PatNode { kind, span });
        self.buf.note_alloc(NodeRef::Pat(id));
        if let Some(local) = binds {
            self.buf.uses_entry(local).binders.push(NodeRef::Pat(id));
        }
        let Self { body, buf, .. } = self;
        body.for_each_child(NodeRef::Pat(id), |c| {
            buf.set_parent(c, Some(NodeRef::Pat(id)));
        });
        self.enqueue(NodeRef::Pat(id));
        id
    }

    /// Deep-copy the expression subtree rooted at `id` into fresh arena nodes,
    /// returning the new root. Needed when a rewrite must duplicate a subtree
    /// it cannot share — the arena is a tree (one parent per node), so two
    /// references to one id would break the parent invariant.
    pub fn clone_expr(&mut self, id: ExprId) -> ExprId {
        SubtreeCopy::clone_expr(self, id)
    }

    /// [`Engine::clone_expr`] of a skeleton operand; a promoted value is
    /// immutable and serves both uses as it is.
    pub fn clone_operand(&mut self, op: Operand) -> Operand {
        SubtreeCopy::clone_operand(self, op)
    }

    /// Deep-copy the block subtree rooted at `id` into fresh arena nodes,
    /// returning the new root. Every nested node goes through the engine's
    /// `alloc_*`, so the new subtree is fully registered in the parent map and
    /// use index. Needed for rewrites like `labeled_block_fusion` that splice
    /// cloned THEN/ELSE branches at each break site of an LB.
    pub fn clone_block(&mut self, id: BlockId) -> BlockId {
        SubtreeCopy::clone_block(self, id)
    }

    /// [`Engine::clone_block`], each local `renames` names bound and read in
    /// the copy as its fresh counterpart. Two copies that bind one local leave
    /// it with two versions, which every single-version rewrite declines.
    pub fn clone_block_renaming(&mut self, id: BlockId, renames: IndexMap<u32, u32>) -> BlockId {
        assert!(
            self.clone_renames.is_empty(),
            "clones do not nest a renaming"
        );
        self.clone_renames = renames;
        let block = self.clone_block(id);
        self.clone_renames.clear();
        block
    }

    /// A fresh local typed as `of`, for a copy of what binds it.
    pub fn alloc_local_like(&mut self, of: u32) -> u32 {
        let NirLocal {
            name,
            type_id,
            is_mut,
        } = self.locals[of as usize].clone();
        let fresh = self.alloc_minted_local(copied_local_what(&name), type_id, is_mut);
        self.copied_locals.push([of, fresh]);
        if let Some(set) = self.body_address_taken.as_mut()
            && set.contains(&of)
        {
            set.insert(fresh);
        }
        fresh
    }

    /// Each `[original, copy]` [`Engine::alloc_local_like`] minted.
    pub fn copied_locals(&self) -> &[[u32; 2]] {
        &self.copied_locals
    }

    /// Drive the worklist to a local fixed point with `rules`. Pops a node,
    /// tries the rules in priority order; the first that reports a change
    /// re-processes the node (its kind may now match a different rule). Edits
    /// re-enqueue the affected neighbourhood, so a node is revisited only when
    /// something near it changed. Returns `true` if any rule fired, so a
    /// caller threading the legacy global fixed-point's "changed" flag stays
    /// accurate.
    pub fn run(&mut self, rules: &[&dyn Rule]) -> bool {
        let mut any = false;
        while let Some(node) = self.pop() {
            // A rule reads the live body's indices, so at a detached node it
            // would rewrite the live body from a site they never counted: a
            // clone left behind shares its locals with the live copy.
            if !self.is_attached(node) {
                continue;
            }
            loop {
                let mut changed = false;
                for rule in rules {
                    let fired = match node {
                        NodeRef::Expr(id) => rule.apply_expr(self, id),
                        NodeRef::Block(id) => rule.apply_block(self, id),
                        NodeRef::Stmt(_) | NodeRef::Pat(_) => false,
                    };
                    self.buf.drop_unplaced();
                    if fired {
                        changed = true;
                        any = true;
                        break;
                    }
                }
                if !changed {
                    break;
                }
            }
        }
        #[cfg(debug_assertions)]
        self.assert_attachment_held();
        #[cfg(debug_assertions)]
        if let Some(local) = self.body.surviving_read(&self.buf.elided_locals) {
            panic!(
                "[NIR engine] a rule reported eliding local {local}, but a reachable \
                 read of it survived this session — the binding it named is gone and \
                 that read now has no definition. The reporting rules are \
                 `elide_local`, `labeled_block_fusion` and `copy_prop`."
            );
        }
        // The census is an upper bound, not an equality: an operand that leaves
        // the body is never subtracted (see `census_note_operand`). Under-count
        // is the direction that miscompiles — `elide_local` would delete a
        // binding the value pool still reads — so that is what this checks.
        debug_assert!(
            self.promoted_reads.get().is_none_or(|memo| {
                self.body
                    .promoted_read_counts()
                    .iter()
                    .all(|(idx, fresh)| memo.get(idx).copied().unwrap_or(0) >= *fresh)
            }),
            "[NIR engine] the promoted-read census counts fewer reads of a local \
             than a fresh walk finds, so an edit added one without reporting it. \
             Every mutating edit calls `census_note_*`, and a rule writes operands \
             through `Engine`, never `engine.body`. Unreported, `elide_local` \
             deletes a binding the value pool still reads."
        );
        any
    }
}

/// A single-node local rewrite. The engine applies rules at a node when it is
/// popped from the worklist or re-enqueued after a neighbouring change. A rule
/// overrides whichever entry point(s) it needs; the rest default to a no-op.
pub trait Rule {
    /// Try to rewrite the expression node `id`; return `true` if it changed.
    /// Most peephole rewrites are expression-typed.
    fn apply_expr(&self, engine: &mut Engine, id: ExprId) -> bool {
        let _ = (engine, id);
        false
    }

    /// Try to rewrite the block node `id` — a statement-list rewrite that
    /// splices in, drops, or reorders statements; return `true` if it changed.
    fn apply_block(&self, engine: &mut Engine, id: BlockId) -> bool {
        let _ = (engine, id);
        false
    }
}

/// The type table of the unit tests that build an engine over a hand-built body.
#[cfg(test)]
pub(crate) static TEST_TYPES: std::sync::LazyLock<TypeTable> =
    std::sync::LazyLock::new(TypeTable::new);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::const_eval::Value;
    use crate::nir::{NirBinaryOp, NirUnaryOp};
    use crate::nir_arena::{BlockNode, ExprNode, StmtNode};
    use crate::primitive::PrimitiveType;
    use crate::type_table::TypeTable;
    use Span;
    use std::assert_matches;

    /// Build a `Body` whose root block holds the statements `build` produces.
    fn mk_body(build: impl FnOnce(&mut Body) -> Vec<StmtId>) -> Body {
        let mut body = Body::empty();
        let stmts = build(&mut body);
        body.push_root(BlockNode {
            stmts,
            span: Span::default(),
        });
        body
    }

    fn e(body: &mut Body, kind: ExprKind) -> ExprId {
        body.exprs.push(ExprNode {
            kind,
            type_id: TypeTable::UNIT,
            span: Span::default(),
        })
    }
    fn lit(body: &mut Body, n: u64) -> Operand {
        Operand::Value(
            body.values
                .alloc_unshared(ValueKind::Int(n, TypeTable::I32), TypeTable::I32),
        )
    }
    fn bin(
        body: &mut Body,
        left: impl Into<Operand>,
        op: NirBinaryOp,
        right: impl Into<Operand>,
    ) -> ExprId {
        e(
            body,
            ExprKind::Binary {
                left: left.into(),
                op,
                right: right.into(),
            },
        )
    }
    fn local0(body: &mut Body) -> ExprId {
        e(
            body,
            ExprKind::Local {
                index: 0,
                name: "x".to_string(),
            },
        )
    }
    fn s(body: &mut Body, kind: StmtKind) -> StmtId {
        body.stmts.push(StmtNode {
            kind,
            span: Span::default(),
        })
    }
    fn let_x(body: &mut Body, value: ExprId, is_mut: bool) -> StmtId {
        s(
            body,
            StmtKind::Let {
                name: "x".to_string(),
                local_index: 0,
                is_mut,
                type_id: TypeTable::UNIT,
                value: Some(value.into()),
                skip_value_copy: false,
            },
        )
    }
    fn ret_x(body: &mut Body) -> StmtId {
        let xref = local0(body);
        s(
            body,
            StmtKind::Return {
                value: Some(xref.into()),
            },
        )
    }

    /// `{ let x = 1 + 2; return x; }`
    fn sample_body() -> Body {
        mk_body(|b| {
            let one = lit(b, 1);
            let two = lit(b, 2);
            let add = bin(b, one, NirBinaryOp::Add, two);
            let let_stmt = let_x(b, add, false);
            let ret = ret_x(b);
            vec![let_stmt, ret]
        })
    }

    /// A copy of a local whose address is taken has its address taken too, in
    /// a scan taken before the copy is placed and in one taken after.
    #[test]
    fn a_copy_of_an_address_taken_local_is_address_taken() {
        let mut body = mk_body(|b| {
            let x = local0(b);
            let r = e(
                b,
                ExprKind::Unary {
                    op: NirUnaryOp::MutRef,
                    expr: x.into(),
                },
            );
            vec![s(b, StmtKind::Expr(r.into()))]
        });
        let mut buf = EngineBuffers::default();
        let mut locals = Tracked::new(vec![NirLocal {
            name: "x".to_string(),
            type_id: TypeTable::I32,
            is_mut: true,
        }]);
        let mut eng = Engine::new(&mut body, &mut buf, &mut locals, &[], &TEST_TYPES);
        assert!(eng.body_address_taken().contains(&0));
        let cached = eng.alloc_local_like(0);
        assert!(eng.body_address_taken().contains(&cached));
        eng.invalidate_address_taken();
        let rescanned = eng.alloc_local_like(0);
        assert!(eng.body_address_taken().contains(&cached));
        assert!(eng.body_address_taken().contains(&rescanned));
    }

    /// A pattern binding an edit allocates is a version of its local, as one
    /// the body held from the start is.
    #[test]
    fn an_allocated_pattern_binding_is_a_second_version() {
        let mut body = sample_body();
        let mut buf = EngineBuffers::default();
        let mut locals = Tracked::new(Vec::new());
        let mut eng = Engine::new(&mut body, &mut buf, &mut locals, &[], &TEST_TYPES);
        assert_eq!(eng.local_bindings(0), 1);
        eng.alloc_pat(
            PatKind::Binding {
                name: "x".to_string(),
                local_index: 0,
                type_id: TypeTable::UNIT,
            },
            Span::default(),
        );
        assert_eq!(eng.local_bindings(0), 2);
    }

    #[test]
    fn use_index_tracks_def_and_reads() {
        let mut body = sample_body();
        let mut __buf_eng = EngineBuffers::default();
        let mut __locals_eng = Tracked::new(Vec::new());
        let eng = Engine::new(
            &mut body,
            &mut __buf_eng,
            &mut __locals_eng,
            &[],
            &TEST_TYPES,
        );
        // local 0 is read once (the `return x`) and defined once (the `let`).
        assert_eq!(eng.local_reads(0).count(), 1);
        assert!(eng.local_def(0).is_some());
    }

    /// A rule that reports eliding a local whose read is still reachable is a
    /// rewrite that deleted a binding out from under a live read. The session
    /// end catches it, so no rule has to walk the body per application.
    #[test]
    #[should_panic(expected = "reported eliding local 0")]
    #[cfg(debug_assertions)]
    fn elided_local_with_a_surviving_read_trips_the_session_audit() {
        let mut body = sample_body();
        let mut __buf_eng = EngineBuffers::default();
        let mut __locals_eng = Tracked::new(Vec::new());
        let mut eng = Engine::new(
            &mut body,
            &mut __buf_eng,
            &mut __locals_eng,
            &[],
            &TEST_TYPES,
        );
        // `sample_body` still contains `return x`, so claiming local 0 was
        // elided is exactly the bug the audit exists to catch.
        eng.note_elided_local(0);
        eng.run(&[]);
    }

    /// The audit is scoped to what a rule actually reported, so an untouched
    /// local — read or not — never trips it.
    #[test]
    fn an_unreported_local_never_trips_the_session_audit() {
        let mut body = sample_body();
        let mut __buf_eng = EngineBuffers::default();
        let mut __locals_eng = Tracked::new(Vec::new());
        let mut eng = Engine::new(
            &mut body,
            &mut __buf_eng,
            &mut __locals_eng,
            &[],
            &TEST_TYPES,
        );
        eng.run(&[]);
    }

    #[test]
    fn parents_link_children_to_their_node() {
        let mut body = sample_body();
        let root = body.root();
        let mut __buf_eng = EngineBuffers::default();
        let mut __locals_eng = Tracked::new(Vec::new());
        let eng = Engine::new(
            &mut body,
            &mut __buf_eng,
            &mut __locals_eng,
            &[],
            &TEST_TYPES,
        );
        // Every statement of the root block has the root block as its parent.
        for &s in &eng.body.blocks[root].stmts {
            assert_eq!(eng.parent_of(NodeRef::Stmt(s)), Some(NodeRef::Block(root)));
        }
        // The root block itself has no parent.
        assert_eq!(eng.parent_of(NodeRef::Block(root)), None);
        // Every expr's parent is set (none is orphaned except via the root).
        for id in eng.body.exprs.keys_with_orphans() {
            assert!(eng.parent_of(NodeRef::Expr(id)).is_some());
        }
    }

    /// Demo rule: fold `Binary(IntLiteral, Add|Mul, IntLiteral)` to a literal.
    /// Exercises the full engine loop (worklist + rule dispatch + edit API +
    /// parent re-enqueue) without depending on `niri`.
    struct FoldAddMulConst;
    impl Rule for FoldAddMulConst {
        fn apply_expr(&self, e: &mut Engine, id: ExprId) -> bool {
            let (op, l, r) = match &e.body.exprs[id].kind {
                ExprKind::Binary { left, op, right } => (*op, *left, *right),
                _ => return false,
            };
            let (Some(lv), Some(rv)) = (e.body.operand_const_int(l), e.body.operand_const_int(r))
            else {
                return false;
            };
            let v = match op {
                NirBinaryOp::Add => lv.wrapping_add(rv),
                NirBinaryOp::Mul => lv.wrapping_mul(rv),
                _ => return false,
            };
            // Promote the folded scalar into the parent operand slot.
            e.replace_expr_with_value(
                id,
                Value::Int {
                    value: v,
                    prim: PrimitiveType::I32,
                },
            )
        }
    }

    /// `{ let x = (1 + 2) * 4; return x; }` folds to `let x = 12;`.
    #[test]
    fn engine_folds_nested_arith_bottom_up() {
        let mut body = mk_body(|b| {
            let one = lit(b, 1);
            let two = lit(b, 2);
            let inner = bin(b, one, NirBinaryOp::Add, two);
            let four = lit(b, 4);
            let outer = bin(b, inner, NirBinaryOp::Mul, four);
            let let_stmt = let_x(b, outer, false);
            vec![let_stmt]
        });
        {
            let mut __buf_eng = EngineBuffers::default();
            let mut __locals_eng = Tracked::new(Vec::new());
            let mut eng = Engine::new(
                &mut body,
                &mut __buf_eng,
                &mut __locals_eng,
                &[],
                &TEST_TYPES,
            );
            eng.run(&[&FoldAddMulConst]);
        }
        // The let's value is now the promoted constant 12.
        let root = body.root();
        let s0 = body.blocks[root].stmts[0];
        let StmtKind::Let { value, .. } = &body.stmts[s0].kind else {
            panic!("expected let");
        };
        let Some(Operand::Value(v)) = value else {
            panic!("expected folded constant operand, got {value:?}");
        };
        assert_matches!(body.values.kind(*v), ValueKind::Int(12, _));
    }

    #[test]
    fn clone_expr_deep_copies_into_fresh_nodes() {
        // `{ let x = 1 + 2; return x; }`; clone the `1 + 2` subtree.
        let mut body = sample_body();
        let root = body.root();
        let s0 = body.blocks[root].stmts[0];
        let StmtKind::Let { value, .. } = &body.stmts[s0].kind else {
            panic!("expected let");
        };
        let original = value.and_then(Operand::as_expr).unwrap();
        let (orig_left, orig_right) = match &body.exprs[original].kind {
            ExprKind::Binary { left, right, .. } => (*left, *right),
            other => panic!("expected Binary, got {other:?}"),
        };
        let before = body.exprs.len();
        let clone = {
            let mut __buf_eng = EngineBuffers::default();
            let mut __locals_eng = Tracked::new(Vec::new());
            let mut eng = Engine::new(
                &mut body,
                &mut __buf_eng,
                &mut __locals_eng,
                &[],
                &TEST_TYPES,
            );
            eng.clone_expr(original)
        };
        // Only the Binary node is copied: its `1` and `2` are pure-value operands
        // (immutable pool values), shared by the clone, not deep-copied.
        assert_eq!(body.exprs.len(), before + 1);
        assert_ne!(clone, original);
        let (new_left, new_right) = match &body.exprs[clone].kind {
            ExprKind::Binary { left, right, .. } => (*left, *right),
            other => panic!("expected cloned Binary, got {other:?}"),
        };
        assert_eq!(new_left, orig_left);
        assert_eq!(new_right, orig_right);
    }

    /// Demo block rule: drop every `()`-valued expression statement from a
    /// block. Exercises `apply_block` dispatch and the `set_block_stmts` edit.
    struct DropUnitStmts;
    impl Rule for DropUnitStmts {
        fn apply_block(&self, e: &mut Engine, id: BlockId) -> bool {
            let stmts = e.body.blocks[id].stmts.clone();
            let kept: Vec<StmtId> = stmts
                .iter()
                .copied()
                .filter(|s| {
                    !matches!(&e.body.stmts[*s].kind,
                        StmtKind::Expr(op) if op.as_value().is_some_and(|v| matches!(e.body.values.kind(v), ValueKind::Unit)))
                })
                .collect();
            if kept.len() == stmts.len() {
                return false;
            }
            e.set_block_stmts(id, kept);
            true
        }
    }

    /// `{ let x = 1 + 2; (); return x; }` drops the bare `()` statement.
    #[test]
    fn block_rule_splices_statement_list() {
        let mut body = mk_body(|b| {
            let one = lit(b, 1);
            let two = lit(b, 2);
            let add = bin(b, one, NirBinaryOp::Add, two);
            let let_stmt = let_x(b, add, false);
            let unit = Operand::Value(b.values.alloc_unshared(ValueKind::Unit, TypeTable::UNIT));
            let unit_stmt = s(b, StmtKind::Expr(unit));
            let ret = ret_x(b);
            vec![let_stmt, unit_stmt, ret]
        });
        let root = body.root();
        assert_eq!(body.blocks[root].stmts.len(), 3);
        {
            let mut __buf_eng = EngineBuffers::default();
            let mut __locals_eng = Tracked::new(Vec::new());
            let mut eng = Engine::new(
                &mut body,
                &mut __buf_eng,
                &mut __locals_eng,
                &[],
                &TEST_TYPES,
            );
            assert!(eng.run(&[&DropUnitStmts]));
        }
        // The `()` statement is gone; the `let` and `return` remain in order.
        let kept = &body.blocks[root].stmts;
        assert_eq!(kept.len(), 2);
        assert_matches!(body.stmts[kept[0]].kind, StmtKind::Let { .. });
        assert_matches!(body.stmts[kept[1]].kind, StmtKind::Return { .. });
    }

    /// Drops the block's `let`, leaving its value on the worklist as a rule
    /// that detaches a subtree leaves what it had queued.
    struct DetachLet;
    impl Rule for DetachLet {
        fn apply_block(&self, e: &mut Engine, id: BlockId) -> bool {
            let mut stmts = e.body.blocks[id].stmts.clone();
            let Some(at) = stmts
                .iter()
                .position(|s| matches!(e.body.stmts[*s].kind, StmtKind::Let { .. }))
            else {
                return false;
            };
            let StmtKind::Let {
                value: Some(Operand::Expr(value)),
                ..
            } = e.body.stmts[stmts[at]].kind
            else {
                unreachable!("the sample binds an expression");
            };
            stmts.remove(at);
            e.set_block_stmts(id, stmts);
            e.enqueue(NodeRef::Expr(value));
            true
        }
    }

    struct SeenExprs(std::cell::RefCell<Vec<ExprId>>);
    impl Rule for SeenExprs {
        fn apply_expr(&self, _: &mut Engine, id: ExprId) -> bool {
            self.0.borrow_mut().push(id);
            false
        }
    }

    /// A detached node is garbage. A rule there reads the live body's indices
    /// and would rewrite the live body from a site they never counted.
    #[test]
    fn no_rule_runs_at_a_detached_node() {
        let mut body = sample_body();
        let root = body.root();
        let StmtKind::Let {
            value: Some(Operand::Expr(add)),
            ..
        } = body.stmts[body.blocks[root].stmts[0]].kind
        else {
            panic!("expected let");
        };
        let seen = SeenExprs(std::cell::RefCell::default());
        {
            let mut buf = EngineBuffers::default();
            let mut locals = Tracked::new(Vec::new());
            let mut eng = Engine::new(&mut body, &mut buf, &mut locals, &[], &TEST_TYPES);
            assert!(eng.run(&[&DetachLet, &seen]));
        }
        let visits = seen.0.borrow().iter().filter(|&&id| id == add).count();
        assert_eq!(visits, 1, "only the visit before the `let` was dropped");
    }

    #[test]
    fn a_bare_assign_target_is_no_read() {
        // `{ let x = 1 + 2; x = 7; }` — local 0 is written but never read: its
        // only mention is the assign target.
        let mut body = mk_body(|b| {
            let one = lit(b, 1);
            let two = lit(b, 2);
            let add = bin(b, one, NirBinaryOp::Add, two);
            let let_stmt = let_x(b, add, true);
            let target = local0(b);
            let seven = lit(b, 7);
            let assign = e(
                b,
                ExprKind::Assign {
                    target,
                    value: seven,
                },
            );
            let assign_stmt = s(b, StmtKind::Expr(assign.into()));
            vec![let_stmt, assign_stmt]
        });
        let mut __buf_eng = EngineBuffers::default();
        let mut __locals_eng = Tracked::new(Vec::new());
        let eng = Engine::new(
            &mut body,
            &mut __buf_eng,
            &mut __locals_eng,
            &[],
            &TEST_TYPES,
        );
        let is_read = |eng: &Engine| {
            eng.local_reads(0)
                .any(|mention| !eng.is_assign_target(mention))
        };
        assert!(!is_read(&eng));

        // The same body with a trailing `return x` makes local 0 read.
        let mut body2 = mk_body(|b| {
            let one = lit(b, 1);
            let two = lit(b, 2);
            let add2 = bin(b, one, NirBinaryOp::Add, two);
            let let2 = let_x(b, add2, true);
            let ret = ret_x(b);
            vec![let2, ret]
        });
        let mut __buf_eng2 = EngineBuffers::default();
        let mut __locals_eng2 = Tracked::new(Vec::new());
        let eng2 = Engine::new(
            &mut body2,
            &mut __buf_eng2,
            &mut __locals_eng2,
            &[],
            &TEST_TYPES,
        );
        assert!(is_read(&eng2));
    }

    #[test]
    fn become_expr_moves_node_and_updates_use_index() {
        // `{ x; 1 + 2; }` — promote the `x` local read into the `1 + 2` node.
        let mut body = mk_body(|b| {
            let lx = local0(b);
            let s_x = s(b, StmtKind::Expr(lx.into()));
            let one = lit(b, 1);
            let two = lit(b, 2);
            let add = bin(b, one, NirBinaryOp::Add, two);
            let s_add = s(b, StmtKind::Expr(add.into()));
            vec![s_x, s_add]
        });
        let root = body.root();
        let StmtKind::Expr(Operand::Expr(lx)) = body.stmts[body.blocks[root].stmts[0]].kind else {
            panic!("expected expr stmt");
        };
        let StmtKind::Expr(Operand::Expr(add)) = body.stmts[body.blocks[root].stmts[1]].kind else {
            panic!("expected expr stmt");
        };
        {
            let mut __buf_eng = EngineBuffers::default();
            let mut __locals_eng = Tracked::new(Vec::new());
            let mut eng = Engine::new(
                &mut body,
                &mut __buf_eng,
                &mut __locals_eng,
                &[],
                &TEST_TYPES,
            );
            // Before: local 0 is read only by the `x` node.
            assert_eq!(eng.local_reads(0).collect::<Vec<_>>(), [lx]);
            eng.become_expr(add, lx);
            // After: `add` now holds the local read; `lx` is dead and dropped,
            // and the use index tracks the read at its new home.
            assert_matches!(eng.body.exprs[add].kind, ExprKind::Local { index: 0, .. });
            assert_matches!(eng.body.exprs[lx].kind, ExprKind::Dead);
            assert_eq!(eng.local_reads(0).collect::<Vec<_>>(), [add]);
        }
    }

    /// A subtree an edit drops takes its mentions out of the use index, however
    /// deep they sit: a stale one would read as a second version or a second read.
    #[test]
    fn a_dropped_subtree_leaves_the_use_index() {
        // `{ let x = 1; x + 2; }`
        let mut body = mk_body(|b| {
            let one = lit(b, 1);
            let init = e(
                b,
                ExprKind::Cast {
                    expr: one,
                    target_type: TypeTable::I32,
                },
            );
            let let_stmt = let_x(b, init, false);
            let lx = local0(b);
            let two = lit(b, 2);
            let add = bin(b, lx, NirBinaryOp::Add, two);
            let s_add = s(b, StmtKind::Expr(add.into()));
            vec![let_stmt, s_add]
        });
        let root = body.root();
        let StmtKind::Expr(Operand::Expr(add)) = body.stmts[body.blocks[root].stmts[1]].kind else {
            panic!("expected expr stmt");
        };
        let mut __buf_eng = EngineBuffers::default();
        let mut __locals_eng = Tracked::new(vec![NirLocal::synth(0, TypeTable::I32, false)]);
        let mut eng = Engine::new(
            &mut body,
            &mut __buf_eng,
            &mut __locals_eng,
            &[],
            &TEST_TYPES,
        );
        assert_eq!(eng.local_reads(0).count(), 1);
        assert!(eng.replace_expr_with_value(
            add,
            Value::Int {
                value: 3,
                prim: PrimitiveType::I32,
            },
        ));
        assert_eq!(eng.local_reads(0).count(), 0);

        assert_eq!(eng.local_bindings(0), 1);
        eng.set_block_stmts(root, Vec::new());
        assert_eq!(eng.local_bindings(0), 0);
        assert_eq!(eng.local_def(0), None);
    }

    #[test]
    fn worklist_seeds_every_node_once() {
        let mut body = sample_body();
        let total = body.exprs.len() + body.stmts.len() + body.blocks.len() + body.pats.len();
        let mut __buf_eng = EngineBuffers::default();
        let mut __locals_eng = Tracked::new(Vec::new());
        let mut eng = Engine::new(
            &mut body,
            &mut __buf_eng,
            &mut __locals_eng,
            &[],
            &TEST_TYPES,
        );
        let mut popped = 0;
        while eng.pop().is_some() {
            popped += 1;
        }
        assert_eq!(popped, total);
    }

    /// `alloc_block`/`alloc_pat` extend the block/pat parent and in-worklist
    /// maps to cover the node they mint. Neither path is exercised by any other
    /// test (`clone_expr_deep_copies_into_fresh_nodes` only clones a `Binary`
    /// over literal operands, never reaching `clone_block`/`clone_pat`), so a
    /// regression that drops the extension would panic here (out-of-bounds index
    /// in `enqueue`'s `is_queued` check) instead of on real optimizer input.
    #[test]
    fn alloc_block_and_alloc_pat_extend_the_queued_maps() {
        let mut body = sample_body();
        let mut __buf_eng = EngineBuffers::default();
        let mut __locals_eng = Tracked::new(Vec::new());
        let mut eng = Engine::new(
            &mut body,
            &mut __buf_eng,
            &mut __locals_eng,
            &[],
            &TEST_TYPES,
        );
        // Drain the worklist seeded at construction so only the freshly
        // `alloc_*`'d nodes remain below.
        while eng.pop().is_some() {}

        let new_block = eng.alloc_block(Vec::new(), Span::default());
        let new_pat = eng.alloc_pat(PatKind::Wildcard, Span::default());

        // Fresh nodes start unparented — `alloc_block`/`alloc_pat` only parent
        // their *children* (there are none here), not themselves.
        assert_eq!(eng.parent_of(NodeRef::Block(new_block)), None);
        assert_eq!(eng.parent_of(NodeRef::Pat(new_pat)), None);

        // Both were enqueued by their `alloc_*` call; draining the worklist
        // must surface exactly them, in allocation order.
        let mut popped = Vec::new();
        while let Some(n) = eng.pop() {
            popped.push(n);
        }
        assert_eq!(
            popped,
            vec![NodeRef::Block(new_block), NodeRef::Pat(new_pat)]
        );
    }

    /// The stamp is what keeps one session's maps out of the next, and every
    /// other test builds a fresh `EngineBuffers` — so this is the only place the
    /// reuse it exists for is exercised.
    #[test]
    fn a_reused_engine_buffers_keeps_one_sessions_maps_out_of_the_next() {
        let mut buffers = EngineBuffers::default();
        let mut locals = Tracked::new(Vec::new());

        // Session 1 over `{ let x = 1 + 2; return x; }`. Every node is
        // reachable, so the walk stamps a parent into expr slot 0.
        let mut big = Body::empty();
        let one = lit(&mut big, 1);
        let two = lit(&mut big, 2);
        let add = bin(&mut big, one, NirBinaryOp::Add, two);
        let let_stmt = let_x(&mut big, add, false);
        let ret = ret_x(&mut big);
        big.push_root(BlockNode {
            stmts: vec![let_stmt, ret],
            span: Span::default(),
        });
        {
            let eng = Engine::new(&mut big, &mut buffers, &mut locals, &[], &TEST_TYPES);
            assert_eq!(
                eng.parent_of(NodeRef::Expr(add)),
                Some(NodeRef::Stmt(let_stmt))
            );
        }

        // Session 2, same buffers, over a smaller body whose only expression is
        // an orphan the walk never reaches — and it occupies the very slot
        // session 1 stamped.
        let mut small = mk_body(|_| Vec::new());
        let orphan = e(&mut small, ExprKind::Dead);
        assert_eq!(orphan, add, "the two bodies must collide on expr slot 0");
        let mut eng = Engine::new(&mut small, &mut buffers, &mut locals, &[], &TEST_TYPES);
        assert_eq!(eng.parent_of(NodeRef::Expr(orphan)), None);

        // Drain the root block seeded at construction, then mint a node while
        // the maps still run ahead of this body: it must be unparented and
        // queued exactly once, not inherit slot 1 from session 1's `return x`.
        while eng.pop().is_some() {}
        let fresh = eng.alloc_expr(ExprKind::Dead, TypeTable::UNIT, Span::default());
        assert_eq!(eng.parent_of(NodeRef::Expr(fresh)), None);
        let mut popped = Vec::new();
        while let Some(n) = eng.pop() {
            popped.push(n);
        }
        assert_eq!(popped, vec![NodeRef::Expr(fresh)]);
    }

    /// `uses_entry` grows `EngineBuffers::uses` on demand for a local allocated
    /// after `reset_for` pre-sized it to the session's initial local count.
    #[test]
    fn alloc_minted_local_extends_the_use_index_past_reset_fors_initial_size() {
        // An empty body, so the new local's index collides with no `Local`.
        let mut body = mk_body(|_| Vec::new());
        let mut __buf_eng = EngineBuffers::default();
        let mut __locals_eng = Tracked::new(Vec::new());
        let mut eng = Engine::new(
            &mut body,
            &mut __buf_eng,
            &mut __locals_eng,
            &[],
            &TEST_TYPES,
        );

        let new_local = eng.alloc_minted_local("y", TypeTable::I32, false);
        assert_eq!(new_local, 0);
        let read = eng.alloc_expr(
            ExprKind::Local {
                index: new_local,
                name: eng.local_name(new_local),
            },
            TypeTable::I32,
            Span::default(),
        );
        assert_eq!(eng.local_reads(new_local).collect::<Vec<_>>(), [read]);
        assert_eq!(eng.local_def(new_local), None);
    }

    /// A stale "no promoted read" is what lets `elide_local` delete a binding
    /// the value pool still reads, so an edit that plants one drops the memo.
    #[test]
    fn promoted_read_census_refreshes_after_an_edit() {
        // `{ let x = 1; }` — the binding, and no read of it anywhere.
        let mut body = mk_body(|b| {
            let one = lit(b, 1);
            let init = e(
                b,
                ExprKind::Cast {
                    expr: one,
                    target_type: TypeTable::I32,
                },
            );
            vec![let_x(b, init, false)]
        });
        let root = body.root();
        let mut __buf_eng = EngineBuffers::default();
        let mut __locals_eng = Tracked::new(vec![NirLocal::synth(0, TypeTable::I32, false)]);
        let mut eng = Engine::new(
            &mut body,
            &mut __buf_eng,
            &mut __locals_eng,
            &[],
            &TEST_TYPES,
        );
        // Fills the memo: nothing in the pool reads `x` yet.
        assert!(!eng.reads_promoted_local(0));
        assert_eq!(eng.promoted_read_count(0), 0);

        // Splice in `x;` as a promoted `Opaque(Local 0)` operand — a read with
        // no skeleton node, invisible to the use index.
        let read = eng.body.values.canonical_local(0, TypeTable::I32);
        let stmt = eng.alloc_stmt(StmtKind::Expr(Operand::Value(read)), Span::default());
        let stmts = eng.body.blocks[root].stmts.clone();
        eng.set_block_stmts(root, [stmts, vec![stmt]].concat());

        assert!(
            eng.local_reads(0).next().is_none(),
            "the read is not in the skeleton"
        );
        assert!(eng.reads_promoted_local(0));
        assert_eq!(eng.promoted_read_count(0), 1);
    }

    /// `def` is the first `Let` in source order. A local should have exactly
    /// one, but a cloned block carries its `local_index` along, so the pick is
    /// pinned here rather than left to the traversal direction.
    #[test]
    fn local_def_is_the_first_binding_in_source_order() {
        let mut first = None;
        let mut body = mk_body(|b| {
            let one = lit(b, 1);
            let a = e(
                b,
                ExprKind::Cast {
                    expr: one,
                    target_type: TypeTable::I32,
                },
            );
            let two = lit(b, 2);
            let c = e(
                b,
                ExprKind::Cast {
                    expr: two,
                    target_type: TypeTable::I32,
                },
            );
            let s1 = let_x(b, a, false);
            let s2 = let_x(b, c, false);
            first = Some(s1);
            vec![s1, s2]
        });
        let mut __buf_eng = EngineBuffers::default();
        let mut __locals_eng = Tracked::new(vec![NirLocal::synth(0, TypeTable::I32, false)]);
        let eng = Engine::new(
            &mut body,
            &mut __buf_eng,
            &mut __locals_eng,
            &[],
            &TEST_TYPES,
        );
        assert_eq!(eng.local_def(0), first);
    }

    /// A `let mut` the body never reassigns holds one value: the flag records
    /// what the source wrote, the use index what the body does.
    #[test]
    fn an_unreassigned_mut_binding_has_one_version() {
        let mut body = mk_body(|b| {
            let one = lit(b, 1);
            let init = e(
                b,
                ExprKind::Cast {
                    expr: one,
                    target_type: TypeTable::I32,
                },
            );
            vec![let_x(b, init, /* is_mut */ true), ret_x(b)]
        });
        let mut __buf_eng = EngineBuffers::default();
        let mut __locals_eng = Tracked::new(vec![NirLocal::synth(0, TypeTable::I32, true)]);
        let mut eng = Engine::new(
            &mut body,
            &mut __buf_eng,
            &mut __locals_eng,
            &[],
            &TEST_TYPES,
        );
        assert!(eng.local_has_one_version(0));
    }

    /// Two `Let`s binding one index are two versions, whatever the flag says.
    /// `labeled_block_fusion` clones a block, `local_index` and all.
    #[test]
    fn a_twice_bound_local_has_no_single_version() {
        let mut body = mk_body(|b| {
            let one = lit(b, 1);
            let a = e(
                b,
                ExprKind::Cast {
                    expr: one,
                    target_type: TypeTable::I32,
                },
            );
            let two = lit(b, 2);
            let c = e(
                b,
                ExprKind::Cast {
                    expr: two,
                    target_type: TypeTable::I32,
                },
            );
            vec![let_x(b, a, false), let_x(b, c, false), ret_x(b)]
        });
        let mut __buf_eng = EngineBuffers::default();
        let mut __locals_eng = Tracked::new(vec![NirLocal::synth(0, TypeTable::I32, false)]);
        let mut eng = Engine::new(
            &mut body,
            &mut __buf_eng,
            &mut __locals_eng,
            &[],
            &TEST_TYPES,
        );
        assert!(!eng.local_has_one_version(0));
    }

    /// A fill between the allocation and the splice sees the operand
    /// unreachable, and correctly leaves it out; the splice has to drop that
    /// memo. `licm`'s pre-header hoist has this shape (`all_hoist_stmts`), and
    /// never runs the worklist, so the end-of-`run` audit would not catch it.
    #[test]
    fn promoted_read_census_survives_an_allocate_then_attach() {
        let mut body = mk_body(|b| {
            let one = lit(b, 1);
            let init = e(
                b,
                ExprKind::Cast {
                    expr: one,
                    target_type: TypeTable::I32,
                },
            );
            vec![let_x(b, init, false)]
        });
        let root = body.root();
        let mut __buf_eng = EngineBuffers::default();
        let mut __locals_eng = Tracked::new(vec![NirLocal::synth(0, TypeTable::I32, false)]);
        let mut eng = Engine::new(
            &mut body,
            &mut __buf_eng,
            &mut __locals_eng,
            &[],
            &TEST_TYPES,
        );

        // Allocated detached: the operand names `x`, but nothing reaches it.
        let read = eng.body.values.canonical_local(0, TypeTable::I32);
        let stmt = eng.alloc_stmt(StmtKind::Expr(Operand::Value(read)), Span::default());
        // Fill the memo while it is still detached — correctly empty.
        assert!(!eng.reads_promoted_local(0));

        let stmts = eng.body.blocks[root].stmts.clone();
        eng.set_block_stmts(root, [stmts, vec![stmt]].concat());

        assert!(
            eng.reads_promoted_local(0),
            "attaching a detached local-naming operand must not leave the empty census standing"
        );
    }
}
