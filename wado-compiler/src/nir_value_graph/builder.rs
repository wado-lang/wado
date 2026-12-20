//! The scoped walk: one flow-sensitive walk of a region of a `Body`, assigning
//! a [`ValueId`] in a scratch pool to every pure [`ExprId`] it reaches and none
//! to an impure or allocation-bearing one. Locals carry their RHS's value
//! forward, and anything a branch, loop, or `break` path can disagree on goes
//! `Opaque`. What it derives dies with the query.

use std::cmp::Ordering;
use std::sync::Arc;

use crate::const_eval;
use crate::hashmap::{IndexMap, IndexSet};
use crate::nir::{FuncId, NirBinaryOp, NirUnaryOp};
use crate::nir_arena::{
    ArmData, BlockId, Body, ExprId, ExprKind, NodeRef, Operand, PatId, PatKind, StmtId, StmtKind,
};
use crate::tir::{ObjectTypes, ResolvedType, TypeId};
use crate::type_table::TypeTable;

use super::{HeapVersion, ValueId, ValueKind, ValuePool};
use crate::nir_value_graph::value_kind_to_const;
use crate::niri::{CtfeBuiltin, CtfeBuiltinMap};
use crate::optimize::pass_dump;
use crate::primitive::PrimitiveType;
use crate::{compiler_trace, tir};

/// Per-function heap-version tracker: every node that may write the heap bumps
/// the covering generation, and a read's effective version is the max over all
/// of them ([`HeapState::version_of`]). Granularity runs from
/// `per_slot[(root, field)]` through `per_local` / `field_global` to
/// `default_version`. Branch endpoints join instead ([`Builder::join_heap`]).
struct HeapState {
    /// Next fresh version to hand out.
    next: HeapVersion,
    per_slot: IndexMap<(u32, FieldSlot), HeapVersion>,
    per_local: IndexMap<u32, HeapVersion>,
    field_global: IndexMap<FieldSlot, HeapVersion>,
    /// Version covering slots in none of the maps above.
    default_version: HeapVersion,
    /// The generation of the whole `mut_escaped` set, bumped as a unit. Maxed
    /// *alongside* `per_local`, never in place of it — `per_local` still carries
    /// the bumps aimed at one local.
    escaped_version: HeapVersion,
    /// The generation of storage behind a reference, per type of the object
    /// holding the field: a call writes it through an argument or a global,
    /// whether or not it takes the reference. A type with no entry is at
    /// `reference_any`.
    reference_any: HeapVersion,
    reference_by_type: IndexMap<TypeId, HeapVersion>,
}

/// A field as the heap versions key it: by the type holding it as well as its
/// index, so a write to `Cursor.pos` leaves `Span.end` at the same index alone.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct FieldSlot {
    owner: TypeId,
    index: u32,
}

impl FieldSlot {
    /// The field `index` of an object a `receiver`-typed expression reaches.
    fn of(type_table: &TypeTable, receiver: TypeId, index: u32) -> Self {
        Self {
            owner: field_owner(type_table, receiver),
            index,
        }
    }
}

/// Whose storage a field read reaches: the frame's own, or a reference's
/// pointee, under the key of the object type holding the field (`None` when
/// the type is unknown).
#[derive(Clone, Copy)]
enum Holder {
    Frame,
    Foreign(Option<TypeId>),
}

/// What gives a bound value its fields ([`Builder::field_source`]).
enum FieldSource {
    /// A struct literal, by its expression.
    Literal(ExprId),
    /// A call whose result holds an argument or a constant in some field
    /// ([`FieldFacts::returned_fields`]), by its expression.
    Call(ExprId),
    /// Another local's value, by the expression reading it and its index.
    Local(ExprId, u32),
}

impl HeapState {
    fn new() -> Self {
        Self {
            next: HeapVersion::INITIAL.bump(),
            per_slot: IndexMap::default(),
            per_local: IndexMap::default(),
            field_global: IndexMap::default(),
            default_version: HeapVersion::INITIAL,
            escaped_version: HeapVersion::INITIAL,
            reference_any: HeapVersion::INITIAL,
            reference_by_type: IndexMap::default(),
        }
    }

    fn fresh(&mut self) -> HeapVersion {
        let v = self.next;
        self.next = self.next.bump();
        v
    }

    /// The generation of storage behind a reference to a `key` object, or to
    /// an object of any type.
    fn reference_version(&self, key: Option<TypeId>) -> HeapVersion {
        match key {
            Some(k) => self
                .reference_by_type
                .get(&k)
                .copied()
                .unwrap_or(self.reference_any),
            None => self
                .reference_by_type
                .values()
                .fold(self.reference_any, |acc, &v| acc.max(v)),
        }
    }

    /// The effective version a read of `root.field` sees: the max of every
    /// generation that could have invalidated it. With no known `root`, that is
    /// every generation that could have touched `field` under any root.
    fn version_of(
        &self,
        root: Option<u32>,
        field: FieldSlot,
        root_escaped: bool,
        holder: Holder,
    ) -> HeapVersion {
        let mut v = self.default_version;
        if let Some(&fg) = self.field_global.get(&field) {
            v = v.max(fg);
        }
        let Some(r) = root else {
            v = v
                .max(self.escaped_version)
                .max(self.reference_version(None));
            v = self.per_local.values().fold(v, |acc, &pl| acc.max(pl));
            return self
                .per_slot
                .iter()
                .filter(|((_, f), _)| *f == field)
                .fold(v, |acc, (_, &ps)| acc.max(ps));
        };
        if root_escaped {
            v = v.max(self.escaped_version);
        }
        if let Holder::Foreign(key) = holder {
            v = v.max(self.reference_version(key));
        }
        if let Some(&pl) = self.per_local.get(&r) {
            v = v.max(pl);
        }
        if let Some(&ps) = self.per_slot.get(&(r, field)) {
            v = v.max(ps);
        }
        v
    }

    /// Invalidate every `mut_escaped` local's fields in one step.
    fn bump_escaped(&mut self) {
        let v = self.fresh();
        self.escaped_version = v;
    }

    /// Invalidate the storage behind every reference to a `written` object;
    /// `None` names every type.
    fn bump_references(&mut self, written: Option<&ObjectTypes>) {
        match written {
            Some(types) if !types.is_any() => {
                if types.is_empty() {
                    return;
                }
                let v = self.fresh();
                for k in types.keys() {
                    self.reference_by_type.insert(k, v);
                }
            }
            _ => {
                let v = self.fresh();
                self.reference_any = v;
                self.reference_by_type.clear();
            }
        }
    }

    fn bump_slot(&mut self, root: u32, field: FieldSlot) {
        let v = self.fresh();
        self.per_slot.insert((root, field), v);
    }

    fn bump_local(&mut self, root: u32) {
        let v = self.fresh();
        self.per_local.insert(root, v);
    }

    fn bump_field_global(&mut self, field: FieldSlot) {
        let v = self.fresh();
        self.field_global.insert(field, v);
    }

    fn bump_all(&mut self) {
        let v = self.fresh();
        self.per_slot.clear();
        self.per_local.clear();
        self.field_global.clear();
        self.escaped_version = HeapVersion::INITIAL;
        self.reference_any = HeapVersion::INITIAL;
        self.reference_by_type.clear();
        self.default_version = v;
    }

    /// Snapshot the read-visible state only. `next` is a monotonic counter
    /// shared across the whole function, so arms restored from the snapshot
    /// never reuse a version another arm allocated.
    fn snapshot(&self) -> HeapSnapshot {
        HeapSnapshot {
            per_slot: self.per_slot.clone(),
            per_local: self.per_local.clone(),
            field_global: self.field_global.clone(),
            default_version: self.default_version,
            escaped_version: self.escaped_version,
            reference_any: self.reference_any,
            reference_by_type: self.reference_by_type.clone(),
        }
    }

    fn restore(&mut self, snap: HeapSnapshot) {
        self.per_slot = snap.per_slot;
        self.per_local = snap.per_local;
        self.field_global = snap.field_global;
        self.default_version = snap.default_version;
        self.escaped_version = snap.escaped_version;
        self.reference_any = snap.reference_any;
        self.reference_by_type = snap.reference_by_type;
    }

    /// Seed a fresh `HeapState` (as in [`build_scoped`]) with a snapshot taken at
    /// a call site of the enclosing build, so a re-valued field read sees the
    /// caller's version rather than a fresh `INITIAL`. `next` is advanced past
    /// every restored version: a write inside the re-valued region then allocates
    /// a generation that cannot collide with a caller-allocated one (the snapshot
    /// does not carry the build's `next` counter).
    fn seed_from(&mut self, snap: &HeapSnapshot) {
        self.per_slot.clone_from(&snap.per_slot);
        self.per_local.clone_from(&snap.per_local);
        self.field_global.clone_from(&snap.field_global);
        self.default_version = snap.default_version;
        self.escaped_version = snap.escaped_version;
        self.reference_any = snap.reference_any;
        self.reference_by_type.clone_from(&snap.reference_by_type);
        let max = snap
            .per_slot
            .values()
            .chain(snap.per_local.values())
            .chain(snap.field_global.values())
            .chain(snap.reference_by_type.values())
            .chain(std::iter::once(&snap.default_version))
            .chain(std::iter::once(&snap.escaped_version))
            .chain(std::iter::once(&snap.reference_any))
            .copied()
            .max()
            .unwrap_or(HeapVersion::INITIAL);
        self.next = max.bump();
    }
}

#[derive(Clone, Debug)]
pub(crate) struct HeapSnapshot {
    per_slot: IndexMap<(u32, FieldSlot), HeapVersion>,
    per_local: IndexMap<u32, HeapVersion>,
    field_global: IndexMap<FieldSlot, HeapVersion>,
    default_version: HeapVersion,
    escaped_version: HeapVersion,
    reference_any: HeapVersion,
    reference_by_type: IndexMap<TypeId, HeapVersion>,
}

/// A snapshot of *all* flow-sensitive builder state at a program point:
/// per-local values (`current_value`), heap versions (`heap_state`), and
/// reference look-through targets (`ref_targets`). Captured, restored, and
/// merged as a unit ([`Builder::flow_snapshot`] / [`Builder::flow_restore`] /
/// [`Builder::flow_join_two`] / [`Builder::flow_join_n`]) so a control-flow
/// join can never handle one component and silently forget another — the bug
/// class that let a branch/loop-reassigned reference forward a stale pointee.
#[derive(Clone)]
struct FlowSnapshot {
    current_value: IndexMap<u32, ValueId>,
    heap: HeapSnapshot,
    ref_targets: IndexMap<u32, u32>,
}

/// One arm's exit state for a branch join, plus whether control falls through
/// to the merge point. A non-fall-through arm (`break` / `return` /
/// `continue`) contributes only its heap writes to the join — see
/// [`Builder::join_heap`].
struct FlowArm {
    state: FlowSnapshot,
    falls_through: bool,
}

/// The per-function local sets that bound how far a heap write reaches.
/// Empty sets claim no aliasing, sound only for a body without any.
#[derive(Default)]
pub struct AliasSets {
    /// Locals another handle may reach; their field writes invalidate coarsely.
    pub aliased: IndexSet<u32>,
    /// The subset of `aliased` a call may mutate.
    pub mut_escaped: IndexSet<u32>,
    /// Locals a reference to one of their projections roots at (`&mut b.slot`):
    /// a write through a reference whose pointee is unknown may land in them.
    pub interior_referenced: IndexSet<u32>,
}

/// Scoped re-valuation of one inlined block, seeded with the call site's
/// `param → value` map and a heap seeded from `heap_seed` — a fresh one would
/// over-merge. Returns every caller-rooted re-emittable value (constants, plus
/// arithmetic / field reads over the call-site args); the caller filters. Runs in
/// `scratch`, cloned from `body.values` with ids preserved, so the shared graph
/// is not perturbed.
pub(crate) fn build_scoped(
    body: &mut Body,
    block: BlockId,
    skip: usize,
    param_locals: &[u32],
    seed: &IndexMap<u32, ValueId>,
    alias: &AliasSets,
    type_table: &TypeTable,
    calls: CallFacts<'_>,
    scratch: &mut ValuePool,
    heap_seed: Option<&HeapSnapshot>,
    live_base: u32,
) -> IndexMap<ExprId, ValueId> {
    let scoped = walk_scoped(
        body,
        block,
        skip,
        param_locals,
        seed,
        alias,
        type_table,
        calls,
        scratch,
        heap_seed,
    );
    // Surface every caller-rooted re-emittable value (constants, plus
    // `FieldAccess` / arithmetic over the call-site args at their true version),
    // re-interned into the live pool. A walk-local value (an `Opaque` of a
    // remapped callee local) is dropped — it has no caller-pool identity.
    let mut out = IndexMap::default();
    for (e, sv) in scoped.values {
        if let Some(lv) = reintern_live_rooted(scratch, &mut body.values, sv, live_base, type_table)
        {
            out.insert(e, lv);
        }
    }
    out
}

/// The walk half of [`build_scoped`], stopping before the re-intern: every
/// `(expr, value)` the scratch walk produced, with the values living in
/// `scratch`. A caller that only needs to know **which reads see the same
/// value** wants this — the equivalence is what the walk establishes, while the
/// scratch ids themselves mean nothing in the live pool (see
/// `Engine::scoped_field_values`).
pub(crate) fn walk_scoped(
    body: &Body,
    block: BlockId,
    skip: usize,
    param_locals: &[u32],
    seed: &IndexMap<u32, ValueId>,
    alias: &AliasSets,
    type_table: &TypeTable,
    calls: CallFacts<'_>,
    scratch: &mut ValuePool,
    heap_seed: Option<&HeapSnapshot>,
) -> ScopedWalk {
    let pool = std::mem::take(scratch);
    let mut b = Builder::new(body, alias, type_table, pool);
    b.seed_params(param_locals);
    // The same per-call verdicts the whole-body build gets. Withholding them
    // does not merely forgo a forward: a call the walk cannot call pure bumps
    // every escaped local's heap version, and a field read of one then matches
    // no store — so the scoped walk forwarded no field read at all.
    b.pure_builtin_callees.clone_from(calls.pure_builtin);
    b.pure_calls.clone_from(calls.pure);
    b.receiver_immutable_calls
        .clone_from(calls.receiver_immutable);
    b.ctfe_builtins.clone_from(calls.ctfe_builtins);
    b.call_writes.clone_from(calls.writes);
    b.field_facts = calls.fields.cloned();
    b.param_fields = calls.param_fields.to_vec();
    b.current_value.extend(seed.iter().map(|(&l, &v)| (l, v)));
    // Seed the heap with the caller's version state at the call site so a
    // spliced field read carries the version a fresh whole-function build
    // would assign (a fresh `INITIAL` heap collapses distinct versions — e.g.
    // a `pop()`-shrunk `.used` — and would over-merge).
    if let Some(h) = heap_seed {
        b.heap_state.seed_from(h);
    }
    let stmts: Vec<StmtId> = b.body.blocks[block]
        .stmts
        .iter()
        .skip(skip)
        .copied()
        .collect();
    for s in stmts {
        b.walk_stmt(s);
    }
    let values = b.value_of.iter().map(|(&e, &v)| (e, v)).collect();
    let stmt_entry_version = std::mem::take(&mut b.stmt_entry_version);
    let stored = std::mem::take(&mut b.stored);
    let unchanged = b.unchanged.iter().filter(|&(_, &same)| same).map(|(&e, _)| e).collect();
    *scratch = b.pool;
    ScopedWalk {
        values,
        stmt_entry_version,
        stored,
        unchanged,
    }
}

/// What a [`walk_scoped`] pass observed: each expression's scratch value, the
/// version counter as each statement began, the value each field assignment
/// stored, and the assignments that store the value their slot already held.
pub(crate) struct ScopedWalk {
    pub values: Vec<(ExprId, ValueId)>,
    pub stmt_entry_version: IndexMap<StmtId, HeapVersion>,
    pub stored: IndexMap<ExprId, ValueId>,
    pub unchanged: IndexSet<ExprId>,
}

/// Whether `id`'s value is a context-free constant safe to freeze into an
/// operand. Not every constant qualifies — see
/// [`ValueKind::is_operand_constant`].
pub(crate) fn is_const_value(pool: &ValuePool, id: ValueId) -> bool {
    pool.kind(id).is_operand_constant()
}

/// Re-intern a constant `ValueKind` into `pool`, returning its id there.
fn reintern_const(pool: &mut ValuePool, k: ValueKind) -> ValueId {
    match k {
        ValueKind::Int(v, t) => pool.int_typed(v, t),
        ValueKind::Float(b, t) => pool.float_bits(b, t),
        ValueKind::Bool(b) => pool.bool(b),
        ValueKind::Char(c) => pool.char(c),
        ValueKind::Null => pool.null(),
        ValueKind::Unit => pool.unit(),
        ValueKind::Const(..) | ValueKind::UnitCase { .. } => pool.intern(k),
        ValueKind::Opaque(_)
        | ValueKind::Binary { .. }
        | ValueKind::Unary { .. }
        | ValueKind::Cast { .. }
        | ValueKind::Select { .. }
        | ValueKind::LoopPhi { .. }
        | ValueKind::FieldAccess { .. } => {
            unreachable!("the caller's match admits only constant kinds")
        }
    }
}

/// Re-intern a [`build_scoped`] scratch value into `live`, when every leaf is an
/// id below `live_base` and so already shared. Such a value is a constant or a
/// tree over the call-site arguments, so it equals what a fresh whole-function
/// build would assign the spliced node. `None` for a walk-local `Opaque` or
/// `LoopPhi`, which mean nothing in the caller pool.
fn reintern_live_rooted(
    scratch: &ValuePool,
    live: &mut ValuePool,
    id: ValueId,
    live_base: u32,
    type_table: &TypeTable,
) -> Option<ValueId> {
    if id.index() < live_base {
        return Some(id);
    }
    let kind = scratch.kind(id).clone();
    Some(match kind {
        ValueKind::Int(..)
        | ValueKind::Float(..)
        | ValueKind::Bool(_)
        | ValueKind::Char(_)
        | ValueKind::Null
        | ValueKind::Unit
        | ValueKind::UnitCase { .. }
        | ValueKind::Const(..) => reintern_const(live, kind),
        ValueKind::Binary { op, lhs, rhs, ty } => {
            let l = reintern_live_rooted(scratch, live, lhs, live_base, type_table)?;
            let r = reintern_live_rooted(scratch, live, rhs, live_base, type_table)?;
            live.binary_folded(op, l, r, ty, type_table)
        }
        ValueKind::Unary { op, operand, ty } => {
            let o = reintern_live_rooted(scratch, live, operand, live_base, type_table)?;
            live.unary_folded(op, o, ty, type_table)
        }
        ValueKind::Cast { operand, target } => {
            let o = reintern_live_rooted(scratch, live, operand, live_base, type_table)?;
            live.cast_folded(o, target, type_table)
        }
        ValueKind::FieldAccess {
            receiver,
            field_index,
            heap_ver,
        } => {
            let r = reintern_live_rooted(scratch, live, receiver, live_base, type_table)?;
            live.field_access(r, field_index, heap_ver)
        }
        ValueKind::Select { cond, then, else_ } => {
            let c = reintern_live_rooted(scratch, live, cond, live_base, type_table)?;
            let t = reintern_live_rooted(scratch, live, then, live_base, type_table)?;
            let e = reintern_live_rooted(scratch, live, else_, live_base, type_table)?;
            live.select(c, t, e)
        }
        ValueKind::Opaque(_) | ValueKind::LoopPhi { .. } => return None,
    })
}

struct Builder<'a> {
    body: &'a Body,
    pool: ValuePool,
    value_of: IndexMap<ExprId, ValueId>,
    block_writes: IndexMap<BlockId, std::rc::Rc<IndexSet<u32>>>,
    fresh_invalidations: IndexSet<u32>,
    mut_escaped_sorted: Vec<u32>,
    /// The `mut_escaped` locals a call may find holding a value other than a
    /// fresh invalidation, since the last call took them all: each one read
    /// or bound since, unless `rebump_all` says any may. A call invalidates
    /// those alone, so a body of many calls and locals is not walked whole
    /// at each.
    rebump: Vec<u32>,
    rebump_all: bool,
    /// `local_index → current Value` at the current program point. Cloned at
    /// branch entries so each arm walks from the pre-branch snapshot.
    current_value: IndexMap<u32, ValueId>,
    /// Heap-version tracker. See [`HeapState`].
    heap_state: HeapState,
    /// Store→load forwarding for fields: the value last stored to
    /// `(receiver, field, version)`, returned for reads at the same triple.
    /// Versions are monotonic and never reused, so a write or branch join
    /// bumps past a stale entry — no invalidation needed.
    field_store: IndexMap<(ValueId, u32, HeapVersion), ValueId>,
    /// Serial number of this walk, so a `vg_field` seed line and a miss line
    /// from one body can be told from two. The graph is per-body and rebuilt
    /// across fixed-point rounds, and nothing else in it names which.
    trace_id: u32,
    /// Reference-aliased locals; their field writes / calls invalidate
    /// conservatively. See [`build`].
    aliased: IndexSet<u32>,
    /// Locals a call may mutate (mutable escape). Only these are bumped by
    /// [`Builder::bump_call_effects`]. See [`build`].
    mut_escaped: IndexSet<u32>,
    /// [`AliasSets::interior_referenced`].
    interior_referenced: IndexSet<u32>,
    /// Receivers bound to a struct literal, or a reference to one (`&S { … }`):
    /// an object the frame just built, which nothing outside it reaches unless
    /// it escapes, and escaping marks it `mut_escaped` as for any other local.
    owned_pointees: IndexSet<ValueId>,
    /// The local whose versions guard each seeded object's fields. A read
    /// through another local that holds the same object, as a hoisted
    /// `let t = units.inner` does, is guarded by it too.
    seeded_roots: IndexMap<ValueId, u32>,
    /// `local → pointee local` for `let r = &v` references, so `r.f` forwards
    /// from `v`'s field slot (reference look-through). Cleared when `r` or the
    /// pointee is reassigned ([`Builder::update_ref_target`]). This is
    /// flow-sensitive state and follows the same join discipline as
    /// `current_value`: every branch joins it ([`Builder::merge_ref_targets`] —
    /// an entry survives only if all arms agree) and every loop / labeled-block
    /// drops the entries its body may reassign ([`Builder::drop_ref_targets_for`]),
    /// so a reference whose target diverges becomes unknown rather than
    /// forwarding a stale pointee.
    ref_targets: IndexMap<u32, u32>,
    /// `(receiver, field) → pointee local` for a struct literal field built from
    /// `&x` / `&mut x`, so `let r = obj.f` reaches `x` the way `let r = &x`
    /// does. A `Formatter`'s `buf` is the standing case: the buffer is read back
    /// out of the field and every append goes through that read.
    ///
    /// Recorded only where no `Assign` in the body writes that field index, so a
    /// field the program replaces never forwards a stale pointee. The entries
    /// follow `ref_targets`' own discipline for the pointee.
    field_ref_targets: IndexMap<(ValueId, u32), u32>,
    /// Field indices some `Assign` in the body writes. See
    /// [`Builder::field_ref_targets`].
    assigned_fields: IndexSet<u32>,
    /// Which sequence builtin each callee id is, so `array_len` over an array
    /// this walk saw `array_new` allocate folds to the length it was given.
    ctfe_builtins: CtfeBuiltinMap,
    /// `array value → its length value`, for the arrays this walk allocated.
    /// The array is a fresh opaque per call, so a second allocation is a second
    /// entry and a reassignment reaches neither.
    array_lengths: IndexMap<ValueId, ValueId>,
    type_table: &'a TypeTable,
    /// The version counter as each statement began: a `FieldAccess` below a
    /// statement's mark was last written before it, so pinning the load there
    /// still sees it.
    stmt_entry_version: IndexMap<StmtId, HeapVersion>,
    /// `ExprId` indices of calls that mutate no caller local. See
    /// [`CallFacts::pure`].
    pure_calls: IndexSet<ExprId>,
    /// Callees that write no tracked `(root, field)` slot: an intrinsic below
    /// the field layer, a value-copy helper, or a bodied function that never
    /// returns. Empty is conservative.
    pure_builtin_callees: IndexSet<FuncId>,
    /// Calls whose callee cannot write through the receiver, so a loop does not
    /// take it `&mut`. Empty is conservative.
    receiver_immutable_calls: IndexSet<ExprId>,
    /// See [`CallFacts::writes`]. Empty is conservative.
    call_writes: IndexMap<ExprId, ObjectTypes>,
    /// See [`CallFacts::fields`]. `None` is conservative.
    field_facts: Option<Arc<FieldFacts>>,
    /// `(object, field) → value` for a field no assignment writes
    /// ([`FieldFacts::is_immutable`]): what the object was built with holds at
    /// every later read, so unlike `field_store` no version keys it.
    immutable_fields: IndexMap<(ValueId, u32), ValueId>,
    /// See [`CallFacts::param_fields`].
    param_fields: Vec<ParamField>,
    /// The parameter and field path each value read along a
    /// [`ParamField`]'s path was read through.
    param_paths: IndexMap<ValueId, (u32, Vec<u32>)>,
    /// Each assignment to a field and the value it stored, a fresh opaque
    /// where the stored expression has none: what a later read of the slot
    /// sees until something writes it.
    stored: IndexMap<ExprId, ValueId>,
    /// Whether each assignment in `stored` stores the value its slot already
    /// held, as of the last walk over it: a loop walked again may change it.
    unchanged: IndexMap<ExprId, bool>,
}

impl<'a> Builder<'a> {
    fn new(body: &'a Body, alias: &AliasSets, type_table: &'a TypeTable, pool: ValuePool) -> Self {
        Self {
            body,
            pool,
            value_of: IndexMap::default(),
            stored: IndexMap::default(),
            unchanged: IndexMap::default(),
            block_writes: IndexMap::default(),
            fresh_invalidations: IndexSet::default(),
            rebump: Vec::new(),
            rebump_all: true,
            current_value: IndexMap::default(),
            heap_state: HeapState::new(),
            field_store: IndexMap::default(),
            trace_id: {
                use std::sync::atomic::{AtomicU32, Ordering};
                static NEXT: AtomicU32 = AtomicU32::new(0);
                NEXT.fetch_add(1, Ordering::Relaxed)
            },
            aliased: alias.aliased.clone(),
            mut_escaped: alias.mut_escaped.clone(),
            interior_referenced: alias.interior_referenced.clone(),
            mut_escaped_sorted: {
                let mut v: Vec<u32> = alias.mut_escaped.iter().copied().collect();
                v.sort_unstable();
                v
            },
            owned_pointees: IndexSet::default(),
            seeded_roots: IndexMap::default(),
            ref_targets: IndexMap::default(),
            field_ref_targets: IndexMap::default(),
            assigned_fields: assigned_field_indices(body),
            ctfe_builtins: CtfeBuiltinMap::default(),
            array_lengths: IndexMap::default(),
            type_table,
            stmt_entry_version: IndexMap::default(),
            pure_calls: IndexSet::default(),
            pure_builtin_callees: IndexSet::default(),
            receiver_immutable_calls: IndexSet::default(),
            call_writes: IndexMap::default(),
            field_facts: None,
            immutable_fields: IndexMap::default(),
            param_fields: Vec::new(),
            param_paths: IndexMap::default(),
        }
    }

    /// Whether `field` of an object of type `owner` keeps its construction
    /// value for life.
    fn is_immutable_field(&self, owner: TypeId, field: u32) -> bool {
        self.field_facts
            .as_ref()
            .is_some_and(|f| f.is_immutable(self.type_table, owner, field))
    }

    /// Type of an operand during the build: from the skeleton expr, or from the
    /// build pool for a promoted constant (its source type was seeded there).
    fn operand_type(&self, op: Operand) -> tir::TypeId {
        match op {
            Operand::Expr(e) => self.body.exprs[e].type_id,
            Operand::Value(v) => self
                .pool
                .type_of(v)
                .expect("promoted operand has a recorded type"),
        }
    }

    /// Fold two constant-literal operands exactly as niri's CTFE would
    /// ([`crate::const_eval::eval_binary`]) and intern the resulting literal.
    /// Each operand's `PrimitiveType` comes from its own NIR type, so integer
    /// wrapping matches the runtime width and a mixed-prim op is not folded.
    /// `None` leaves the caller to build the structural `Binary` node.
    fn fold_binary_const(
        &mut self,
        op: NirBinaryOp,
        lhs: ValueId,
        rhs: ValueId,
        left: Operand,
        right: Operand,
        result_type: tir::TypeId,
    ) -> Option<ValueId> {
        let tt = self.type_table;
        // Reflexivity: operands sharing a `ValueId` are the same value, so a
        // comparison of them folds without a literal (e.g. an identity
        // reinterpret `v as SameType == v`). `v128` has no scalar comparison.
        if lhs == rhs
            && let Some(answer) = op.holds_for(Ordering::Equal)
            && !matches!(
                const_eval::prim_of(self.operand_type(left), tt),
                Some(PrimitiveType::V128)
            )
        {
            return Some(self.const_to_value(const_eval::Value::Bool(answer), result_type));
        }
        // Logical identities with one constant-bool operand. `&&` / `||`
        // short-circuit, but both operands reach here as pure values (the
        // conditional rhs walk above already accounted for any effects), so
        // dropping the non-taken arm is sound: `false || x → x`,
        // `true || x → true`, `true && x → x`, `false && x → false` (and the
        // mirror cases with the constant on the right).
        if matches!(op, NirBinaryOp::And | NirBinaryOp::Or) {
            let lb = self.pool.kind(lhs).as_bool();
            let rb = self.pool.kind(rhs).as_bool();
            let folded = match op {
                NirBinaryOp::Or => match (lb, rb) {
                    (Some(true), _) | (_, Some(true)) => {
                        Some(self.const_to_value(const_eval::Value::Bool(true), result_type))
                    }
                    (Some(false), _) => Some(rhs),
                    (_, Some(false)) => Some(lhs),
                    _ => None,
                },
                NirBinaryOp::And => match (lb, rb) {
                    (Some(false), _) | (_, Some(false)) => {
                        Some(self.const_to_value(const_eval::Value::Bool(false), result_type))
                    }
                    (Some(true), _) => Some(rhs),
                    (_, Some(true)) => Some(lhs),
                    _ => None,
                },
                _ => None,
            };
            if let Some(v) = folded {
                return Some(v);
            }
        }
        // The eager `&` / `|` / `^` over bools obey the identities too, but not
        // the absorbing folds: the other side was evaluated, and may trap.
        if let Some(identity) = op.bool_identity() {
            if self.pool.kind(lhs).as_bool() == Some(identity) {
                return Some(rhs);
            }
            if self.pool.kind(rhs).as_bool() == Some(identity) {
                return Some(lhs);
            }
        }
        if !pass_dump::decides("nir/value_pool/fold_const") {
            return None;
        }
        let lv = self.value_to_const(lhs, left, tt)?;
        let rv = self.value_to_const(rhs, right, tt)?;
        let result = const_eval::eval_binary(lv, op, rv)?;
        Some(self.const_to_value(result, result_type))
    }

    /// Const-fold a `Unary` (`Neg` / `Not` / `BitNot`) on a literal operand.
    fn fold_unary_const(
        &mut self,
        op: NirUnaryOp,
        operand: ValueId,
        inner: Operand,
        result_type: tir::TypeId,
    ) -> Option<ValueId> {
        let v = self.value_to_const(operand, inner, self.type_table)?;
        let result = const_eval::eval_unary(op, v)?;
        Some(self.const_to_value(result, result_type))
    }

    /// Bridge a literal `ValueId` to niri's [`crate::const_eval::Value`], reading the
    /// operand's `PrimitiveType` from `expr`'s NIR type (needed for the integer
    /// width / float precision). `None` for non-literal kinds or a missing prim.
    fn value_to_const(
        &self,
        vn: ValueId,
        op: Operand,
        tt: &TypeTable,
    ) -> Option<const_eval::Value> {
        let prim = const_eval::prim_of(self.operand_type(op), tt);
        value_kind_to_const(self.pool.kind(vn), prim)
    }

    /// Intern a folded constant, carrying the folded expr's NIR type as the
    /// width-bearing type.
    fn const_to_value(&mut self, v: const_eval::Value, result_type: tir::TypeId) -> ValueId {
        self.pool.intern_const(v, result_type)
    }

    /// Record / clear `local`'s reference target from its new RHS. `let r = &v`
    /// (a bare-`Local` `v`) records `r → v` so a later `r.f` read forwards from
    /// `v`'s field slot ([`Builder::reference_lookthrough`]). Any other RHS
    /// clears `r`'s entry, and a reassignment of any local invalidates every
    /// reference still pointing at it (the old pointee may have moved).
    fn update_ref_target(&mut self, local: u32, value: ExprId) {
        // Reassigning `local` invalidates references that pointed at it.
        self.ref_targets.retain(|_, &mut pointee| pointee != local);
        let target = match &self.body.exprs[value].kind {
            ExprKind::Unary { .. } => self
                .body
                .referenced_local(Operand::Expr(value))
                .map(|(l, _)| l),
            // `let r = obj.f` where the literal built `f` from `&x` reaches `x`
            // exactly as `let r = &x` does.
            ExprKind::FieldAccess {
                expr: recv,
                field_index,
                ..
            } => {
                let (recv, field_index) = (*recv, *field_index);
                // The receiver resolves as the read path resolves it, so a
                // reference to the literal's binding reaches the same entry.
                let rv = recv
                    .as_expr()
                    .and_then(|ie| self.reference_lookthrough(ie).map(|(vn, _)| vn))
                    .or_else(|| self.walked_value(recv));
                rv.and_then(|rv| self.field_ref_targets.get(&(rv, field_index)).copied())
            }
            _ => None,
        };
        match target {
            Some(pointee) if pointee != local => {
                self.ref_targets.insert(local, pointee);
            }
            _ => {
                self.ref_targets.swap_remove(&local);
            }
        }
    }

    /// The value the argument walk already gave `op`, never a fresh walk: a
    /// call bumps the heap between the two, and a re-walk would read its
    /// operand at the version the call itself invalidated.
    fn walked_value(&self, op: Operand) -> Option<ValueId> {
        match op {
            Operand::Value(v) => Some(v),
            Operand::Expr(e) => self.value_of.get(&e).copied(),
        }
    }

    /// Name the array `array_new(len)` allocates, and remember its length. The
    /// name is a fresh opaque reading no local, so two allocations never share
    /// one and extraction refuses it — only
    /// [`Builder::known_array_len`] reads it back.
    fn allocated_array(&mut self, len: Operand) -> Option<ValueId> {
        let len = self.walked_value(len)?;
        if !is_const_value(&self.pool, len) {
            return None;
        }
        Some(self.record_array(len))
    }

    /// A fresh name for an allocation of `len` elements.
    fn record_array(&mut self, len: ValueId) -> ValueId {
        let array = self.pool.fresh_opaque();
        compiler_trace!("vg_field", "[{}] array of len {len:?}", self.trace_id);
        self.array_lengths.insert(array, len);
        array
    }

    /// The recorded length of the array `op` names, looking through the reference
    /// `array_len(&xs)` passes it under.
    fn known_array_len(&mut self, op: Operand) -> Option<ValueId> {
        let inner = match op.as_expr().map(|e| &self.body.exprs[e].kind) {
            Some(ExprKind::Unary {
                op: NirUnaryOp::Ref | NirUnaryOp::MutRef,
                expr,
            }) => *expr,
            _ => op,
        };
        let mut array = self.walked_value(inner)?;
        // `array_new`'s result reaches its field through the `as Array<T>` the
        // lower phase writes, which names the same allocation.
        loop {
            if let Some(len) = self.array_lengths.get(&array).copied() {
                compiler_trace!(
                    "vg_field",
                    "[{}] array_len {array:?} -> {len:?}",
                    self.trace_id
                );
                return Some(len);
            }
            let ValueKind::Cast { operand, .. } = self.pool.kind(array) else {
                return None;
            };
            array = *operand;
        }
    }

    /// `is_moved(place)` is `true` where the value reaching `place` is the
    /// `null` a move wrote into it, and `false` where it is the object a struct
    /// literal built.
    fn known_moved(&mut self, place: Operand) -> Option<ValueId> {
        let value = self.walked_value(place)?;
        let kind = self.pool.kind(value);
        let moved = match kind {
            ValueKind::Null => true,
            ValueKind::UnitCase { .. } => {
                let marker = value_kind_to_const(kind, None).expect("a unit case is a constant");
                const_eval::is_moved_marker(&marker, self.type_table)
            }
            _ if self.owned_pointees.contains(&value) => false,
            _ => return None,
        };
        Some(self.pool.bool(moved))
    }

    /// If `recv_expr` is a bare `Local` known to reference a pointee local
    /// (`let r = &v`), return that pointee's current receiver `ValueId` and
    /// root local, so `r.f` forwards from `v`'s field slot. The pointee's slot
    /// state (including call / write invalidation) is used as-is, so a stale
    /// forward is impossible — at worst the lookup misses and `r.f` re-derives.
    fn reference_lookthrough(&self, recv_expr: ExprId) -> Option<(ValueId, u32)> {
        let ExprKind::Local { index, .. } = &self.body.exprs[recv_expr].kind else {
            return None;
        };
        let pointee = *self.ref_targets.get(index)?;
        let pointee_vn = *self.current_value.get(&pointee)?;
        Some((pointee_vn, pointee))
    }

    /// The bare-`Local` root of a (possibly nested) field-access place, or
    /// `None` if the receiver is not rooted in a `Local` (a call result, an
    /// index, a deref, …). `a.b.f`, `(a as T).f` and `{ …; a }.f` root at `a`.
    fn receiver_root(&self, recv_expr: ExprId) -> Option<u32> {
        match &self.body.exprs[recv_expr].kind {
            ExprKind::Local { index, .. } => Some(*index),
            ExprKind::FieldAccess { expr, .. } | ExprKind::Cast { expr, .. } => {
                expr.as_expr().and_then(|e| self.receiver_root(e))
            }
            _ => self
                .body
                .block_yield(recv_expr)
                .and_then(Operand::as_expr)
                .and_then(|e| self.receiver_root(e)),
        }
    }

    /// The parameter and field path a read of `field` of the walked `recv`
    /// reaches, where some [`ParamField`] lies along it.
    fn param_path(&self, recv: Operand, field: u32) -> Option<(u32, Vec<u32>)> {
        if self.param_fields.is_empty() {
            return None;
        }
        let (local, mut path) = match recv {
            Operand::Expr(e) => match self.body.exprs[e].kind {
                ExprKind::Local { index, .. }
                    if self.param_fields.iter().any(|p| p.local == index) =>
                {
                    (index, Vec::new())
                }
                _ => self.param_paths.get(self.value_of.get(&e)?)?.clone(),
            },
            Operand::Value(v) => self.param_paths.get(&v)?.clone(),
        };
        path.push(field);
        self.param_fields
            .iter()
            .any(|p| p.local == local && p.path.starts_with(&path))
            .then_some((local, path))
    }

    /// The [`ParamField`] a read of `field` of the walked `recv` reads.
    fn param_field(&self, recv: Operand, field: u32) -> Option<&ParamField> {
        let (local, path) = self.param_path(recv, field)?;
        self.param_fields
            .iter()
            .find(|p| p.local == local && p.path == path)
    }

    /// The per-call verdicts, as the loop summary reads them.
    fn call_facts(&self) -> CallFacts<'_> {
        CallFacts {
            pure_builtin: &self.pure_builtin_callees,
            pure: &self.pure_calls,
            receiver_immutable: &self.receiver_immutable_calls,
            ctfe_builtins: &self.ctfe_builtins,
            writes: &self.call_writes,
            fields: self.field_facts.as_ref(),
            param_fields: &self.param_fields,
        }
    }

    /// The local that seeded `recv`'s fields, where a place rooted elsewhere
    /// reaches it: its writes version them wherever they are read.
    fn seed_root_apart(&self, recv: Option<ValueId>, root: Option<u32>) -> Option<u32> {
        let seed = *self.seeded_roots.get(&recv?)?;
        (Some(seed) != root).then_some(seed)
    }

    /// The version a read of `field` of `recv`, through a place rooted at
    /// `root`, sees: what versions that root and the one that seeded `recv`.
    fn guarded_version_of(
        &self,
        recv: ValueId,
        root: Option<u32>,
        field: FieldSlot,
        holder: Holder,
    ) -> HeapVersion {
        let ver = self.heap_version_of(root, field, holder);
        match self.seed_root_apart(Some(recv), root) {
            Some(seed) => ver.max(self.heap_version_of(Some(seed), field, Holder::Frame)),
            None => ver,
        }
    }

    /// Bump what guards the object `local` holds, where another local seeded it.
    fn bump_seed_of(&mut self, local: u32) {
        let held = self.current_value.get(&local).copied();
        if let Some(seed) = self.seed_root_apart(held, Some(local)) {
            self.heap_state.bump_local(seed);
        }
    }

    fn heap_version_of(&self, root: Option<u32>, field: FieldSlot, holder: Holder) -> HeapVersion {
        let escaped = root.is_some_and(|r| self.mut_escaped.contains(&r));
        self.heap_state.version_of(root, field, escaped, holder)
    }

    /// Whose storage holds the fields of the object `recv_expr` (valued `recv`)
    /// evaluates to: a reference's pointee unless the frame built it.
    fn holder_of(&self, recv_expr: ExprId, recv: Option<ValueId>) -> Holder {
        if self
            .body
            .place_crosses_reference(recv_expr, self.type_table)
            && recv.is_none_or(|v| !self.owned_pointees.contains(&v))
        {
            let ty = self.body.exprs[recv_expr].type_id;
            Holder::Foreign(self.type_table.heap_object_key(ty))
        } else {
            Holder::Frame
        }
    }

    /// Invalidate the locals a call may mutate, and the storage behind a
    /// reference it may write ([`CallFacts::writes`]). One proven to mutate no
    /// local ([`CallFacts::pure`]) bumps that storage alone; otherwise every
    /// `mut_escaped` local is bumped — not just this call's arguments, since a
    /// mutable reference that escaped earlier may have been retained.
    fn bump_call_effects(&mut self, call: ExprId) {
        // A sequence builtin reaches an array's elements, never a struct field:
        // `array_set` writes into the object `repr` names and leaves `repr` and
        // `used` alone. Since the versions here guard struct-field reads only,
        // it invalidates none of them. An effect-free callee writes no field.
        if let ExprKind::Call { func_id, .. } = &self.body.exprs[call].kind
            && (self.ctfe_builtins.contains_key(func_id)
                || is_builtin_pure_call(&self.pure_builtin_callees, *func_id))
        {
            return;
        }
        let pure = self.pure_calls.contains(&call);
        if !pure {
            self.heap_state.bump_escaped();
        }
        let written = self.call_writes.get(&call);
        self.heap_state.bump_references(written);
        if pure {
            return;
        }
        // Iterate ascending local index, not `mut_escaped`'s insertion order:
        // opaque `ValueId`s and heap versions are handed out in visit order, so
        // this keeps the value graph a deterministic function of the program
        // regardless of how the alias sets were built (#1440).
        let locals = if std::mem::take(&mut self.rebump_all) {
            self.rebump.clear();
            self.mut_escaped_sorted.clone()
        } else {
            let mut noted = std::mem::take(&mut self.rebump);
            noted.sort_unstable();
            noted.dedup();
            noted
        };
        for l in locals {
            self.invalidate_local_with(l, |pool| pool.fresh_opaque_local(l));
        }
    }

    fn seed_params(&mut self, param_locals: &[u32]) {
        for &idx in param_locals {
            // A parameter's value re-emits as `local.get idx`, so the extractor
            // can materialise a promoted value over it.
            let opaque = self.pool.fresh_opaque_local(idx);
            self.set_local_value(idx, opaque);
        }
    }

    fn walk_block(&mut self, block: BlockId) {
        let stmts = self.body.blocks[block].stmts.clone();
        for s in stmts {
            self.walk_stmt(s);
        }
    }

    fn walk_stmt(&mut self, stmt: StmtId) {
        self.stmt_entry_version.insert(stmt, self.heap_state.next);
        match self.body.stmts[stmt].kind.clone() {
            StmtKind::Let {
                local_index, value, ..
            } => {
                let v = value
                    .and_then(|value| self.walk_operand(value))
                    .unwrap_or_else(|| self.pool.fresh_opaque_local(local_index));
                self.set_local_value(local_index, v);
                // `let x = S { f: lit, … }` binds `x` to a fresh opaque; seed
                // each pure field so a later `x.f` read forwards the literal.
                // A promoted constant binding has no struct fields / ref target.
                if let Some(ve) = value.and_then(Operand::as_expr) {
                    self.seed_struct_literal_fields(local_index, v, ve);
                    self.update_ref_target(local_index, ve);
                }
            }
            StmtKind::LetDestructure { pattern, value, .. } => {
                self.walk_operand(value);
                // Destructured bindings are Opaque for now; field-projection
                // Value kinds for them are a follow-up.
                self.bind_pattern_opaque(pattern);
            }
            StmtKind::Expr(e) => {
                self.walk_operand(e);
            }
            StmtKind::Return { value } => {
                if let Some(v) = value {
                    self.walk_operand(v);
                }
            }
            StmtKind::Break { value, .. } => {
                if let Some(v) = value {
                    self.walk_operand(v);
                }
            }
            StmtKind::Continue => {}
            StmtKind::If {
                condition,
                then_block,
                else_block,
            } => {
                let cond_v = self.walk_operand(condition);
                let pre = self.flow_snapshot();
                self.walk_block(then_block);
                let then_arm = FlowArm {
                    falls_through: self.block_falls_through(then_block),
                    state: self.flow_snapshot(),
                };
                self.flow_restore(&pre);
                let else_arm = if let Some(eb) = else_block {
                    self.walk_block(eb);
                    let arm = FlowArm {
                        falls_through: self.block_falls_through(eb),
                        state: self.flow_snapshot(),
                    };
                    self.flow_restore(&pre);
                    arm
                } else {
                    FlowArm {
                        state: pre.clone(),
                        falls_through: true,
                    }
                };
                self.flow_join_two(cond_v, &pre, then_arm, else_arm);
            }
            StmtKind::Loop { body: lb } => {
                self.walk_loop(lb);
            }
            StmtKind::LabeledBlock { block, .. } => {
                // A `break` to this label (or an enclosing one) can carry a
                // write whose effect never reaches the fall-through state.
                // Mark every local written anywhere in the subtree Opaque;
                // a fall-through-diff check would miss break-only-path
                // writes.
                self.walk_block(block);
                self.dirty_all_writes_in_block(block);
                self.heap_state.bump_all();
            }
        }
    }

    /// Walk `expr` and return its `ValueGraph` id if the expression is pure.
    /// Impure expressions return `None`; their pure children are still walked
    /// for their side of the side-table.
    fn walk_expr(&mut self, expr: ExprId) -> Option<ValueId> {
        let id = self.compute_value(expr);
        if let Some(id) = id {
            if let ExprKind::FieldAccess {
                expr: inner,
                field_index,
                ..
            } = self.body.exprs[expr].kind
                && let Some(path) = self.param_path(inner, field_index)
            {
                self.param_paths.insert(id, path);
            }
            self.value_of.insert(expr, id);
            // Record the source type so extraction can materialise this value
            // once the typed `ExprNode` is promoted away.
            self.pool.set_type(id, self.body.exprs[expr].type_id);
        }
        id
    }

    /// Walk an operand: a promoted pure value is its own id; an effectful
    /// subtree walks its skeleton.
    fn walk_operand(&mut self, op: Operand) -> Option<ValueId> {
        match op {
            Operand::Value(v) => Some(v),
            Operand::Expr(e) => self.walk_expr(e),
        }
    }

    fn compute_value(&mut self, expr: ExprId) -> Option<ValueId> {
        match self.body.exprs[expr].kind.clone() {
            // ---- Literals ----
            // Orphaned tombstone: no value.
            ExprKind::Dead => None,

            // ---- Local read ----
            ExprKind::Local { index, .. } => Some(self.read_local(index)),

            // ---- Pure arithmetic ----
            ExprKind::Binary { left, op, right } => {
                // Always walk both operands for their side effects on
                // `current_value` and `heap_state`, even when one of them is
                // impure (a `?` short-circuit on `lhs` would skip the rhs
                // walk and miss any local assignments / heap writes inside
                // it).
                let lhs = self.walk_operand(left);
                let rhs = if matches!(op, NirBinaryOp::And | NirBinaryOp::Or) {
                    // Short-circuit `&&` / `||`: the rhs runs conditionally, so
                    // its effects "may or may not have happened" — any local it
                    // mutates goes Opaque and any field it writes is
                    // invalidated (both below). Else `false && { x = 2; true }`
                    // would commit `x = 2` and forward the never-stored value.
                    self.forget_fresh_invalidations();
                    let saved_cur = self.current_value.clone();
                    let rhs = self.walk_operand(right);
                    // A local the rhs bound for the first time is as conditional
                    // as one it rebound.
                    let changed: IndexSet<u32> = self
                        .current_value
                        .iter()
                        .filter_map(|(&k, &v)| (saved_cur.get(&k) != Some(&v)).then_some(k))
                        .collect();
                    for &k in &changed {
                        let opaque = self.pool.fresh_opaque();
                        self.set_local_value(k, opaque);
                    }
                    // A reference the conditionally-run rhs reassigned (or whose
                    // pointee it reassigned) no longer has a known target.
                    self.drop_ref_targets_for(&changed);
                    // Invalidate only what the rhs writes, not a blanket
                    // `bump_all`: a pure rhs leaves unrelated fields intact.
                    if let Some(re) = right.as_expr() {
                        let eff = collect_node_heap_effects(
                            self.body,
                            &self.call_facts(),
                            NodeRef::Expr(re),
                        );
                        self.apply_loop_heap_effects(&eff);
                    }
                    rhs
                } else {
                    self.walk_operand(right)
                };
                let lhs = lhs?;
                let rhs = rhs?;
                let result_type = self.body.exprs[expr].type_id;
                if let Some(folded) = self.fold_binary_const(op, lhs, rhs, left, right, result_type)
                {
                    return Some(folded);
                }
                Some(self.pool.binary(op, lhs, rhs, result_type))
            }
            ExprKind::Unary { op, expr: inner } => {
                if op.is_pooled() {
                    let operand = self.walk_operand(inner)?;
                    let result_type = self.body.exprs[expr].type_id;
                    if let Some(folded) = self.fold_unary_const(op, operand, inner, result_type) {
                        return Some(folded);
                    }
                    Some(self.pool.unary(op, operand, result_type))
                } else {
                    // Still walk the child, so pure subtrees under a `&` land
                    // in `value_of`; only this expr goes unnamed.
                    self.walk_operand(inner);
                    None
                }
            }
            ExprKind::Cast {
                expr: inner,
                target_type,
            } => {
                let operand = self.walk_operand(inner)?;
                Some(self.pool.cast(operand, target_type))
            }

            // ---- Mutation: side-effect, never pure ----
            ExprKind::Assign { target, value } => {
                // Walk target operands FIRST: runtime evaluates the place
                // (receiver / index / deref operand) before the stored
                // value, so a write inside `value` must not be visible to
                // those reads.
                let target_kind = self.body.exprs[target].kind.clone();
                // Capture the field place's root local, receiver `ValueId`,
                // whether it is a bare `Local`, and whose storage it reaches —
                // so the post-bump version can be seeded for store→load
                // forwarding.
                let field_place = match &target_kind {
                    ExprKind::Local { .. } => None,
                    // An assign target is an lvalue, so its receiver is a place
                    // (never promoted); `Some` here matches the consumer's `expect`.
                    ExprKind::FieldAccess { expr: recv, .. } => {
                        let recv_e = recv
                            .as_expr()
                            .expect("assign-target field receiver is a place");
                        let bare_local =
                            matches!(&self.body.exprs[recv_e].kind, ExprKind::Local { .. });
                        // Resolve the receiver as a read of it resolves — a
                        // write through `&mut x` must seed `x`'s slot, or the
                        // read that looks through the reference finds nothing.
                        if let Some((pointee_vn, pointee)) = self.reference_lookthrough(recv_e) {
                            self.walk_operand(*recv);
                            Some((Some(pointee), Some(pointee_vn), true, Holder::Frame))
                        } else {
                            let root = self.receiver_root(recv_e);
                            let recv_v = self.walk_operand(*recv);
                            let holder = self.holder_of(recv_e, recv_v);
                            Some((root, recv_v, bare_local, holder))
                        }
                    }
                    _ => {
                        self.walk_expr(target);
                        None
                    }
                };
                let v = self
                    .walk_operand(value)
                    .unwrap_or_else(|| self.pool.fresh_opaque());
                match target_kind {
                    ExprKind::Local { index, .. } => {
                        self.set_local_value(index, v);
                        // `local = S { f: lit, … }` rebinds `local` to a fresh
                        // object; seed each pure field like the `Let` case so a
                        // later `local.f` read forwards the literal.
                        if let Some(ve) = value.as_expr() {
                            self.seed_struct_literal_fields(index, v, ve);
                            self.update_ref_target(index, ve);
                        }
                    }
                    ExprKind::FieldAccess {
                        expr: recv,
                        field_index,
                        ..
                    } => {
                        let (root, recv_v, bare_local, holder) = field_place.expect("field target");
                        let slot =
                            FieldSlot::of(self.type_table, self.operand_type(recv), field_index);
                        // What a read of the place sees just before the store,
                        // as the `FieldAccess` read arm resolves it.
                        if let Some(rv) = recv_v
                            && root.is_some()
                        {
                            let ver = self.guarded_version_of(rv, root, slot, holder);
                            let same = match self.field_store.get(&(rv, field_index, ver)) {
                                Some(&held) => held == v,
                                None => {
                                    *self.pool.kind(v)
                                        == ValueKind::FieldAccess {
                                            receiver: rv,
                                            field_index,
                                            heap_ver: ver,
                                        }
                                }
                            };
                            self.unchanged.insert(expr, same);
                        }
                        // A non-aliased bare-`Local` root takes the precise
                        // per-slot bump — a write to `a.f` leaves every other
                        // object's `f` untouched. An aliased root, or a deeper
                        // place (`a.b.f`, whose pointee may be shared), bumps
                        // the field globally so every alias of `f` is
                        // invalidated.
                        let seed = self.seed_root_apart(recv_v, root);
                        // A reference whose pointee is unknown may point
                        // inside a local (`&mut b.slot` out of a block's
                        // value), which no alias group pairs it with.
                        if let Holder::Foreign(_) = holder {
                            for &local in &self.interior_referenced {
                                self.heap_state.bump_local(local);
                            }
                        }
                        match root {
                            Some(r)
                                if bare_local
                                    && !self.aliased.contains(&r)
                                    && seed.is_none_or(|s| !self.aliased.contains(&s)) =>
                            {
                                self.heap_state.bump_slot(r, slot);
                                if let Some(s) = seed {
                                    self.heap_state.bump_slot(s, slot);
                                }
                            }
                            _ => self.heap_state.bump_field_global(slot),
                        }
                        // Seed forwarding: a later `recv.f` read computes the
                        // version this store's place does, and so forwards `v`
                        // until a write bumps it.
                        if let Some(rv) = recv_v
                            && root.is_some()
                        {
                            let ver = self.guarded_version_of(rv, root, slot, holder);
                            self.field_store.insert((rv, field_index, ver), v);
                            self.stored.insert(expr, v);
                        }
                    }
                    _ => {
                        self.heap_state.bump_all();
                    }
                }
                None
            }
            ExprKind::GlobalVarSet { value, .. } => {
                self.walk_operand(value);
                // Globals share the heap from the optimizer's perspective.
                self.heap_state.bump_all();
                None
            }

            // ---- Control-flow expressions ----
            ExprKind::If {
                condition,
                then_branch,
                else_branch,
            } => {
                let cond_v = self.walk_operand(condition);
                let pre = self.flow_snapshot();
                self.walk_block(then_branch);
                let then_arm = FlowArm {
                    falls_through: self.block_falls_through(then_branch),
                    state: self.flow_snapshot(),
                };
                self.flow_restore(&pre);
                let else_arm = if let Some(eb) = else_branch {
                    self.walk_block(eb);
                    let arm = FlowArm {
                        falls_through: self.block_falls_through(eb),
                        state: self.flow_snapshot(),
                    };
                    self.flow_restore(&pre);
                    arm
                } else {
                    FlowArm {
                        state: pre.clone(),
                        falls_through: true,
                    }
                };
                self.flow_join_two(cond_v, &pre, then_arm, else_arm);
                None
            }
            ExprKind::LabeledBlock {
                block, ref label, ..
            } => {
                // The break-only-write hazard the `StmtKind::LabeledBlock` arm
                // names is a hazard of the break, not of the block: a jump out
                // of the middle leaves the writes after it undone. Where
                // nothing breaks to the label the statements simply run.
                if self.body.breaks_to(NodeRef::Block(block), label) {
                    self.walk_block(block);
                    self.dirty_all_writes_in_block(block);
                    self.heap_state.bump_all();
                    return None;
                }
                // A single-expression block `{ e }` (e.g. an inlined getter
                // `{ x.used }`) forwards `e`'s value, so a later read unifies
                // with the same access written directly. Multi-statement blocks
                // stay opaque: forwarding the tail would let CSE drop the side
                // effects of the leading statements (e.g. `{ cold_path(); e }`).
                let tail = if let [only] = self.body.blocks[block].stmts[..]
                    && let StmtKind::Expr(Operand::Expr(e)) = &self.body.stmts[only].kind
                {
                    Some(*e)
                } else {
                    None
                };
                if let Some(e) = tail {
                    self.walk_expr(e)
                } else {
                    self.walk_block(block);
                    None
                }
            }
            ExprKind::Match { expr: scrut, arms } => {
                self.walk_operand(scrut);
                self.walk_match_arms(&arms);
                None
            }
            ExprKind::Switch {
                scrutinee,
                arms,
                default,
                ..
            } => {
                self.walk_operand(scrutinee);
                let pre = self.flow_snapshot();
                let mut flow_arms: Vec<FlowArm> = Vec::with_capacity(arms.len() + 1);
                for arm in arms.iter().copied().chain(std::iter::once(default)) {
                    self.flow_restore(&pre);
                    self.walk_block(arm);
                    flow_arms.push(FlowArm {
                        falls_through: self.block_falls_through(arm),
                        state: self.flow_snapshot(),
                    });
                }
                self.flow_join_n(&pre, flow_arms);
                None
            }

            // ---- Heap-bearing reads ----
            ExprKind::FieldAccess {
                expr: inner,
                field_index,
                ..
            } => {
                // The receiver must be a pure value for the FieldAccess to
                // get a ValueId — an impure receiver (a Call result, for
                // instance) propagates None.
                let walked = self.walk_operand(inner)?;
                if let Some(&ParamField { value, ty, .. }) = self.param_field(inner, field_index) {
                    return Some(self.pool.int_typed(value, ty));
                }
                // Reference look-through: a read `r.f` where `r = &v` forwards
                // from `v`'s field slot (the pointee's current VN / root),
                // using `v`'s live slot state so a stale forward is impossible.
                // A promoted `Operand::Value` receiver has no skeleton place: no
                // reference target and no receiver root local.
                let inner_e = inner.as_expr();
                let (recv, root, holder) = match inner_e
                    .and_then(|ie| self.reference_lookthrough(ie))
                {
                    Some((pointee_vn, pointee)) => (pointee_vn, Some(pointee), Holder::Frame),
                    None => (
                        walked,
                        inner_e.and_then(|ie| self.receiver_root(ie)),
                        inner_e
                            .map_or(Holder::Foreign(None), |ie| self.holder_of(ie, Some(walked))),
                    ),
                };
                if self.is_immutable_field(self.operand_type(inner), field_index)
                    && let Some(&built) = self.immutable_fields.get(&(recv, field_index))
                {
                    return Some(built);
                }
                let slot = FieldSlot::of(self.type_table, self.operand_type(inner), field_index);
                let heap_ver = self.guarded_version_of(recv, root, slot, holder);
                // Store→load forwarding: a value stored to this exact
                // `(receiver, field, version)` is the value this read sees.
                if let Some(&stored) = self.field_store.get(&(recv, field_index, heap_ver)) {
                    compiler_trace!(
                        "vg_field",
                        "[{}] hit: recv={recv:?} field={field_index} -> {stored:?}",
                        self.trace_id
                    );
                    return Some(stored);
                }
                compiler_trace!(
                    "vg_field",
                    "[{}] miss: recv={recv:?} field={field_index} root={root:?} ver={heap_ver:?}, \
                     {} store(s) seeded for that field",
                    self.trace_id,
                    self.field_store
                        .keys()
                        .filter(|(_, f, _)| *f == field_index)
                        .count()
                );
                Some(self.pool.field_access(recv, field_index, heap_ver))
            }
            ExprKind::Index { expr: inner, index } => {
                self.walk_operand(inner);
                self.walk_operand(index);
                None
            }
            ExprKind::VariantTag { expr: inner }
            | ExprKind::VariantTest { expr: inner, .. }
            | ExprKind::VariantPayload { expr: inner, .. } => {
                self.walk_operand(inner);
                None
            }

            // ---- Allocation-bearing constructors (Skel-side per Q1) ----
            ExprKind::StructLiteral { fields, .. } => {
                for f in fields {
                    self.walk_operand(f.value);
                }
                None
            }
            ExprKind::TupleLiteral { elements } => {
                for e in elements {
                    self.walk_operand(e);
                }
                None
            }
            ExprKind::ArrayLiteral { elements } => {
                let len = self.pool.int_typed(elements.len() as u64, TypeTable::I32);
                for e in elements {
                    self.walk_operand(e);
                }
                Some(self.record_array(len))
            }
            ExprKind::VariantConstruct { payload, .. } => {
                self.walk_operand(payload);
                None
            }
            // An enum case is a compile-time scalar constant: its discriminant.
            // Interning it as the integer it lowers to (`WirInstr::I32Const`)
            // makes every constant-propagating rule — store→load forwarding,
            // copy propagation, CSE — see through a `let k = Enum::Case`.
            ExprKind::EnumConstruct {
                enum_type,
                case_index,
                ..
            } => Some(self.pool.int_typed(u64::from(case_index), enum_type)),
            ExprKind::ClosureToCanonical { functor, .. } => {
                self.walk_operand(functor);
                None
            }

            // ---- Calls (effectful, may write the heap) ----
            ExprKind::Call { func_id, args, .. } => {
                let builtin = self.ctfe_builtins.get(&func_id).copied();
                let arg = args.first().map(|a| a.expr);
                for a in &args {
                    self.walk_operand(a.expr);
                }
                self.bump_call_effects(expr);
                match (builtin, arg) {
                    (Some(CtfeBuiltin::ArrayNew), Some(len)) => self.allocated_array(len),
                    (Some(CtfeBuiltin::ArrayLen), Some(array)) => self.known_array_len(array),
                    (Some(CtfeBuiltin::IsMoved), Some(place)) => self.known_moved(place),
                    _ => None,
                }
            }
            ExprKind::CmRawCall { args, .. } => {
                for a in args {
                    self.walk_operand(a);
                }
                // Raw CM calls have opaque captures; stay fully conservative.
                self.heap_state.bump_all();
                None
            }
            ExprKind::IndirectCall { callee, args, .. } => {
                self.walk_operand(callee);
                for a in args {
                    self.walk_operand(a);
                }
                self.heap_state.bump_all();
                None
            }

            // ---- Other Skel-side leaves ----
            // Named by the pool, a literal keeps its identity through a binding
            // rather than going opaque at the first `let`.
            ExprKind::PackedArray(data) => {
                let ty = self.body.exprs[expr].type_id;
                data.to_value(ty).map(|seq| self.pool.constant(&seq, ty))
            }
            ExprKind::GlobalVarGet { .. } => None,
        }
    }

    /// Seed the field-store map from a `let x = S { f: v, … }` binding so a
    /// later `x.f` read forwards `v`. Wrappers are peered through to the
    /// sole producing tail: an unlabeled `Block`'s trailing expression, or a
    /// `LabeledBlock` whose only `break label:` is the trailing
    /// value-carrying statement (any other break to the label means
    /// multiple producers — stop, soundness over coverage).
    fn seed_struct_literal_fields(&mut self, root: u32, recv: ValueId, value_expr: ExprId) {
        let producer = match self.field_source(value_expr) {
            Some(FieldSource::Literal(literal)) => literal,
            // The producing tail is a bare `Local` (e.g. inlining
            // `fn f(mut p: S) -> S { p = S { … }; return p }` makes the
            // break value the reassigned local `p`, not the literal). Copy
            // that local's live field slots to the new binding — value
            // semantics deep-copy the struct, so the binding observes the
            // same field constants.
            Some(FieldSource::Local(producer, src)) => {
                self.copy_local_field_slots(producer, src, root, recv);
                return;
            }
            Some(FieldSource::Call(call)) => {
                self.seed_returned_fields(recv, call);
                return;
            }
            None => return,
        };
        let ExprKind::StructLiteral { fields, .. } = &self.body.exprs[producer].kind else {
            unreachable!("`field_source` peels to a struct literal");
        };
        let owner = self.body.exprs[producer].type_id;
        self.owned_pointees.insert(recv);
        self.seeded_roots.insert(recv, root);
        // Clone out the (field_index, value-expr) pairs to release the body
        // borrow before mutating `field_store`.
        let pairs: Vec<(u32, Operand)> = fields.iter().map(|f| (f.field_index, f.value)).collect();
        let attempted = pairs.len();
        let mut seeded = 0;
        for (field_index, field_value) in pairs {
            if let Some((pointee, _)) = self.body.referenced_local(field_value)
                && !self.assigned_fields.contains(&field_index)
            {
                // `assigned_fields` sees this body only, so a callee could
                // repoint the field and leave the entry naming the old local.
                // It reaches nothing: taking `&` made the pointee escape, and an
                // impure call moves the escaped generation, so the read that
                // follows one matches no store this seeded.
                assert!(
                    self.aliased.contains(&pointee) || self.mut_escaped.contains(&pointee),
                    "a referenced local escapes, so a stale pointee outlives no call"
                );
                compiler_trace!(
                    "vg_field",
                    "[{}] field {field_index} of {recv:?} refers to local {pointee}",
                    self.trace_id
                );
                self.field_ref_targets.insert((recv, field_index), pointee);
            }
            // A field holding a fresh aggregate names it by an opaque value of
            // its own, whose fields are seeded in turn: they are read through
            // the same root, whose writes version both levels.
            let nested = field_value.as_expr().filter(|&e| {
                matches!(
                    self.field_source(e),
                    Some(FieldSource::Literal(_) | FieldSource::Call(_))
                )
            });
            let fv = match nested {
                Some(_) => Some(self.pool.fresh_opaque()),
                None => self.walked_value(field_value),
            };
            if let Some(fv) = fv {
                let slot = FieldSlot::of(self.type_table, owner, field_index);
                let ver = self.heap_version_of(Some(root), slot, Holder::Frame);
                self.field_store.insert((recv, field_index, ver), fv);
                if self.is_immutable_field(owner, field_index) {
                    self.immutable_fields.insert((recv, field_index), fv);
                }
                seeded += 1;
                if let Some(nested) = nested {
                    self.seed_struct_literal_fields(root, fv, nested);
                }
            }
        }
        compiler_trace!(
            "vg_field",
            "[{}] seed local {root} ({}): {seeded} of {attempted} fields, recv={recv:?}",
            self.trace_id,
            match &self.body.exprs[producer].kind {
                ExprKind::StructLiteral { struct_name, .. } => struct_name.as_str(),
                _ => "",
            }
        );
    }

    /// Seed the fields of `call`'s result, `recv`, that hold one of its
    /// arguments or a constant. Each is one no assignment writes, so that value
    /// is what every later read of it sees.
    fn seed_returned_fields(&mut self, recv: ValueId, call: ExprId) {
        let ExprKind::Call { func_id, args, .. } = &self.body.exprs[call].kind else {
            unreachable!("`field_source` names a call");
        };
        let facts = Arc::clone(
            self.field_facts
                .as_ref()
                .expect("`field_source` read the facts"),
        );
        // The callee built the object, so the frame owns it as it owns a literal.
        self.owned_pointees.insert(recv);
        for (field, held) in facts.returned_fields(*func_id) {
            let value = match held {
                Returned::Arg(position) => self.walked_value(args[*position].expr),
                Returned::Const(kind) => Some(reintern_const(&mut self.pool, kind.clone())),
            };
            if let Some(value) = value {
                self.immutable_fields.insert((recv, *field), value);
            }
        }
    }

    /// What gives `expr`'s value its fields, peeled through the wrappers that
    /// leave one producer: a reference (`let r = &S { … }`, as the inlined
    /// `len(&self)` binds `self`, seeds `r` from `S`, the pointee having no
    /// local of its own), and a block with one yielded value. Several
    /// producers leave no one to peel towards.
    fn field_source(&self, expr: ExprId) -> Option<FieldSource> {
        let mut producer = expr;
        loop {
            match &self.body.exprs[producer].kind {
                ExprKind::StructLiteral { .. } => return Some(FieldSource::Literal(producer)),
                ExprKind::Call { func_id, .. }
                    if self
                        .field_facts
                        .as_ref()
                        .is_some_and(|f| !f.returned_fields(*func_id).is_empty()) =>
                {
                    return Some(FieldSource::Call(producer));
                }
                ExprKind::Local { index, .. } => {
                    return Some(FieldSource::Local(producer, *index));
                }
                ExprKind::Unary {
                    op: NirUnaryOp::Ref | NirUnaryOp::MutRef,
                    expr: inner,
                } => producer = inner.as_expr()?,
                ExprKind::LabeledBlock { .. } => {
                    producer = self.body.block_yield(producer)?.as_expr()?;
                }
                _ => return None,
            }
        }
    }

    /// Copy `src`'s currently-live field slots onto the new binding
    /// `(dst_root, dst_recv)` — for `let dst = …` whose producing tail is a
    /// bare `Local src` (the inlined `mut`-param-return shape), where value
    /// semantics make `dst` observe `src`'s field constants. Keyed by the
    /// destination's own version, so a later write bumps the field version and
    /// the stale copy becomes unreachable (the seeding monotonicity argument).
    fn copy_local_field_slots(
        &mut self,
        src_expr: ExprId,
        src: u32,
        dst_root: u32,
        dst_recv: ValueId,
    ) {
        if src == dst_root {
            return;
        }
        // The scan below is O(field_store); short-circuit the common case of a
        // function that seeded no struct-literal fields at all.
        if self.field_store.is_empty() {
            return;
        }
        let Some(&src_recv) = self.current_value.get(&src) else {
            return;
        };
        // `dst` holds a copy of what `src` holds, so the same storage holds
        // its fields.
        let holder = self.holder_of(src_expr, Some(src_recv));
        let owner = self.body.exprs[src_expr].type_id;
        let slot = |field| FieldSlot::of(self.type_table, owner, field);
        // Collect the live (field, value) pairs first to release the borrow on
        // `field_store` before inserting.
        let live: Vec<(u32, ValueId)> = self
            .field_store
            .iter()
            .filter_map(|(&(recv, field, ver), &stored)| {
                (recv == src_recv
                    && ver == self.guarded_version_of(src_recv, Some(src), slot(field), holder))
                .then_some((field, stored))
            })
            .collect();
        for (field, stored) in live {
            let dst_ver = self.guarded_version_of(dst_recv, Some(dst_root), slot(field), holder);
            self.field_store.insert((dst_recv, field, dst_ver), stored);
        }
    }

    fn read_local(&mut self, idx: u32) -> ValueId {
        if let Some(&v) = self.current_value.get(&idx) {
            if self.fresh_invalidations.swap_remove(&idx) {
                self.note_rebump(idx);
            }
            v
        } else {
            // Unbound locals shouldn't occur on well-typed NIR; cache a
            // fresh Opaque so subsequent reads agree.
            let v = self.pool.fresh_opaque_local(idx);
            self.set_local_value(idx, v);
            v
        }
    }

    fn bind_pattern_opaque(&mut self, pat: PatId) {
        match self.body.pats[pat].kind.clone() {
            PatKind::Binding { local_index, .. } => {
                let v = self.pool.fresh_opaque_local(local_index);
                self.set_local_value(local_index, v);
            }
            PatKind::Tuple(children, _) => {
                for c in children {
                    self.bind_pattern_opaque(c);
                }
            }
            PatKind::Or(children) => {
                for c in children {
                    self.bind_pattern_opaque(c);
                }
            }
            PatKind::Variant { bindings, .. } => {
                for c in bindings {
                    self.bind_pattern_opaque(c);
                }
            }
            PatKind::Struct { fields, .. } => {
                for f in fields {
                    self.bind_pattern_opaque(f.pattern);
                }
            }
            PatKind::ConstantValue { expr } => {
                self.walk_operand(expr);
            }
            PatKind::Wildcard
            | PatKind::Literal(_)
            | PatKind::Enum { .. }
            | PatKind::Range { .. } => {}
        }
    }

    /// Capture all flow-sensitive state (`current_value`, `heap_state`,
    /// `ref_targets`) at the current program point as one [`FlowSnapshot`].
    fn flow_snapshot(&mut self) -> FlowSnapshot {
        self.forget_fresh_invalidations();
        FlowSnapshot {
            current_value: self.current_value.clone(),
            heap: self.heap_state.snapshot(),
            ref_targets: self.ref_targets.clone(),
        }
    }

    /// Reset all flow-sensitive state to a previously captured snapshot. Used
    /// between branch arms so each arm walks from the common pre-branch state.
    fn flow_restore(&mut self, snap: &FlowSnapshot) {
        self.forget_fresh_invalidations();
        self.current_value.clone_from(&snap.current_value);
        self.heap_state.restore(snap.heap.clone());
        self.ref_targets.clone_from(&snap.ref_targets);
    }

    fn set_local_value(&mut self, idx: u32, v: ValueId) {
        self.fresh_invalidations.swap_remove(&idx);
        self.note_rebump(idx);
        self.current_value.insert(idx, v);
    }

    /// `idx` holds what a call may change, where a call may change it.
    fn note_rebump(&mut self, idx: u32) {
        if self.mut_escaped.contains(&idx) {
            self.rebump.push(idx);
        }
    }

    /// Every invalidation counts as observed: a call may change any local.
    fn forget_fresh_invalidations(&mut self) {
        self.fresh_invalidations.clear();
        self.rebump_all = true;
    }

    fn invalidate_local_with(&mut self, idx: u32, mint: impl FnOnce(&mut ValuePool) -> ValueId) {
        if self.current_value.contains_key(&idx) && self.fresh_invalidations.insert(idx) {
            let opaque = mint(&mut self.pool);
            self.current_value.insert(idx, opaque);
        }
    }

    fn invalidate_local(&mut self, idx: u32) {
        self.invalidate_local_with(idx, ValuePool::fresh_opaque);
    }

    /// Join an if-style two-arm endpoint over all three flow components at
    /// once: values via [`Builder::merge_two_arms`] (Select-aware), heap via
    /// [`Builder::join_heap`], references via [`Builder::merge_ref_targets`].
    fn flow_join_two(
        &mut self,
        cond_v: Option<ValueId>,
        pre: &FlowSnapshot,
        then_arm: FlowArm,
        else_arm: FlowArm,
    ) {
        // Start from the pre-branch base so arm-local bindings (keys absent
        // from `pre`) do not leak past the merge; `merge_two_arms` then
        // overwrites every pre-branch key with its joined value.
        self.current_value.clone_from(&pre.current_value);
        self.merge_two_arms(
            cond_v,
            &pre.current_value,
            &then_arm.state.current_value,
            &else_arm.state.current_value,
        );
        self.merge_ref_targets(&[then_arm.state.ref_targets, else_arm.state.ref_targets]);
        self.join_heap(
            &pre.heap,
            &[
                (then_arm.state.heap, then_arm.falls_through),
                (else_arm.state.heap, else_arm.falls_through),
            ],
        );
    }

    /// Join an n-arm endpoint (Switch / Match) over all three flow components
    /// at once. Consumes the arms to split them into the per-component vectors
    /// the underlying joins expect without extra clones.
    fn flow_join_n(&mut self, pre: &FlowSnapshot, arms: Vec<FlowArm>) {
        let mut states: Vec<IndexMap<u32, ValueId>> = Vec::with_capacity(arms.len());
        let mut heaps: Vec<(HeapSnapshot, bool)> = Vec::with_capacity(arms.len());
        let mut refs: Vec<IndexMap<u32, u32>> = Vec::with_capacity(arms.len());
        for a in arms {
            states.push(a.state.current_value);
            heaps.push((a.state.heap, a.falls_through));
            refs.push(a.state.ref_targets);
        }
        // See `flow_join_two`: reset to the pre-branch base before merging.
        self.current_value.clone_from(&pre.current_value);
        self.merge_n_arms(&pre.current_value, &states);
        self.merge_ref_targets(&refs);
        self.join_heap(&pre.heap, &heaps);
    }

    /// Merge an if-style two-arm structural endpoint. For each local that
    /// existed before the branch:
    /// - Both arms agree → keep that value.
    /// - Arms differ AND `cond_v` is known → hash-cons a `Select`.
    /// - Otherwise → fresh `Opaque` (the merged value is unknown).
    ///
    /// New bindings introduced inside a single arm are dropped from the
    /// post-merge state — they are scoped to the arm in well-formed NIR.
    fn merge_two_arms(
        &mut self,
        cond_v: Option<ValueId>,
        saved: &IndexMap<u32, ValueId>,
        then_state: &IndexMap<u32, ValueId>,
        else_state: &IndexMap<u32, ValueId>,
    ) {
        self.assert_join_point();
        for (i, (&idx, &saved_v)) in saved.iter().enumerate() {
            let then_v = arm_value_at(then_state, i, idx);
            let else_v = arm_value_at(else_state, i, idx);
            let merged = if then_v == else_v {
                then_v
            } else if self.only_held_by(idx, [then_v, else_v]) {
                self.pool.fresh_opaque_local(idx)
            } else if let Some(cond) = cond_v {
                self.pool.select(cond, then_v, else_v)
            } else {
                self.pool.fresh_opaque()
            };
            if merged != saved_v {
                self.current_value[i] = merged;
            }
        }
    }

    /// A join follows a snapshot or a restore, which leave no invalidation
    /// fresh and make the next call rebump every escaped local. Setting a local
    /// there is then only the write, so a merge writes the locals that changed.
    fn assert_join_point(&self) {
        assert!(self.fresh_invalidations.is_empty() && self.rebump_all);
    }

    /// Merge n arms (Match / Switch). For each pre-branch local: if every
    /// arm agrees, keep that value; otherwise fall back to `Opaque`. N-ary
    /// `Select` chains are not yet constructed.
    fn merge_n_arms(
        &mut self,
        saved: &IndexMap<u32, ValueId>,
        arm_states: &[IndexMap<u32, ValueId>],
    ) {
        self.assert_join_point();
        for (i, (&idx, &saved_v)) in saved.iter().enumerate() {
            let mut consensus: Option<ValueId> = None;
            let mut diverged = false;
            for arm in arm_states {
                let arm_v = arm_value_at(arm, i, idx);
                match consensus {
                    None => consensus = Some(arm_v),
                    Some(c) if c == arm_v => {}
                    Some(_) => {
                        diverged = true;
                        break;
                    }
                }
            }
            let merged = if !diverged {
                consensus.unwrap_or(saved_v)
            } else if self.only_held_by(idx, arm_states.iter().map(|arm| arm_value_at(arm, i, idx))) {
                self.pool.fresh_opaque_local(idx)
            } else {
                self.pool.fresh_opaque()
            };
            if merged != saved_v {
                self.current_value[i] = merged;
            }
        }
    }

    /// Whether every arm leaves `idx` holding a value known only as what `idx`
    /// holds: what each arm knows of it is no more than the join knows, so the
    /// join keeps that much.
    fn only_held_by(&self, idx: u32, arm_values: impl IntoIterator<Item = ValueId>) -> bool {
        arm_values.into_iter().all(|v| {
            matches!(self.pool.kind(v), ValueKind::Opaque(o) if self.pool.opaque_local(*o) == Some(idx))
        })
    }

    /// Join `ref_targets` across branch arms walked from a common pre-state:
    /// a `r → v` look-through survives only if every arm ends with that exact
    /// mapping. A reference reassigned (or cleared) in some arm becomes unknown
    /// and is dropped, so a post-branch `r.f` re-derives rather than forwarding
    /// a stale pointee. This is the `ref_targets` counterpart to
    /// [`Builder::merge_n_arms`]: a diverging reference is dropped exactly as a
    /// diverging value falls to `Opaque`. Each `arm_refs` entry is the arm's
    /// post-walk map, so an entry untouched by every arm (inherited from the
    /// shared pre-state) is present in all and survives.
    fn merge_ref_targets(&mut self, arm_refs: &[IndexMap<u32, u32>]) {
        let Some((first, rest)) = arm_refs.split_first() else {
            return;
        };
        let mut merged: IndexMap<u32, u32> = IndexMap::default();
        for (&r, &v) in first {
            if rest.iter().all(|a| a.get(&r) == Some(&v)) {
                merged.insert(r, v);
            }
        }
        self.ref_targets = merged;
    }

    /// Drop `ref_targets` entries a loop / labeled-block body may invalidate by
    /// reassigning `writes`: a reference among `writes` loses its known target,
    /// and a reference whose pointee is among `writes` may point at a moved
    /// object. The `ref_targets` counterpart to those constructs' `Opaque`
    /// reassignment of `current_value` for the same locals.
    fn drop_ref_targets_for(&mut self, writes: &IndexSet<u32>) {
        self.ref_targets
            .retain(|src, pointee| !writes.contains(src) && !writes.contains(pointee));
    }

    /// Join the heap state at a branch endpoint: a generation keeps its
    /// pre-branch version iff every fall-through arm left it unchanged, else
    /// bumps fresh. Arms terminated by `break` / `return` / `continue` are
    /// excluded, their writes never reaching past the branch; with none left the
    /// post-state is `pre`. Each overlay joins independently.
    fn join_heap(&mut self, pre: &HeapSnapshot, arms: &[(HeapSnapshot, bool)]) {
        let live: Vec<&HeapSnapshot> = arms
            .iter()
            .filter_map(|(h, falls)| falls.then_some(h))
            .collect();
        if live.is_empty() {
            self.heap_state.restore(pre.clone());
            return;
        }
        let default_changed = live
            .iter()
            .any(|a| a.default_version != pre.default_version);
        let new_default = if default_changed {
            self.heap_state.fresh()
        } else {
            pre.default_version
        };
        // An arm that bumped it may have written the set, so the merge takes a
        // fresh version no pre-branch read can match.
        let mut join_generation = |version: fn(&HeapSnapshot) -> HeapVersion| {
            if live.iter().any(|a| version(a) != version(pre)) {
                self.heap_state.fresh()
            } else {
                version(pre)
            }
        };
        let new_escaped = join_generation(|h| h.escaped_version);
        let new_reference_any = join_generation(|h| h.reference_any);
        let new_reference_by_type = self.join_overlay(
            new_reference_any,
            &pre.reference_by_type,
            pre.reference_any,
            live.iter().map(|a| (&a.reference_by_type, a.reference_any)),
        );
        let new_per_slot = self.join_overlay(
            new_default,
            &pre.per_slot,
            pre.default_version,
            live.iter().map(|a| (&a.per_slot, a.default_version)),
        );
        let new_per_local = self.join_overlay(
            new_default,
            &pre.per_local,
            pre.default_version,
            live.iter().map(|a| (&a.per_local, a.default_version)),
        );
        let new_field_global = self.join_overlay(
            new_default,
            &pre.field_global,
            pre.default_version,
            live.iter().map(|a| (&a.field_global, a.default_version)),
        );
        self.heap_state.per_slot = new_per_slot;
        self.heap_state.per_local = new_per_local;
        self.heap_state.field_global = new_field_global;
        self.heap_state.default_version = new_default;
        self.heap_state.escaped_version = new_escaped;
        self.heap_state.reference_any = new_reference_any;
        self.heap_state.reference_by_type = new_reference_by_type;
    }

    /// Join one overlay map across the live arms. A key keeps its pre version
    /// iff every arm's effective version (its own entry, else that arm's
    /// `default_version`) equals the pre effective version; otherwise it
    /// bumps fresh. Survivors equal to `new_default` are dropped (the default
    /// already covers them); other survivors are pinned so a raised default
    /// does not swallow them.
    fn join_overlay<'s, K>(
        &mut self,
        new_default: HeapVersion,
        pre_map: &IndexMap<K, HeapVersion>,
        pre_default: HeapVersion,
        arms: impl Iterator<Item = (&'s IndexMap<K, HeapVersion>, HeapVersion)> + Clone,
    ) -> IndexMap<K, HeapVersion>
    where
        K: Copy + Eq + std::hash::Hash + 's,
    {
        let mut keys: IndexSet<K> = IndexSet::default();
        for k in pre_map.keys() {
            keys.insert(*k);
        }
        for (m, _) in arms.clone() {
            for k in m.keys() {
                keys.insert(*k);
            }
        }
        let mut out: IndexMap<K, HeapVersion> = IndexMap::default();
        for k in keys {
            let pre_v = pre_map.get(&k).copied().unwrap_or(pre_default);
            let unchanged = arms
                .clone()
                .all(|(m, d)| m.get(&k).copied().unwrap_or(d) == pre_v);
            if unchanged {
                if pre_v != new_default {
                    out.insert(k, pre_v);
                }
            } else {
                let fresh = self.heap_state.fresh();
                out.insert(k, fresh);
            }
        }
        out
    }

    /// Whether control can reach the bottom of `block` — a reachability walk,
    /// where [`Body::falls_through`] asks only whether the trailing statement
    /// is a terminator. Never-type detection is missing for want of a
    /// `TypeTable`, so a `panic()`-terminated arm counts as falling through;
    /// it modifies no field, so the extra arm in a heap join changes nothing.
    fn block_falls_through(&self, block: BlockId) -> bool {
        match self.body.blocks[block].stmts.last() {
            None => true,
            Some(&last) => self.stmt_falls_through(last),
        }
    }

    fn stmt_falls_through(&self, s: StmtId) -> bool {
        match &self.body.stmts[s].kind {
            StmtKind::Return { .. } | StmtKind::Break { .. } | StmtKind::Continue => false,
            StmtKind::If {
                then_block,
                else_block,
                ..
            } => {
                self.block_falls_through(*then_block)
                    || else_block.is_none_or(|eb| self.block_falls_through(eb))
            }
            // A break targeting the block's OWN label resumes right after
            // it — that IS fall-through, and the tail-only walk cannot see
            // early self-breaks, so scan the subtree too. Over-approximating
            // the break's reachability only adds an arm to the join (sound).
            StmtKind::LabeledBlock { block, label, .. } => {
                self.block_falls_through(*block)
                    || self.body.breaks_to(NodeRef::Block(*block), label)
            }
            StmtKind::Loop { .. } => !self.body.loops_forever(s),
            _ => true,
        }
    }

    fn walk_match_arms(&mut self, arms: &[ArmData]) {
        // Guards are evaluated sequentially at runtime: when guard 0 has
        // side effects and returns false, guard 1 and arm 1's body run
        // with those effects visible. Restoring the heap state and
        // outer locals to the pre-match snapshot between arms would
        // hide those effects from later arms. To stay sound without
        // threading the post-guard state forward, conservatively dirty
        // every outer local any guard could write and bump the heap
        // once before walking arms.
        let mut guard_writes: IndexSet<u32> = IndexSet::default();
        let mut any_guard = false;
        for arm in arms {
            if let Some(g) = arm.guard {
                any_guard = true;
                // A promoted constant guard (`Operand::Value`) writes nothing.
                if let Some(ge) = g.as_expr() {
                    collect_writes_in_expr(
                        self.body,
                        ge,
                        &mut guard_writes,
                        &mut self.block_writes,
                    );
                }
            }
        }
        for &idx in &guard_writes {
            self.invalidate_local(idx);
        }
        self.drop_ref_targets_for(&guard_writes);
        if any_guard {
            self.heap_state.bump_all();
        }

        let pre = self.flow_snapshot();
        let mut flow_arms: Vec<FlowArm> = Vec::with_capacity(arms.len());
        for arm in arms {
            self.flow_restore(&pre);
            self.bind_pattern_opaque(arm.pattern);
            if let Some(g) = arm.guard {
                self.walk_operand(g);
            }
            self.walk_operand(arm.body);
            // Match arm bodies are expressions; without a `TypeTable` the
            // builder cannot detect a never-typed (`=> return …`) body, so
            // every arm is conservatively treated as falling through. A
            // returning arm contributes only its field writes to the join,
            // which is sound (those fields bump) if imprecise.
            flow_arms.push(FlowArm {
                state: self.flow_snapshot(),
                falls_through: true,
            });
        }
        self.flow_join_n(&pre, flow_arms);
    }

    /// Reassign every local the body may write to a fresh `Opaque`, and
    /// invalidate the heap fields it may write, both before and after the walk:
    /// the body runs 0..N times, so in-body reads must share `ValueId`s with
    /// neither pre- nor post-loop reads. Heap invalidation is selective
    /// ([`collect_loop_heap_effects`]) — a field the body never writes keeps its
    /// pre-loop version, so a store before a builtin-only loop still forwards.
    fn walk_loop(&mut self, body_block: BlockId) {
        let writes = writes_of_block(self.body, body_block, &mut self.block_writes);
        let heap_effects = collect_loop_heap_effects(self.body, &self.call_facts(), body_block);
        self.forget_fresh_invalidations();
        // Born-as-operands: give each written local a `LoopPhi { entry, body_iter }`
        // at the loop head instead of a fresh `Opaque`. `entry` is the snapshotted
        // pre-loop value (the phi's first-iteration meaning); the body walk then
        // resolves reads *before* the in-loop write to the phi and reads *after* to
        // the post-write value (phase split handled by ordinary propagation), and
        // `body_iter` is patched to the post-body value below. A local whose entry
        // value has no recorded type falls back to a fresh opaque.
        let mut phis: Vec<(u32, ValueId)> = Vec::new();
        for &idx in writes.iter() {
            let Some(&entry) = self.current_value.get(&idx) else {
                continue;
            };
            let phi = match self.pool.type_of(entry) {
                Some(ty) => {
                    let phi = self.pool.alloc_loop_phi(entry, ty);
                    phis.push((idx, phi));
                    phi
                }
                None => self.pool.fresh_opaque(),
            };
            self.set_local_value(idx, phi);
        }
        self.drop_ref_targets_for(&writes);
        self.apply_loop_heap_effects(&heap_effects);
        self.walk_block(body_block);
        // Patch each phi's `body_iter` to the body's exit value (which may
        // reference the phi — a sound self-reference; traversals are guarded). The
        // in-loop reads already took the phi (their stable identity — what
        // condition_implication needs); post-loop, re-opaque every written local as
        // the original did. Using the phi as the post-loop value is more precise
        // but miscompiles nested LR loop-entry branches (package-gale
        // `DropLoopEntryBranchInLRRule_3`), so keep the conservative post-loop value.
        for (idx, phi) in &phis {
            if let Some(&body_val) = self.current_value.get(idx) {
                self.pool.set_loop_phi_body_iter(*phi, body_val);
            }
        }
        for &idx in writes.iter() {
            self.invalidate_local(idx);
        }
        self.drop_ref_targets_for(&writes);
        self.apply_loop_heap_effects(&heap_effects);
    }

    /// Invalidate the heap generations a loop body may write: a written
    /// `local.field` bumps `per_slot`, or `field_global` when aliased; a `&mut`
    /// bumps that one local's `per_local`; an external write invalidates the
    /// whole `mut_escaped` set through its shared version, exactly as the
    /// per-call [`Builder::bump_call_effects`] does. Untouched fields survive.
    fn apply_loop_heap_effects(&mut self, eff: &LoopHeapEffects) {
        for &(local, receiver, field) in &eff.written_fields {
            let field = FieldSlot::of(self.type_table, receiver, field);
            if self.aliased.contains(&local) {
                self.heap_state.bump_field_global(field);
            } else {
                self.heap_state.bump_slot(local, field);
            }
            self.bump_seed_of(local);
        }
        for &local in &eff.mut_referenced {
            self.heap_state.bump_local(local);
            self.bump_seed_of(local);
        }
        if eff.has_external_writes {
            self.heap_state.bump_escaped();
        }
        self.heap_state.bump_references(Some(&eff.reference_writes));
    }

    /// After a flow-opaque construct (`LabeledBlock` with potential breaks),
    /// every local written anywhere in `block`'s subtree becomes Opaque —
    /// including locals written on a `break`-only path that fall-through
    /// never sees. Locals not written in the subtree keep their pre-block
    /// value.
    fn dirty_all_writes_in_block(&mut self, block: BlockId) {
        let writes = writes_of_block(self.body, block, &mut self.block_writes);
        for &idx in writes.iter() {
            self.invalidate_local(idx);
        }
        self.drop_ref_targets_for(&writes);
    }
}

fn writes_of_block(
    body: &Body,
    block: BlockId,
    cache: &mut IndexMap<BlockId, std::rc::Rc<IndexSet<u32>>>,
) -> std::rc::Rc<IndexSet<u32>> {
    if let Some(ws) = cache.get(&block) {
        return std::rc::Rc::clone(ws);
    }
    let mut out = IndexSet::default();
    let stmts = body.blocks[block].stmts.clone();
    for s in stmts {
        collect_writes_in_stmt(body, s, &mut out, cache);
    }
    let rc = std::rc::Rc::new(out);
    cache.insert(block, std::rc::Rc::clone(&rc));
    rc
}

/// Every field index some `Assign` in `body` writes, over the whole arena: a
/// field nothing replaces is one a recorded pointee outlives. Coarse by index
/// rather than by type, which errs toward recording nothing.
fn assigned_field_indices(body: &Body) -> IndexSet<u32> {
    let mut set = IndexSet::default();
    for (_, node) in &body.exprs {
        if let ExprKind::Assign { target, .. } = &node.kind
            && let ExprKind::FieldAccess { field_index, .. } = &body.exprs[*target].kind
        {
            set.insert(*field_index);
        }
    }
    set
}

/// The per-call verdicts the loop summary reads, bundled so it asks the same
/// questions [`Builder::bump_call_effects`] asks of one call.
pub struct CallFacts<'a> {
    /// Builtin intrinsics operating below the struct-field layer.
    pub pure_builtin: &'a IndexSet<FuncId>,
    /// Calls that mutate no caller local.
    pub pure: &'a IndexSet<ExprId>,
    /// Calls whose callee cannot write through the receiver.
    pub receiver_immutable: &'a IndexSet<ExprId>,
    /// Which sequence builtin each callee id is, so `array_len` over an array
    /// the walk saw allocated folds to the length it was given.
    pub ctfe_builtins: &'a CtfeBuiltinMap,
    /// The object types each call may write that the caller can reach. A call
    /// with no entry may write any.
    pub writes: &'a IndexMap<ExprId, ObjectTypes>,
    /// What the whole package says of struct fields; `None` knows nothing.
    pub fields: Option<&'a Arc<FieldFacts>>,
    /// The fields of the walked function's parameters every call passes one
    /// constant in.
    pub param_fields: &'a [ParamField],
}

/// A field of a parameter, reached through `path` from it, that every call of
/// its function passes the same integer in: the parameter never reassigned,
/// the last field never written, and each field before it holding what it was
/// built with until nulled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParamField {
    pub local: u32,
    pub path: Vec<u32>,
    pub value: u64,
    pub ty: TypeId,
}

/// What a field of a callee's result holds, whoever calls it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Returned {
    /// The argument at this parameter position.
    Arg(usize),
    /// This constant, one [`ValueKind::is_operand_constant`] admits.
    Const(ValueKind),
}

/// What the whole package says of struct fields, which no one body can: the
/// fields no assignment writes, and the fields of a callee's result that hold
/// one of its arguments or a constant.
#[derive(Debug, Default)]
pub struct FieldFacts {
    /// Every `(owner, field)` some assignment writes, the owner by
    /// [`field_owner`], `None` for every field of it. A field absent here keeps
    /// its construction value for life, whatever runs between.
    written: IndexSet<(TypeId, Option<u32>)>,
    /// Every `(owner, field)` written only to `null`, after the value it held
    /// moved out: a read of it that does not trap reads the construction value.
    nulled: IndexSet<(TypeId, u32)>,
    /// Per callee, each field of its result that holds an argument or a
    /// constant, with what it holds; no assignment writes any of them.
    returned_fields: IndexMap<FuncId, Vec<(u32, Returned)>>,
    /// Per function, what every call of it passes.
    passed: IndexMap<FuncId, Passed>,
}

/// What every call of a function passes it.
#[derive(Debug, Default)]
pub struct Passed {
    pub fields: Vec<ParamField>,
    /// `(parameter, mask)`: every call passes the parameter a value in
    /// `0..=mask`, and the function never reassigns it.
    pub masks: Vec<(u32, i64)>,
}

impl FieldFacts {
    pub fn new(written: IndexSet<(TypeId, Option<u32>)>, nulled: IndexSet<(TypeId, u32)>) -> Self {
        Self {
            written,
            nulled,
            returned_fields: IndexMap::default(),
            passed: IndexMap::default(),
        }
    }

    pub fn set_passed(&mut self, func: FuncId, passed: Passed) {
        self.passed.insert(func, passed);
    }

    pub fn param_fields(&self, func: FuncId) -> &[ParamField] {
        self.passed.get(&func).map_or(&[], |p| p.fields.as_slice())
    }

    pub fn param_masks(&self, func: FuncId) -> &[(u32, i64)] {
        self.passed.get(&func).map_or(&[], |p| p.masks.as_slice())
    }

    /// Record what `callee`'s result holds in each of `fields`.
    pub fn set_returned_fields(&mut self, callee: FuncId, fields: Vec<(u32, Returned)>) {
        self.returned_fields.insert(callee, fields);
    }

    /// Whether `field` of an object of type `owner` keeps its construction
    /// value for life.
    pub fn is_immutable(&self, type_table: &TypeTable, owner: TypeId, field: u32) -> bool {
        self.holds_built_or_null(type_table, owner, field)
            && !self
                .nulled
                .contains(&(field_owner(type_table, owner), field))
    }

    /// Whether `field` of an object of type `owner` holds its construction
    /// value until it is moved out of and nulled, after which reading through
    /// it traps.
    pub fn holds_built_or_null(&self, type_table: &TypeTable, owner: TypeId, field: u32) -> bool {
        let owner = field_owner(type_table, owner);
        !self.written.contains(&(owner, Some(field))) && !self.written.contains(&(owner, None))
    }

    /// The fields of `callee`'s result that hold an argument or a constant.
    pub fn returned_fields(&self, callee: FuncId) -> &[(u32, Returned)] {
        self.returned_fields.get(&callee).map_or(&[], Vec::as_slice)
    }
}

/// The type whose fields a field access on a `ty` reaches: references and
/// newtypes peeled, so every spelling of one object's type keys it once.
pub fn field_owner(type_table: &TypeTable, ty: TypeId) -> TypeId {
    match type_table.get_pruned(ty) {
        Some(ResolvedType::Ref(inner) | ResolvedType::MutRef(inner)) => {
            field_owner(type_table, *inner)
        }
        Some(ResolvedType::Newtype { base_type, .. }) => field_owner(type_table, *base_type),
        Some(_) | None => ty,
    }
}

/// A loop body's heap-write effects, used to invalidate exactly the fields a
/// loop may mutate. Reassigned locals are handled separately by `walk_loop`'s `Opaque` reassignment.
#[derive(Default)]
struct LoopHeapEffects {
    /// `local.field = …` (bare-`Local` receiver) targets, with the receiver's
    /// type.
    written_fields: IndexSet<(u32, TypeId, u32)>,
    /// `&mut local`, `&mut local.field`, a `&mut` call arg, or a method
    /// receiver — the callee may store through the reference.
    mut_referenced: IndexSet<u32>,
    /// An impure call, indirect or CM call, or opaque-target store that may
    /// mutate aliased state.
    has_external_writes: bool,
    /// The object types a store or call may write behind a reference.
    reference_writes: ObjectTypes,
}

impl LoopHeapEffects {
    /// A store to a place no local names, or a call nothing is known of.
    fn write_anywhere(&mut self) {
        self.has_external_writes = true;
        self.reference_writes.set_any();
    }

    /// A call writing `written` behind a reference; `None` is every type.
    fn call_writes(&mut self, written: Option<&ObjectTypes>) {
        match written {
            Some(types) => self.reference_writes.union(types),
            None => self.reference_writes.set_any(),
        }
    }
}

/// The value an arm ends with for the pre-branch local `idx` at position `i`.
/// An arm starts as a copy of the pre-branch state and only appends a key, so
/// the local sits at the position it held there.
fn arm_value_at(arm: &IndexMap<u32, ValueId>, i: usize, idx: u32) -> ValueId {
    let (&key, &v) = arm
        .get_index(i)
        .expect("an arm keeps every pre-branch local");
    assert_eq!(key, idx, "an arm keeps the pre-branch locals in order");
    v
}

/// True when `func_id` is a builtin / monomorphized-builtin intrinsic that
/// operates below the struct-field layer (`array_set`, `memory_grow`, …) and
/// so never mutates a tracked `(root, field)` slot. Classified by the callee's
/// `func_id` (the call node carries no `FunctionRef`); an empty set is
/// conservative (treat every call as an external write).
fn is_builtin_pure_call(pure_builtin_callees: &IndexSet<FuncId>, func_id: FuncId) -> bool {
    pure_builtin_callees.contains(&func_id)
}

fn collect_loop_heap_effects(
    body: &Body,
    facts: &CallFacts<'_>,
    block: BlockId,
) -> LoopHeapEffects {
    collect_node_heap_effects(body, facts, NodeRef::Block(block))
}

/// The heap-write effects of a node's subtree, so a caller can invalidate
/// exactly what it writes rather than `bump_all`. Used by `walk_loop` (body
/// block) and the short-circuit arm (conditional rhs).
fn collect_node_heap_effects(body: &Body, facts: &CallFacts<'_>, node: NodeRef) -> LoopHeapEffects {
    let mut eff = LoopHeapEffects::default();
    collect_loop_heap_node(body, facts, node, &mut eff);
    eff
}

fn collect_loop_heap_node(
    body: &Body,
    facts: &CallFacts<'_>,
    node: NodeRef,
    eff: &mut LoopHeapEffects,
) {
    if let NodeRef::Expr(e) = node {
        record_loop_heap_write(body, facts, e, eff);
    }
    body.for_each_child(node, |c| collect_loop_heap_node(body, facts, c, eff));
}

fn record_loop_heap_write(
    body: &Body,
    facts: &CallFacts<'_>,
    e: ExprId,
    eff: &mut LoopHeapEffects,
) {
    match &body.exprs[e].kind {
        ExprKind::Assign { target, .. } => match &body.exprs[*target].kind {
            // Reassigned locals are handled by `walk_loop`'s opaque reassign.
            ExprKind::Local { .. } => {}
            ExprKind::FieldAccess {
                expr: inner,
                field_index,
                ..
            } => match inner.as_expr().map(|ie| (ie, &body.exprs[ie].kind)) {
                Some((ie, ExprKind::Local { index, .. })) => {
                    eff.written_fields
                        .insert((*index, body.exprs[ie].type_id, *field_index));
                }
                // `(*p).f`, `a.b.f` — opaque receiver; aliased state may move.
                _ => eff.write_anywhere(),
            },
            // `arr[i] = …` writes an array element, not a tracked field; deref
            // / other lvalues are opaque. Treat both as external.
            _ => eff.write_anywhere(),
        },
        ExprKind::Unary {
            op: NirUnaryOp::MutRef,
            expr: inner,
        } => match inner.as_expr().map(|ie| &body.exprs[ie].kind) {
            Some(ExprKind::Local { index, .. }) => {
                eff.mut_referenced.insert(*index);
            }
            Some(ExprKind::FieldAccess {
                expr: receiver,
                field_index,
                ..
            }) => match receiver.as_expr().map(|re| (re, &body.exprs[re].kind)) {
                Some((re, ExprKind::Local { index, .. })) => {
                    eff.written_fields
                        .insert((*index, body.exprs[re].type_id, *field_index));
                }
                _ => match receiver.as_expr().and_then(|re| body.field_chain_root(re)) {
                    Some(root) => {
                        eff.mut_referenced.insert(root);
                    }
                    None => eff.write_anywhere(),
                },
            },
            _ => eff.write_anywhere(),
        },
        ExprKind::Call { func_id, args, .. } => {
            // A receiver is taken `&mut` unless the callee cannot write through it.
            // The verdict already accounts for a declared `&mut self`, so it
            // replaces `arg.is_mut` for that slot rather than joining it.
            let receiver_reaches = !facts.receiver_immutable.contains(&e);
            for (arg, reaches_storage) in args.with_storage_reach(receiver_reaches) {
                if reaches_storage
                    && let Some(ExprKind::Local { index, .. }) =
                        arg.expr.as_expr().map(|ae| &body.exprs[ae].kind)
                {
                    eff.mut_referenced.insert(*index);
                }
            }
            // A builtin writes no tracked slot, a pure call no escaped one;
            // anything else is opaque.
            if !is_builtin_pure_call(facts.pure_builtin, *func_id) {
                if !facts.pure.contains(&e) {
                    eff.has_external_writes = true;
                }
                eff.call_writes(facts.writes.get(&e));
            }
        }
        ExprKind::IndirectCall { .. } | ExprKind::CmRawCall { .. } => eff.write_anywhere(),
        _ => {}
    }
}

/// Collect every local index that an `Assign`-to-bare-`Local`, a `Let`, or
/// a `LetDestructure` binding writes anywhere in `block`'s subtree. Used
/// by `walk_loop` and `dirty_all_writes_in_block` to mark the right set
/// of locals `Opaque` on entry/exit of flow-opaque constructs.
fn collect_writes_in_block(
    body: &Body,
    block: BlockId,
    out: &mut IndexSet<u32>,
    cache: &mut IndexMap<BlockId, std::rc::Rc<IndexSet<u32>>>,
) {
    let ws = writes_of_block(body, block, cache);
    out.extend(ws.iter().copied());
}

fn collect_writes_in_stmt(
    body: &Body,
    stmt: StmtId,
    out: &mut IndexSet<u32>,
    cache: &mut IndexMap<BlockId, std::rc::Rc<IndexSet<u32>>>,
) {
    match &body.stmts[stmt].kind {
        StmtKind::Let {
            local_index, value, ..
        } => {
            out.insert(*local_index);
            if let Some(ve) = value.and_then(Operand::as_expr) {
                collect_writes_in_expr(body, ve, out, cache);
            }
        }
        StmtKind::LetDestructure { pattern, value, .. } => {
            collect_writes_in_pattern(body, *pattern, out, cache);
            collect_writes_in_operand(body, *value, out, cache);
        }
        _ => {
            body.for_each_child(NodeRef::Stmt(stmt), |c| match c {
                NodeRef::Expr(e) => collect_writes_in_expr(body, e, out, cache),
                NodeRef::Stmt(s) => collect_writes_in_stmt(body, s, out, cache),
                NodeRef::Block(b) => collect_writes_in_block(body, b, out, cache),
                NodeRef::Pat(p) => collect_writes_in_pattern(body, p, out, cache),
            });
        }
    }
}

fn collect_writes_in_operand(
    body: &Body,
    op: Operand,
    out: &mut IndexSet<u32>,
    cache: &mut IndexMap<BlockId, std::rc::Rc<IndexSet<u32>>>,
) {
    if let Some(e) = op.as_expr() {
        collect_writes_in_expr(body, e, out, cache);
    }
}

fn collect_writes_in_expr(
    body: &Body,
    expr: ExprId,
    out: &mut IndexSet<u32>,
    cache: &mut IndexMap<BlockId, std::rc::Rc<IndexSet<u32>>>,
) {
    if let ExprKind::Assign { target, .. } = &body.exprs[expr].kind
        && let ExprKind::Local { index, .. } = &body.exprs[*target].kind
    {
        out.insert(*index);
    }
    let mut kids = Vec::new();
    body.for_each_child(NodeRef::Expr(expr), |c| kids.push(c));
    for c in kids {
        match c {
            NodeRef::Expr(e) => collect_writes_in_expr(body, e, out, cache),
            NodeRef::Stmt(s) => collect_writes_in_stmt(body, s, out, cache),
            NodeRef::Block(b) => collect_writes_in_block(body, b, out, cache),
            NodeRef::Pat(p) => collect_writes_in_pattern(body, p, out, cache),
        }
    }
}

fn collect_writes_in_pattern(
    body: &Body,
    pat: PatId,
    out: &mut IndexSet<u32>,
    cache: &mut IndexMap<BlockId, std::rc::Rc<IndexSet<u32>>>,
) {
    if let PatKind::Binding { local_index, .. } = &body.pats[pat].kind {
        out.insert(*local_index);
    } else {
        let mut kids = Vec::new();
        body.for_each_child(NodeRef::Pat(pat), |c| kids.push(c));
        for c in kids {
            match c {
                NodeRef::Pat(p) => collect_writes_in_pattern(body, p, out, cache),
                NodeRef::Expr(e) => collect_writes_in_expr(body, e, out, cache),
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::call_args::CallArgs;
    use crate::nir::NirLocal;
    use crate::nir_arena::{BlockNode, ExprNode, StmtNode};
    use crate::nir_value_graph::ValueKind;
    use crate::niri::CtfeBuiltinMap;
    use crate::token::Span;
    use TypeTable;

    // ----- Body builders for tests -----

    fn empty_body() -> Body {
        Body::empty()
    }

    fn int_lit(body: &mut Body, value: u64) -> Operand {
        Operand::Value(
            body.values
                .alloc_unshared(ValueKind::Int(value, TypeTable::I32), TypeTable::I32),
        )
    }

    // ----- Tests -----

    // ----- FieldAccess heap-version behavior -----

    // ----- Per-arm heap snapshot -----

    // ----- LabeledBlock break-only-path writes -----

    // ----- Reachability-aware heap join at branch endpoints -----

    // ----- Field store→load forwarding -----

    #[test]
    fn builder_records_value_types_for_extraction() {
        // `let a = <i32 lit>;` — the value carries its source type so extraction
        // can materialise it once the typed ExprNode is promoted away.
        let mut body = empty_body();
        // A promoted scalar carries its source type in the pool directly.
        let Operand::Value(v) = int_lit(&mut body, 7) else {
            unreachable!("int_lit yields a pool value")
        };
        assert_eq!(body.values.type_of(v), Some(TypeTable::I32));
    }

    /// A read whose receiver has no known root may be any root's, so every
    /// bump that could reach its field must move its version.
    #[test]
    fn unknown_root_read_sees_every_bump_of_its_field() {
        let mut heap = HeapState::new();
        let key = TypeTable::I32;
        let field = slot(key, 0);
        let bumps: [&dyn Fn(&mut HeapState); 6] = [
            &|h| h.bump_slot(3, field),
            &|h| h.bump_field_global(field),
            &|h| h.bump_local(5),
            &HeapState::bump_escaped,
            &|h| h.bump_references(None),
            &|h| h.bump_references(Some(&ObjectTypes::one(key))),
        ];
        for bump in bumps {
            let before = heap.version_of(None, field, false, Holder::Frame);
            bump(&mut heap);
            assert_ne!(heap.version_of(None, field, false, Holder::Frame), before);
        }
        let before = heap.version_of(None, field, false, Holder::Frame);
        heap.bump_slot(3, slot(key, 1));
        assert_eq!(heap.version_of(None, field, false, Holder::Frame), before);
    }

    fn slot(owner: TypeId, index: u32) -> FieldSlot {
        FieldSlot { owner, index }
    }

    /// A write to one type's field leaves the field at that index of every
    /// other type, through any root.
    #[test]
    fn a_field_bump_leaves_another_types_field_at_the_index() {
        let (written, other) = (slot(TypeTable::I32, 1), slot(TypeTable::I64, 1));
        let mut heap = HeapState::new();
        let read =
            |heap: &HeapState, root, field| heap.version_of(root, field, false, Holder::Frame);
        let before = [read(&heap, Some(0), other), read(&heap, None, other)];
        heap.bump_field_global(written);
        heap.bump_slot(0, written);
        assert_eq!(
            [read(&heap, Some(0), other), read(&heap, None, other)],
            before
        );
    }

    /// A call writing behind a reference moves a read through one to an object
    /// of a type it writes, and no other read.
    #[test]
    fn a_reference_bump_reaches_only_reads_of_the_written_type() {
        let (written, other) = (TypeTable::I32, TypeTable::I64);
        let mut heap = HeapState::new();
        let read =
            |heap: &HeapState, holder| heap.version_of(Some(0), slot(written, 0), false, holder);
        let before = [
            read(&heap, Holder::Foreign(Some(written))),
            read(&heap, Holder::Foreign(Some(other))),
            read(&heap, Holder::Foreign(None)),
            read(&heap, Holder::Frame),
        ];
        heap.bump_references(Some(&ObjectTypes::one(written)));
        assert_ne!(read(&heap, Holder::Foreign(Some(written))), before[0]);
        assert_eq!(read(&heap, Holder::Foreign(Some(other))), before[1]);
        assert_ne!(read(&heap, Holder::Foreign(None)), before[2]);
        assert_eq!(read(&heap, Holder::Frame), before[3]);
        let other_before = read(&heap, Holder::Foreign(Some(other)));
        heap.bump_references(None);
        assert_ne!(read(&heap, Holder::Foreign(Some(other))), other_before);
    }

    /// `f(); a + b`, where locals `a` (0) and `b` (1) are both mutably escaped:
    /// the call re-mints an opaque for each, and the `a + b` that follows reads
    /// those post-call opaques. Opaque `ValueId`s are handed out in mint order,
    /// so a build that minted them in `mut_escaped`'s iteration order would
    /// produce a differently-shaped graph under a permuted set.
    fn call_then_add_body() -> Body {
        let span = Span::new(0, 0, 0, 0);
        let mut b = Body::empty();
        let mut_local = |name: &str| NirLocal {
            name: name.to_string(),
            type_id: TypeTable::I32,
            is_mut: true,
        };
        *b.locals = vec![mut_local("a"), mut_local("b")];
        let call = b.exprs.push(ExprNode {
            kind: ExprKind::call(FuncId::from_u32(0), vec![], CallArgs::free(vec![])),
            type_id: TypeTable::I32,
            span,
        });
        let read = |b: &mut Body, index: u32, name: &str| {
            Operand::Expr(b.exprs.push(ExprNode {
                kind: ExprKind::Local {
                    index,
                    name: name.to_string(),
                },
                type_id: TypeTable::I32,
                span,
            }))
        };
        let left = read(&mut b, 0, "a");
        let right = read(&mut b, 1, "b");
        let add = b.exprs.push(ExprNode {
            kind: ExprKind::Binary {
                left,
                op: NirBinaryOp::Add,
                right,
            },
            type_id: TypeTable::I32,
            span,
        });
        let s_call = b.stmts.push(StmtNode {
            kind: StmtKind::Expr(Operand::Expr(call)),
            span,
        });
        let s_add = b.stmts.push(StmtNode {
            kind: StmtKind::Expr(Operand::Expr(add)),
            span,
        });
        b.push_root(BlockNode {
            stmts: vec![s_call, s_add],
            span,
        });
        b
    }

    /// Owns the sets a [`CallFacts`] borrows, so a test can name just the
    /// verdict it is about and leave the rest at their conservative empty.
    #[derive(Default)]
    struct TestFacts {
        builtin: IndexSet<FuncId>,
        pure: IndexSet<ExprId>,
        immutable: IndexSet<ExprId>,
        ctfe_builtins: CtfeBuiltinMap,
        writes: IndexMap<ExprId, ObjectTypes>,
    }

    impl TestFacts {
        fn pure(calls: &[ExprId]) -> Self {
            Self {
                pure: calls.iter().copied().collect(),
                ..Self::default()
            }
        }

        fn immutable(calls: &[ExprId]) -> Self {
            Self {
                immutable: calls.iter().copied().collect(),
                ..Self::default()
            }
        }

        fn facts(&self) -> CallFacts<'_> {
            CallFacts {
                pure_builtin: &self.builtin,
                pure: &self.pure,
                receiver_immutable: &self.immutable,
                ctfe_builtins: &self.ctfe_builtins,
                writes: &self.writes,
                fields: None,
                param_fields: &[],
            }
        }
    }

    /// `self.m()` as the sole statement of a block, `self` being local 0.
    fn receiver_call_block(body: &mut Body) -> (BlockId, ExprId) {
        receiver_call_block_with(body, false)
    }

    /// Like [`receiver_call_block`], with the receiver argument's declared
    /// `is_mut` (a `&mut self` method's own parameter type) as given.
    fn receiver_call_block_with(body: &mut Body, receiver_is_mut: bool) -> (BlockId, ExprId) {
        let span = Span::new(0, 0, 0, 0);
        *body.locals = vec![NirLocal {
            name: "self".to_string(),
            type_id: TypeTable::I32,
            is_mut: false,
        }];
        let recv = body.exprs.push(ExprNode {
            kind: ExprKind::Local {
                index: 0,
                name: "self".to_string(),
            },
            type_id: TypeTable::I32,
            span,
        });
        let call = body.exprs.push(ExprNode {
            kind: ExprKind::method_call(
                FuncId::from_u32(0),
                Operand::Expr(recv),
                receiver_is_mut,
                vec![],
            ),
            type_id: TypeTable::I32,
            span,
        });
        let stmt = body.stmts.push(StmtNode {
            kind: StmtKind::Expr(Operand::Expr(call)),
            span,
        });
        let block = body.blocks.push(BlockNode {
            stmts: vec![stmt],
            span,
        });
        (block, call)
    }

    /// A callee that cannot write through the receiver does not mark it written
    /// for the loop; an unknown callee still does.
    #[test]
    fn receiver_immutable_call_leaves_its_receiver_unwritten() {
        let mut body = Body::empty();
        let (block, call) = receiver_call_block(&mut body);
        let facts = TestFacts::immutable(&[call]);

        let eff = collect_loop_heap_effects(&body, &facts.facts(), block);
        assert!(
            !eff.mut_referenced.contains(&0),
            "a callee that cannot write through the receiver leaves it unwritten"
        );

        // Unknown callee: the conservative mark stays.
        let none = TestFacts::default();
        let eff = collect_loop_heap_effects(&body, &none.facts(), block);
        assert!(eff.mut_referenced.contains(&0));
    }

    /// A method declared `&mut self` still leaves its receiver unwritten once
    /// the verdict proves the body never writes through it: the declared
    /// mutability alone must not override a proven-safe verdict.
    #[test]
    fn receiver_immutable_call_leaves_a_declared_mut_receiver_unwritten() {
        let mut body = Body::empty();
        let (block, call) = receiver_call_block_with(&mut body, true);
        let facts = TestFacts::immutable(&[call]);

        let eff = collect_loop_heap_effects(&body, &facts.facts(), block);
        assert!(
            !eff.mut_referenced.contains(&0),
            "a proven-immutable receiver is not written even when declared `&mut self`"
        );
    }

    /// Receiver immutability says nothing about the other arguments, so it does
    /// not clear the external-writes fallback; only the purity verdict may.
    #[test]
    fn receiver_immutable_call_still_reports_external_writes() {
        let mut body = Body::empty();
        let (block, call) = receiver_call_block(&mut body);
        let facts = TestFacts::immutable(&[call]);

        let eff = collect_loop_heap_effects(&body, &facts.facts(), block);
        assert!(eff.has_external_writes);
    }

    /// A pure call sets no external write.
    #[test]
    fn pure_call_in_a_loop_writes_no_escaped_state() {
        let mut body = Body::empty();
        let (block, call) = receiver_call_block(&mut body);
        let facts = TestFacts::pure(&[call]);

        let eff = collect_loop_heap_effects(&body, &facts.facts(), block);
        assert!(
            !eff.has_external_writes,
            "a call that mutates no caller local writes no escaped state"
        );
    }

    /// The pool a walk of the whole of `body` leaves, `params` seeded as its
    /// parameters.
    fn walked_pool(
        body: &Body,
        params: &[u32],
        alias: &AliasSets,
        calls: CallFacts<'_>,
    ) -> ValuePool {
        let mut pool = ValuePool::clone(&body.values);
        walk_scoped(
            body,
            body.root(),
            0,
            params,
            &IndexMap::default(),
            alias,
            &TypeTable::new(),
            calls,
            &mut pool,
            None,
        );
        pool
    }

    #[test]
    fn cse_independent_of_mut_escaped_iteration_order() {
        use IndexSet;
        let no_calls = IndexSet::default();
        let no_callees = IndexSet::default();
        let no_builtin_map = CtfeBuiltinMap::default();
        let escaped = |order: [u32; 2]| AliasSets {
            mut_escaped: order.into_iter().collect(),
            ..AliasSets::default()
        };

        let build_with = |alias: &AliasSets| {
            // Seeded, so each local holds a value for the call to invalidate.
            walked_pool(
                &call_then_add_body(),
                &[0, 1],
                alias,
                CallFacts {
                    pure_builtin: &no_callees,
                    pure: &no_calls,
                    receiver_immutable: &no_calls,
                    ctfe_builtins: &no_builtin_map,
                    writes: &IndexMap::default(),
                    fields: None,
                    param_fields: &[],
                },
            )
            .values
        };

        assert_eq!(build_with(&escaped([0, 1])), build_with(&escaped([1, 0])));
    }
}
