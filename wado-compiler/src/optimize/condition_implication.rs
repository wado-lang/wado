//! Condition Implication — drives to `false` every bounds check a guard already
//! refutes, leaving `const_branch_prune` the dead branch. Guards recognised: a
//! loop guard, dominating `if`, early exit, short-circuit LHS, bitmask range, an
//! earlier panic-guard, a `len() - k`. Matching is syntactic over the skeleton
//! and value pool, with flow-correctness from a position-aware modification scan.

use std::ops::ControlFlow;

use cranelift_entity::EntityRef;

use super::arena_query::{BodyView, local_written_by, promoted_reads_at};
use super::field_facts::{Bindings, MaskMemo};
use crate::compiler_item::{CompilerItem, SeqField};
use crate::const_eval::Value;
use crate::defs::DefKind;
use crate::nir::{FuncParts, NirBinaryOp, NirUnaryOp};
use crate::nir_arena::{
    BlockId, ExprId, ExprKind, NodeRef, Operand, PatId, PatKind, StmtId, StmtKind,
};
use crate::nir_engine::Engine;
use crate::nir_package::NirPackage;
use crate::nir_value_graph::{ValueId, ValueKind};
use crate::optimize::arena_query::{
    Place, binary_parts, body_contains_if, is_pure_nontrapping_expr_typed, is_pure_operand,
    operand_local, operand_read_locals, place_path,
};
use crate::optimize::gate::{FunctionGate, GatedPass};
use crate::optimize::writes::{
    Stored, Summaries, Summary, Write, for_each_write, is_panic_call, modifies_any_root,
    reachable_elsewhere, read_kinds, subtree_quiet,
};
use crate::tir::{ResolvedType, TypeId};
use crate::type_table::TypeTable;
use crate::{hashmap, nir_arena};

/// Whether [`eliminate_at_root`] has anything to do in `body`: every check it
/// drives to `false` is a [`panic_guard_check`], which only an `if` is.
pub(super) fn may_hold_checks(body: &nir_arena::Body) -> bool {
    body_contains_if(body)
}

/// Run condition implication at the body root on an existing engine session.
/// In the combined `licm` session it runs after licm in document order, so it
/// still sees the hoisted body.
pub(super) fn eliminate_at_root(engine: &mut Engine) -> bool {
    let root = engine.body.root();
    // Built once and threaded down: sound because eliminations never add
    // reassignments, so the snapshot only omits bindings, never holds a stale one.
    let binds = build_copy_bindings(engine);
    // The flow-insensitive eliminators recognise self-contained shapes (a value
    // bounded by its own range, short-circuit `||`), so one subtree walk from
    // the root refutes every nesting depth once — rather than a full walk per
    // top-level statement of every enclosing block.
    let mut frames = Frames::new();
    let own_range = OwnRange {
        masks: masked_locals(engine),
    };
    let mut changed = refute_panic_checks(engine, NodeRef::Block(root), &binds, None, own_range);
    changed |= ShortCircuitEliminator { binds: &binds }.visit_block(engine, root, &mut frames);
    // Flow-sensitive elimination: loop guards, dominating-ifs, and early-exit
    // facts, threaded through the block structure.
    changed |= process_block(engine, root, &binds);
    let mut facts: Vec<Fact> = Vec::new();
    changed |= rbce_walk(
        engine,
        NodeRef::Block(root),
        &mut facts,
        &binds,
        &mut frames,
        &mut Summaries::default(),
    );
    changed
}

/// Standalone post-`promote_fields` run of the structural matcher.
/// `promote_fields` freezes an invariant field read such as `arr.used` into an
/// `Operand::Value`, but runs *after* the optimization loop, so the in-loop pass
/// never sees the promoted bound. The caller pairs this with `const_branch_prune`
/// to fixpoint so the newly-`false` checks' panic blocks go too.
pub(super) fn eliminate_post_promote(project: &mut NirPackage, gate: &mut FunctionGate) -> bool {
    let len = project.functions.len();
    if !gate.any_pending(GatedPass::CondImplPostPromote, len) {
        return false;
    }
    let type_table = project.type_table.borrow();
    let facts = gate.engine_facts(project, &type_table);
    let functions = &project.functions;
    gate.run_gated_par(GatedPass::CondImplPostPromote, len, |buffers, fid| {
        let mut func = functions[fid.index()].borrow_mut();
        if !func.body.as_ref().is_some_and(may_hold_checks) {
            return false;
        }
        let id = func.id;
        let FuncParts {
            body,
            locals,
            params,
            address_taken_locals,
            ..
        } = func.parts();
        let body = body.expect("checked above");
        let mut engine = facts.engine(id, body, buffers, locals, params, address_taken_locals);
        eliminate_at_root(&mut engine)
    })
}

/// A structural bound: the right-hand side of a guard / check comparison,
/// compared **syntactically**. Two `BoundKey`s are equal iff
/// they denote the same program object by structure.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum BoundKey {
    Local(u32),
    /// `root_local . path` — a field read of a by-value local, through the
    /// fields `path` names.
    Field(u32, FieldPath),
    /// A folded bound: `arr.len()` over a literal list is a constant by the time
    /// the guard and the check meet, and two such constants denote the same
    /// program object exactly when they are equal.
    Const(i64),
}

/// The fields a [`BoundKey::Field`] reads from its root, outermost first. The
/// whole path is the identity: `node.outputs.used` and `node.inputs.used` end
/// in one field and are two lengths.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct FieldPath(u64);

impl FieldPath {
    const ROOT: FieldPath = FieldPath(0);
    /// The bits one field takes, holding its index plus one so that a path
    /// never packs to another's.
    const SLOT_BITS: u32 = 16;

    /// The path of one field read straight off the root.
    pub(super) fn of(field: u32) -> FieldPath {
        Self::ROOT.then(field).expect("one field fits the packing")
    }

    /// This path followed by `field`, or `None` past the four fields the
    /// packing holds.
    fn then(self, field: u32) -> Option<FieldPath> {
        let slot = u64::from(field) + 1;
        if self.0 >> (u64::BITS - Self::SLOT_BITS) != 0 || slot >> Self::SLOT_BITS != 0 {
            return None;
        }
        Some(FieldPath(self.0 << Self::SLOT_BITS | slot))
    }

    /// The field indices, outermost first.
    fn fields(self) -> impl Iterator<Item = u32> {
        let mut slots = Vec::new();
        let mut packed = self.0;
        while packed != 0 {
            slots.push((packed & ((1 << Self::SLOT_BITS) - 1)) as u32 - 1);
            packed >>= Self::SLOT_BITS;
        }
        slots.into_iter().rev()
    }
}

/// Copy/CSE temp bindings: a single-assignment local `t` bound by
/// `let t = <op>` maps to `<op>`. Lets the structural matcher see through the
/// `let $cond = i < n; if !$cond { panic }` shape CSE produces.
pub(super) type Binds = hashmap::IndexMap<u32, Operand>;

/// Build [`Binds`] over the engine's body: every `let t = <value>` whose `t` is
/// never reassigned and whose value, re-read, still holds at every read of `t`.
pub(super) fn build_copy_bindings(engine: &Engine) -> Binds {
    let body = &*engine.body;
    let mut reassigned = hashmap::IndexSet::default();
    body.for_each_reachable_node(|n| {
        if let Some(r) = local_written_by(body, n) {
            reassigned.insert(r);
        }
    });
    let mut walk = BindWalk {
        engine,
        reassigned,
        tick: 0,
        carried_by: hashmap::IndexMap::default(),
        invalid: hashmap::IndexSet::default(),
        aliased_writes: Vec::new(),
        reached: hashmap::IndexMap::default(),
        last_call: 0,
        pending: hashmap::IndexMap::default(),
        stale: hashmap::IndexSet::default(),
    };
    walk.node(NodeRef::Block(body.root()));
    walk.pending
        .into_iter()
        .filter(|(t, _)| !walk.stale.contains(t))
        .map(|(t, p)| (t, p.value))
        .collect()
}

/// A `let` the walk has passed, and what must stay unwritten for a read of its
/// local to still stand for its value.
struct PendingBind {
    value: Operand,
    since: u64,
    /// The kinds of object the value reads through, where it names them all:
    /// an aliased store changes it only through one of these.
    reads: Option<Vec<TypeId>>,
    aliased: bool,
    /// The tick up to which the aliased stores were tested against this bind,
    /// so each is tested once however often the bind is read.
    aliased_checked: u64,
    escaped: bool,
}

/// One walk of the body in evaluation order, marking stale each bind read after
/// a write to something it depends on.
struct BindWalk<'e, 'a> {
    engine: &'e Engine<'a>,
    /// Locals assigned after their `let`: never a bind, so a read of one stands
    /// for the local alone and passes on no dependency of its initializer.
    reassigned: hashmap::IndexSet<u32>,
    tick: u64,
    /// The binds a change to each local leaves standing for a value it no
    /// longer has: those whose value reads it, and the bind of it.
    carried_by: hashmap::IndexMap<u32, Vec<u32>>,
    /// The binds a local they depend on changed after: written, or itself a
    /// bind gone invalid. Each goes invalid once, so a write follows each
    /// dependence at most once over the whole walk.
    invalid: hashmap::IndexSet<u32>,
    aliased_writes: Vec<(u64, Stored)>,
    /// Whether a type reaches an object kind, by both their keys.
    reached: hashmap::IndexMap<(TypeId, TypeId), bool>,
    last_call: u64,
    pending: hashmap::IndexMap<u32, PendingBind>,
    stale: hashmap::IndexSet<u32>,
}

impl BindWalk<'_, '_> {
    /// Visit `n`: a promoted operand's reads come last, so ordering errs toward
    /// a write preceding a read.
    fn node(&mut self, n: NodeRef) {
        let body = &*self.engine.body;
        if let NodeRef::Stmt(s) = n {
            match &body.stmts[s].kind {
                // The back edge runs a loop's writes before each read in it.
                StmtKind::Loop { .. } => {
                    let mut writes = Vec::new();
                    body.for_each_node_under(n, |m| node_writes(self.engine, m, &mut writes));
                    for w in writes {
                        self.write(w);
                    }
                }
                StmtKind::Let {
                    local_index,
                    value: Some(value),
                    ..
                } => self.bind(*local_index, *value),
                _ => {}
            }
        }
        let mut promoted_reads = hashmap::IndexSet::default();
        promoted_reads_at(body, n, &mut promoted_reads);
        let mut children = Vec::new();
        body.for_each_child(n, |c| children.push(c));
        for c in children {
            self.node(c);
        }
        if let NodeRef::Expr(e) = n
            && let ExprKind::Local { index, .. } = &body.exprs[e].kind
        {
            self.read(*index);
        }
        for l in promoted_reads {
            self.read(l);
        }
        let mut writes = Vec::new();
        node_writes(self.engine, n, &mut writes);
        for w in writes {
            self.write(w);
        }
    }

    fn bind(&mut self, t: u32, value: Operand) {
        if self.reassigned.contains(&t) {
            return;
        }
        let body = &*self.engine.body;
        if self.pending.contains_key(&t) || operand_reads_global(body, value) {
            self.stale.insert(t);
            return;
        }
        let reads = operand_read_locals(body, value);
        let mut aliased = reachable_elsewhere(self.engine, t);
        let mut escaped = self.engine.mut_escaped().contains(&t);
        let mut kinds: Option<hashmap::IndexSet<TypeId>> =
            read_kinds(self.engine, value).map(|k| k.into_iter().collect());
        self.carried_by.entry(t).or_default().push(t);
        for &r in &reads {
            aliased |= reachable_elsewhere(self.engine, r);
            escaped |= self.engine.mut_escaped().contains(&r);
            // A read of `t` stands for `value`, and through it for each bind it
            // reads, so it goes stale as they would. A bind already invalid
            // goes stale at this read and is never substituted, and nothing
            // writes its local, so `value` reads it as the local it is.
            if self.invalid.contains(&r) {
                self.stale.insert(r);
            }
            if self.stale.contains(&r) {
                continue;
            }
            self.carried_by.entry(r).or_default().push(t);
            if let Some(p) = self.pending.get(&r) {
                aliased |= p.aliased;
                escaped |= p.escaped;
                kinds = kinds.zip(p.reads.as_ref()).map(|(mut own, theirs)| {
                    own.extend(theirs.iter().copied());
                    own
                });
            }
        }
        self.pending.insert(
            t,
            PendingBind {
                value,
                since: self.tick,
                reads: kinds.map(|k| k.into_iter().collect()),
                aliased,
                aliased_checked: self.tick,
                escaped,
            },
        );
    }

    fn read(&mut self, t: u32) {
        // A stale bind stays stale, so a read of one tests nothing.
        if self.stale.contains(&t) {
            return;
        }
        let Some(p) = self.pending.get_mut(&t) else {
            return;
        };
        let since = p.since;
        let checked = std::mem::replace(&mut p.aliased_checked, self.tick);
        let stale = self.invalid.contains(&t)
            || (p.aliased
                && self
                    .aliased_writes
                    .iter()
                    .rev()
                    .take_while(|&&(at, _)| at > checked)
                    .any(|&(_, stored)| {
                        p.reads.as_ref().is_none_or(|kinds| {
                            stored.may_change(self.engine, kinds, &mut self.reached)
                        })
                    }))
            || (p.escaped && self.last_call > since);
        if stale {
            self.stale.insert(t);
        }
    }

    fn write(&mut self, w: Write) {
        self.tick += 1;
        match w {
            Write::Root(r) => self.invalidate(r),
            Write::Aliased(stored) => self.aliased_writes.push((self.tick, stored)),
            Write::Call => self.last_call = self.tick,
        }
    }

    /// Marks invalid each bind a change to `changed` reaches, through the
    /// binds that read one.
    fn invalidate(&mut self, changed: u32) {
        let mut work = vec![changed];
        while let Some(local) = work.pop() {
            for &t in self.carried_by.get(&local).into_iter().flatten() {
                if self.invalid.insert(t) {
                    work.push(t);
                }
            }
        }
    }
}

/// The writes node `n` itself performs: an expression's, or the local a
/// pattern binds. A `let` binding its own local is the bind, not a write.
fn node_writes(engine: &Engine, n: NodeRef, out: &mut Vec<Write>) {
    match n {
        NodeRef::Expr(e) => for_each_write(engine, e, &mut |w| out.push(w)),
        NodeRef::Pat(p) => {
            if let PatKind::Binding { local_index, .. } = &engine.body.pats[p].kind {
                out.push(Write::Root(*local_index));
            }
        }
        NodeRef::Stmt(_) | NodeRef::Block(_) => {}
    }
}

/// Whether `op` reads a global, which no local write tracks.
fn operand_reads_global(body: &nir_arena::Body, op: Operand) -> bool {
    let is_global_read = |n: NodeRef| {
        matches!(n, NodeRef::Expr(x) if matches!(body.exprs[x].kind, ExprKind::GlobalVarGet { .. }))
            .then_some(())
    };
    op.as_expr().is_some_and(|e| {
        body.find_in_nodes_under(NodeRef::Expr(e), is_global_read)
            .is_some()
    })
}

/// Cap on how many copy-temp / block-tail hops a bounded resolution chain
/// follows before giving up, guarding against pathological or cyclic bindings.
const MAX_BIND_CHAIN: usize = 8;

/// Resolve an operand through [`Binds`] (bounded depth).
pub(super) fn resolve(view: &impl BodyView, binds: &Binds, op: Operand) -> Operand {
    let mut cur = op;
    for _ in 0..MAX_BIND_CHAIN {
        let Some(index) = operand_local(view.body(), cur) else {
            break;
        };
        let Some(&b) = binds.get(&index) else { break };
        cur = b;
    }
    cur
}

/// Read through a power-assert capture block. `assert a < b` records each
/// operand it may have to print as `{ $v = <op>; $seen = true; $v }`, which
/// yields exactly `<op>` — so a bound wrapped in one is still that bound.
pub(super) fn peel_capture_block(engine: &Engine, binds: &Binds, op: Operand) -> Operand {
    let mut cur = op;
    for _ in 0..MAX_BIND_CHAIN {
        let Some((_, next)) = capture_block_binding(engine, resolve(engine, binds, cur)) else {
            break;
        };
        cur = next;
    }
    cur
}

/// The local a block binds and the operand it yields for it: one unconditional
/// write, which nothing else in the block undoes. A second write leaves the
/// choice to control flow, and a write to what the operand reads leaves the tail
/// holding a snapshot the operand no longer matches.
pub(super) fn capture_block_binding(engine: &Engine, op: Operand) -> Option<(u32, Operand)> {
    let Operand::Expr(e) = op else { return None };
    let ExprKind::LabeledBlock { block, .. } = &engine.body.exprs[e].kind else {
        return None;
    };
    let block = *block;
    let tail = engine.body.block_yield(e)?.as_expr()?;
    let ExprKind::Local { index, .. } = &engine.body.exprs[tail].kind else {
        return None;
    };
    let index = *index;
    let value = sole_unconditional_write(engine, block, index, None)?;
    let reads: Vec<u32> = operand_read_locals(engine.body, value)
        .into_iter()
        .collect();
    let clobbered = modifies_any_root(engine, NodeRef::Block(block), &reads);
    (!clobbered).then_some((index, value))
}

/// [`resolve`], continued through a promoted `Opaque(Local)` back to the `let`
/// that bound it. The value pool keeps no structure for a condition temp, so
/// the skeleton is the only place a promoted `&&` still shows its operands.
fn resolve_through_opaque(view: &impl BodyView, binds: &Binds, op: Operand) -> Operand {
    let mut cur = resolve(view, binds, op);
    for _ in 0..MAX_BIND_CHAIN {
        let Operand::Value(v) = cur else { break };
        let Some(&b) = operand_local(view.body(), Operand::Value(v)).and_then(|i| binds.get(&i))
        else {
            break;
        };
        cur = resolve(view, binds, b);
    }
    cur
}

/// The root and field path a [`BoundKey::Field`] keys on. Path-sensitive on
/// purpose, so it does not use `arena_query::storage_root`: a variant-payload
/// projection's field 0 is not the scrutinee's field 0, and each element an
/// `Index` reads is an object of its own.
fn field_path(body: &nir_arena::Body, expr: ExprId) -> Option<(u32, FieldPath)> {
    match &body.exprs[expr].kind {
        ExprKind::Local { index, .. } => Some((*index, FieldPath::ROOT)),
        ExprKind::Unary {
            op: NirUnaryOp::Ref | NirUnaryOp::MutRef | NirUnaryOp::Deref,
            expr: inner,
        }
        | ExprKind::Cast { expr: inner, .. } => field_path(body, inner.as_expr()?),
        ExprKind::FieldAccess {
            expr: inner,
            field_index,
            ..
        } => {
            let (root, path) = field_path(body, inner.as_expr()?)?;
            Some((root, path.then(*field_index)?))
        }
        _ => None,
    }
}

/// Parse an operand (through copy temps) as a structural bound: a bare local or
/// a `local.field` read over a by-value local root. Handles both the skeleton
/// form and a **promoted** `Operand::Value` (the freeze promotes a `FieldAccess`
/// bound), decomposed through the value **pool** (`body.values`).
///
/// As in [`parse_var_offset`], a local whose binding reads as no bound (`let
/// limit = black_box(10)`) is a bound in its own right, by its stable index.
pub(super) fn parse_bound(engine: &Engine, binds: &Binds, op: Operand) -> Option<BoundKey> {
    let op = peel_capture_block(engine, binds, op);
    parse_resolved_bound(engine, binds, op)
        .or_else(|| operand_local(engine.body, op).map(BoundKey::Local))
}

fn parse_resolved_bound(engine: &Engine, binds: &Binds, op: Operand) -> Option<BoundKey> {
    if let Some(c) = parse_const_i64(engine, binds, op) {
        return Some(BoundKey::Const(c));
    }
    match resolve(engine, binds, op) {
        Operand::Expr(e) => match &engine.body.exprs[e].kind {
            ExprKind::Local { index, .. } => Some(BoundKey::Local(*index)),
            ExprKind::FieldAccess { .. } => {
                let (root, path) = field_path(engine.body, e)?;
                Some(BoundKey::Field(root, path))
            }
            _ => None,
        },
        Operand::Value(v) => match engine.body.values.kind(v) {
            ValueKind::Opaque(_) => {
                operand_local(engine.body, Operand::Value(v)).map(BoundKey::Local)
            }
            ValueKind::FieldAccess {
                receiver,
                field_index,
                ..
            } => Some(BoundKey::Field(
                operand_local(engine.body, Operand::Value(*receiver))?,
                FieldPath::ROOT.then(*field_index)?,
            )),
            _ => None,
        },
    }
}

/// The field `op` (through copy temps) reads, and its receiver's type with refs
/// peeled.
fn field_read(engine: &Engine, binds: &Binds, op: Operand) -> Option<(u32, TypeId)> {
    let op = resolve(engine, binds, peel_capture_block(engine, binds, op));
    let (field_index, receiver_type) = match op {
        Operand::Expr(e) => match &engine.body.exprs[e].kind {
            ExprKind::FieldAccess {
                expr, field_index, ..
            } => (*field_index, Some(engine.body.operand_type(*expr))),
            _ => return None,
        },
        Operand::Value(v) => match engine.body.values.kind(v) {
            ValueKind::FieldAccess {
                receiver,
                field_index,
                ..
            } => (
                *field_index,
                engine.body.values.type_of(*receiver).or_else(|| {
                    let l = operand_local(engine.body, Operand::Value(*receiver))?;
                    engine.locals().get(l as usize).map(|l| l.type_id)
                }),
            ),
            _ => return None,
        },
    };
    Some((
        field_index,
        engine.type_table().peel_spelled_refs(receiver_type?),
    ))
}

/// Whether `op` (through copy temps) reads the length of a `List` or `String`,
/// which the runtime keeps in `0..2^31`. Any other `i32` field may be negative.
pub(super) fn is_seq_length(engine: &Engine, binds: &Binds, op: Operand) -> bool {
    field_read(engine, binds, op).is_some_and(|(field_index, receiver)| {
        field_index == SeqField::Len.index() && engine.type_table().is_seq_container(receiver)
    })
}

/// Whether `op` (through copy temps) reads a length no write makes negative:
/// an [`is_seq_length`], or a `LinearArray`'s `len`.
fn is_length_read(engine: &Engine, binds: &Binds, op: Operand) -> bool {
    let Some((field_index, receiver)) = field_read(engine, binds, op) else {
        return false;
    };
    let types = engine.type_table();
    if types.is_seq_container(receiver) {
        return field_index == SeqField::Len.index();
    }
    // By its declared name, so a reordered struct loses the fact rather than
    // lending it to another field.
    types.is_compiler_item_type(receiver, CompilerItem::LinearArray)
        && types.nominal_def(receiver).is_some_and(|def| {
            let defs = types.defs();
            defs.members(def)
                .iter()
                .filter(|&&m| defs.kind(m) == DefKind::Field)
                .nth(field_index as usize)
                .is_some_and(|&m| defs.name(m) == "len")
        })
}

/// Whether `op` is `>= 0` because it holds some length, if not the current one:
/// [`is_length_read`], or a local every write of which stores one, itself or
/// through another such local, up to [`MAX_BIND_CHAIN`] deep. A write to the
/// sequence after the `let` leaves [`Binds`] without the local but its value
/// still a length.
fn is_length_valued(engine: &mut Engine, binds: &Binds, op: Operand) -> bool {
    length_valued_within(
        engine,
        binds,
        op,
        MAX_BIND_CHAIN,
        &mut hashmap::IndexMap::default(),
    )
}

/// [`is_length_valued`] within `depth` locals. `seen` holds the answer for each
/// local and depth already asked, so a local that many writes store is
/// walked once at each depth rather than once per path to it.
fn length_valued_within(
    engine: &mut Engine,
    binds: &Binds,
    op: Operand,
    depth: usize,
    seen: &mut hashmap::IndexMap<(u32, usize), bool>,
) -> bool {
    if is_length_read(engine, binds, op) {
        return true;
    }
    let Some(local) = operand_local(engine.body, op) else {
        return false;
    };
    if depth == 0 {
        return false;
    }
    if let Some(&known) = seen.get(&(local, depth)) {
        return known;
    }
    let Some(StmtKind::Let {
        value: Some(bound), ..
    }) = sole_let(engine, local).map(|def| engine.body.stmts[def].kind.clone())
    else {
        return false;
    };
    // The recursion takes the engine the assignments borrow.
    let assigned = engine
        .local_assigned_values(local)
        .map(Iterator::collect::<Vec<_>>);
    let valued = length_valued_within(engine, binds, bound, depth - 1, seen)
        && assigned.is_some_and(|values| {
            values
                .into_iter()
                .all(|v| length_valued_within(engine, binds, v, depth - 1, seen))
        });
    seen.insert((local, depth), valued);
    valued
}

/// Whether `op` is `>= 0`: [`is_length_valued`], or a constant that is.
pub(super) fn is_non_negative(engine: &mut Engine, binds: &Binds, op: Operand) -> bool {
    is_length_valued(engine, binds, op)
        || parse_const_i64(engine, binds, op).is_some_and(|c| c >= 0)
}

/// Parse an operand (through copy temps) as a constant `i64`. Constants live in
/// the value **pool** as `Operand::Value(Int)`.
pub(super) fn parse_const_i64(view: &impl BodyView, binds: &Binds, op: Operand) -> Option<i64> {
    match resolve(view, binds, op) {
        Operand::Value(v) => pool_int_const(view, v),
        Operand::Expr(_) => None,
    }
}

/// Parse an operand (through copy temps) as `var_local + const_offset`. A bare
/// local is offset 0; `+ const` accumulates through `Binary(Add)` (either side).
/// Bounded recursion via the copy-temp chain. Lets `arr[q]` where `q = p + 2`,
/// `p = pos + 1` decompose to `(pos, 3)`.
///
/// A bare `Local(idx)` is a variable in its own right: its bind is followed only
/// when that exposes a cleaner var+offset (`let q = p + 2`); otherwise the local
/// itself is the var, so `let parent = <opaque block>` still matches a check
/// `parent >= bound` by its stable index instead of dead-ending in the block.
pub(super) fn parse_var_offset(engine: &Engine, binds: &Binds, op: Operand) -> Option<(u32, i64)> {
    parse_var_offset_depth(engine, binds, op, 0)
}

/// Bind-chain / arithmetic depth cap, matching [`resolve`]'s bounded walk, so a
/// pathological copy chain (`let a1 = a0; let a2 = a1; …`) cannot recurse
/// without bound. Exceeding it only forgoes an optimization, never miscompiles.
pub(super) const VAR_OFFSET_MAX_DEPTH: u32 = 16;

fn parse_var_offset_depth(
    engine: &Engine,
    binds: &Binds,
    op: Operand,
    depth: u32,
) -> Option<(u32, i64)> {
    if depth >= VAR_OFFSET_MAX_DEPTH {
        return None;
    }
    if let Operand::Expr(e) = op
        && let ExprKind::Local { index, .. } = &engine.body.exprs[e].kind
    {
        let idx = *index;
        if let Some(&b) = binds.get(&idx)
            && let Some(vo) = parse_var_offset_depth(engine, binds, b, depth + 1)
        {
            return Some(vo);
        }
        return Some((idx, 0));
    }
    match resolve(engine, binds, op) {
        Operand::Expr(e) => match &engine.body.exprs[e].kind {
            ExprKind::Local { index, .. } => Some((*index, 0)),
            ExprKind::Binary {
                left,
                op: NirBinaryOp::Add,
                right,
            } => {
                if let Some((v, o)) = parse_var_offset_depth(engine, binds, *left, depth + 1)
                    && let Some(c) = parse_const_i64(engine, binds, *right)
                {
                    return Some((v, o.checked_add(c)?));
                }
                if let Some((v, o)) = parse_var_offset_depth(engine, binds, *right, depth + 1)
                    && let Some(c) = parse_const_i64(engine, binds, *left)
                {
                    return Some((v, o.checked_add(c)?));
                }
                None
            }
            _ => None,
        },
        // A promoted (`Operand::Value`) `var + const` — the freeze promotes pure
        // arith — decomposed through the value pool.
        Operand::Value(v) => parse_value_offset(engine, v),
    }
}

/// Decompose a pooled value as `Opaque(Local) + const`.
fn parse_value_offset(engine: &Engine, v: ValueId) -> Option<(u32, i64)> {
    match engine.body.values.kind(v) {
        ValueKind::Opaque(_) => operand_local(engine.body, Operand::Value(v)).map(|i| (i, 0)),
        ValueKind::Binary {
            op: NirBinaryOp::Add,
            lhs,
            rhs,
            ..
        } => {
            let (lhs, rhs) = (*lhs, *rhs);
            if let Some((var, o)) = parse_value_offset(engine, lhs)
                && let Some(c) = pool_int_const(engine, rhs)
            {
                return Some((var, o.checked_add(c)?));
            }
            if let Some((var, o)) = parse_value_offset(engine, rhs)
                && let Some(c) = pool_int_const(engine, lhs)
            {
                return Some((var, o.checked_add(c)?));
            }
            None
        }
        _ => None,
    }
}

/// The initialiser operand of `recv.field`, when `recv` resolves (through copy
/// temps and block tails) to a struct literal. Sound because `recv` reaching a
/// `let` binding via [`Binds`] means it is never reassigned or `&mut`-escaped
/// (Wado value semantics), so the field value is fixed at construction.
fn struct_field_init(
    engine: &Engine,
    binds: &Binds,
    recv: Operand,
    field_name: &str,
) -> Option<Operand> {
    let mut cur = resolve(engine, binds, recv);
    for _ in 0..MAX_BIND_CHAIN {
        let Operand::Expr(e) = cur else { break };
        if matches!(&engine.body.exprs[e].kind, ExprKind::StructLiteral { .. }) {
            break;
        }
        let tail = engine.body.block_yield(e)?;
        cur = resolve(engine, binds, tail);
    }
    let Operand::Expr(e) = cur else {
        return None;
    };
    let ExprKind::StructLiteral { fields, .. } = &engine.body.exprs[e].kind else {
        return None;
    };
    fields
        .iter()
        .find(|f| f.name == field_name)
        .map(|f| f.value)
}

/// The `c` for which `bound`, a sequence length, equals `guard_var + c`. Only a
/// length, never negative, proves `guard_var + c` did not wrap.
fn bound_offset_over(
    engine: &Engine,
    binds: &Binds,
    bound: Operand,
    guard_var: u32,
) -> Option<i64> {
    let Operand::Expr(e) = resolve(engine, binds, bound) else {
        return None;
    };
    let ExprKind::FieldAccess {
        expr: recv,
        field_name,
        ..
    } = &engine.body.exprs[e].kind
    else {
        return None;
    };
    let (recv, field_name) = (*recv, field_name.clone());
    if !is_seq_length(engine, binds, Operand::Expr(e)) {
        return None;
    }
    let init = struct_field_init(engine, binds, recv, &field_name)?;
    match parse_var_offset(engine, binds, init) {
        Some((v, c)) if v == guard_var => Some(c),
        _ => None,
    }
}

/// Parse a condition (through copy temps) as `(var + off) OP bound`. Returns
/// `(var_local, off, bound, op)`. Handles both the skeleton form and a
/// **promoted** `Operand::Value` comparison (decomposed through the value pool),
/// so a post-`promote_fields` guard/check condition parses the same as a
/// skeleton one.
pub(super) fn parse_cmp(
    engine: &Engine,
    binds: &Binds,
    cond: Operand,
) -> Option<(u32, i64, BoundKey, NirBinaryOp)> {
    let (left, op, right) = binary_parts(engine.body, resolve(engine, binds, cond))?;
    if !matches!(
        op,
        NirBinaryOp::Lt | NirBinaryOp::LtEq | NirBinaryOp::Gt | NirBinaryOp::GtEq
    ) {
        return None;
    }
    let (var, off) = parse_var_offset(engine, binds, left)?;
    let bound = parse_bound(engine, binds, right)?;
    Some((var, off, bound, op))
}

/// The block whose head holds `loop_body`'s guard: `loop_body`, or the labeled
/// block opening it, innermost first. An inlined `Iterator::next` leaves its
/// range guard there, and the statements past a guard are past it whichever
/// label its `break` leaves.
fn guard_block(engine: &Engine, loop_body: BlockId) -> BlockId {
    let mut block = loop_body;
    while let Some(&first) = engine.body.blocks[block].stmts.first()
        && let StmtKind::LabeledBlock { block: inner, .. } = engine.body.stmts[first].kind
    {
        block = inner;
    }
    block
}

/// Whether a statement of `loop_body` outside [`guard_block`]'s `head` may
/// change `var`: one that follows a labeled block on the way down to `head`.
fn modified_outside_guard_block(
    engine: &Engine,
    loop_body: BlockId,
    head: BlockId,
    var: u32,
) -> bool {
    let mut block = loop_body;
    while block != head {
        let stmts = &engine.body.blocks[block].stmts;
        if stmts[1..]
            .iter()
            .any(|&s| node_modifies(engine, NodeRef::Stmt(s), var, BoundKey::Const(0)))
        {
            return true;
        }
        let StmtKind::LabeledBlock { block: inner, .. } = engine.body.stmts[stmts[0]].kind else {
            unreachable!("guard_block descends through a leading labeled block");
        };
        block = inner;
    }
    false
}

/// The loop-guard head both structural BCE and loop versioning recognise:
/// after any leading `let`s, the first statement is `if !<cond> { break }` with
/// a single-statement break then-block. Returns the guard's statement index and
/// the (still-negated) condition operand. Structural BCE also finds it inside
/// the labeled blocks opening the body ([`guard_block`]); loop versioning,
/// which clones the body around the guard, reads the body's own head only.
pub(super) fn parse_break_guard_head(
    engine: &Engine,
    loop_body: BlockId,
) -> Option<(usize, Operand)> {
    let stmts = &engine.body.blocks[loop_body].stmts;
    let guard_idx = stmts.iter().position(|s| {
        !matches!(
            engine.body.stmts[*s].kind,
            StmtKind::Let { .. } | StmtKind::LetDestructure { .. }
        )
    })?;
    let StmtKind::If {
        condition,
        then_block,
        else_block: None,
    } = &engine.body.stmts[stmts[guard_idx]].kind
    else {
        return None;
    };
    let (cond, gthen) = (*condition, *then_block);
    if engine.body.blocks[gthen].stmts.len() != 1
        || !matches!(
            engine.body.stmts[engine.body.blocks[gthen].stmts[0]].kind,
            StmtKind::Break { .. }
        )
    {
        return None;
    }
    Some((guard_idx, cond))
}

/// Parse a bounds-check condition (through copy temps) that **panics when the
/// guard `var + K < bound` is violated**: `(var + off) >= bound`
/// (`Binary(GtEq)`) or its lowered form `!((var + off) < bound)`. Returns
/// `(var, off, bound)`.
fn parse_check(engine: &Engine, binds: &Binds, cond: Operand) -> Option<(u32, i64, BoundKey)> {
    let (left, right) = ge_check_operands(engine, binds, cond)?;
    parse_ge_pair(engine, binds, left, right)
}

/// Read the two sides of a failing `left >= right` as `(var, off, bound)`.
fn parse_ge_pair(
    engine: &Engine,
    binds: &Binds,
    left: Operand,
    right: Operand,
) -> Option<(u32, i64, BoundKey)> {
    let (var, off) = parse_var_offset(engine, binds, left)?;
    let bound = parse_bound(engine, binds, right)?;
    Some((var, off, bound))
}

/// The `(left, right)` of the failing `left >= right` predicate a bounds-check
/// condition denotes: `(left >= right)` directly, or its lowered form
/// `!(left < right)`. Handles both the skeleton (`Operand::Expr`) and a
/// **promoted** comparison (`Operand::Value`, decomposed through the value
/// **pool**). Operands are returned raw (caller decides how to parse each side).
pub(super) fn ge_check_operands(
    engine: &Engine,
    binds: &Binds,
    cond: Operand,
) -> Option<(Operand, Operand)> {
    if let Some((left, NirBinaryOp::GtEq, right)) =
        binary_parts(engine.body, resolve(engine, binds, cond))
    {
        return Some((left, right));
    }
    lt_operands(engine, binds, negated_operand(engine, binds, cond)?)
}

/// The operand a condition negates: `!x`, or the `x == 0` a lowered `&&` leaves
/// where source wrote `!(a && b)`. Returns `x`. A non-boolean `i == 0` also
/// parses here, and dead-ends in the caller that tries to read `i` as a
/// comparison — the recursion, not a type, is what rejects it.
pub(super) fn negated_operand(
    view: &impl BodyView,
    binds: &Binds,
    cond: Operand,
) -> Option<Operand> {
    let cond = resolve(view, binds, cond);
    if let Some((left, NirBinaryOp::Eq, right)) = binary_parts(view.body(), cond) {
        return eq_false_operand(view, binds, left, right);
    }
    match cond {
        Operand::Expr(ce) => match &view.body().exprs[ce].kind {
            ExprKind::Unary {
                op: NirUnaryOp::Not,
                expr: inner,
            } => Some(*inner),
            _ => None,
        },
        Operand::Value(v) => match view.body().values.kind(v) {
            ValueKind::Unary {
                op: NirUnaryOp::Not,
                operand,
                ..
            } => Some(Operand::Value(*operand)),
            _ => None,
        },
    }
}

/// The other side of an `x == false`, whichever side the constant sits on.
fn eq_false_operand(
    view: &impl BodyView,
    binds: &Binds,
    a: Operand,
    b: Operand,
) -> Option<Operand> {
    if is_const_false(view, binds, b) {
        return Some(a);
    }
    is_const_false(view, binds, a).then_some(b)
}

/// Is this operand a constant `false`? A source `false` pools as a bool and the
/// zero a lowering synthesises as an int, so both spellings are asked for.
fn is_const_false(view: &impl BodyView, binds: &Binds, op: Operand) -> bool {
    is_const_bool(view, binds, op, false)
}

fn is_const_bool(view: &impl BodyView, binds: &Binds, op: Operand, value: bool) -> bool {
    parse_const_i64(view, binds, op) == Some(i64::from(value))
        || view.body().operand_const_bool(resolve(view, binds, op)) == Some(value)
}

/// One conjunct of the predicate a panic guard must be shown to hold.
#[derive(Clone, Copy)]
pub(super) enum Conjunct {
    /// Holds when `left < right` — the shape every bounds check has.
    Lt(Operand, Operand),
    /// Holds when `floor <= var + off` — a range check's lower half, which no
    /// upper-bound `BoundKey` can express.
    AtLeast(u32, i64, i64),
}

/// The conjuncts of the predicate a panic guard `if <cond> { panic }` refutes.
/// A plain bounds check gives one. `!(A & B)` — what `assert 0 <= i < n`
/// lowers to — gives one per conjunct, and the guard is dead only when every
/// one of them holds. `None` when some conjunct is not a comparison this can
/// classify, so a caller never proves a subset and calls it the whole.
pub(super) fn check_conjuncts(
    engine: &Engine,
    binds: &Binds,
    cond: Operand,
) -> Option<Vec<Conjunct>> {
    check_conjuncts_with_le(engine, binds, cond)?
        .into_iter()
        .map(|part| match part {
            LeConjunct::Part(part) => Some(part),
            LeConjunct::Le(..) => None,
        })
        .collect()
}

/// A conjunct of [`check_conjuncts_with_le`]: one [`check_conjuncts`] reads, or
/// an upper half `left <= right` it leaves unread.
pub(super) enum LeConjunct {
    Part(Conjunct),
    Le(Operand, Operand),
}

/// [`check_conjuncts`], reading an upper half `left <= right` too, for a caller
/// that proves it itself.
pub(super) fn check_conjuncts_with_le(
    engine: &Engine,
    binds: &Binds,
    cond: Operand,
) -> Option<Vec<LeConjunct>> {
    if let Some((left, right)) = ge_check_operands(engine, binds, cond) {
        return Some(vec![LeConjunct::Part(Conjunct::Lt(left, right))]);
    }
    let inner = negated_operand(engine, binds, cond)?;
    let mut parts = Vec::new();
    collect_and_operands(engine, binds, inner, &mut parts);
    parts
        .into_iter()
        .map(|p| {
            if let Some(part) = classify_conjunct(engine, binds, p) {
                return Some(LeConjunct::Part(part));
            }
            let (left, NirBinaryOp::LtEq, right) = cmp_parts(engine, binds, p)? else {
                return None;
            };
            Some(LeConjunct::Le(left, right))
        })
        .collect()
}

/// Flatten a conjunction tree into its leaf operands.
pub(super) fn collect_and_operands(
    engine: &Engine,
    binds: &Binds,
    op: Operand,
    out: &mut Vec<Operand>,
) {
    collect_operands_as(engine, binds, op, true, out);
}

/// Flatten `op` into the leaf operands that each evaluate to `held` wherever
/// `op` does: a conjunction's where it held, a disjunction's where it failed.
pub(super) fn collect_operands_as(
    view: &impl BodyView,
    binds: &Binds,
    op: Operand,
    held: bool,
    out: &mut Vec<Operand>,
) {
    let Some((left, right)) = junction_operands(view, binds, op, held) else {
        out.push(op);
        return;
    };
    collect_operands_as(view, binds, left, held, out);
    collect_operands_as(view, binds, right, held, out);
}

/// The two operands of a conjunction (`held`) or a disjunction, in every form
/// one takes: `&&` or a bool `&`, the `if a { b } else { false }` a captured
/// operand turns `&&` into, and the pooled `Select(a, b, false)` of the
/// promoted form; `||`, `|` and `if a { true } else { b }` likewise.
fn junction_operands(
    view: &impl BodyView,
    binds: &Binds,
    op: Operand,
    held: bool,
) -> Option<(Operand, Operand)> {
    let op = resolve_through_opaque(view, binds, op);
    let (short_circuit, bitwise) = if held {
        (NirBinaryOp::And, NirBinaryOp::BitAnd)
    } else {
        (NirBinaryOp::Or, NirBinaryOp::BitOr)
    };
    if let Some((left, kind, right)) = binary_parts(view.body(), op) {
        // `&` on two bools is `&&` without the short-circuit, so it splits the
        // same way. On integers it is not a conjunction at all.
        let junction = kind == short_circuit || (kind == bitwise && operand_is_bool(view, op));
        return junction.then_some((left, right));
    }
    let (cond, then, else_) = choice_arms(view, op)?;
    let (absorbing, other) = if held { (else_, then) } else { (then, else_) };
    is_const_bool(view, binds, absorbing, !held).then_some((cond, other))
}

/// The `(condition, then, else)` of a two-armed choice, skeleton or promoted: an
/// `if` whose branches each yield one operand, or the `Select` it promotes to.
pub(super) fn choice_arms(
    view: &impl BodyView,
    op: Operand,
) -> Option<(Operand, Operand, Operand)> {
    let body = view.body();
    match op {
        Operand::Expr(e) => {
            let ExprKind::If {
                condition,
                then_branch,
                else_branch: Some(else_branch),
            } = &body.exprs[e].kind
            else {
                return None;
            };
            Some((
                *condition,
                body.block_tail(*then_branch)?,
                body.block_tail(*else_branch)?,
            ))
        }
        Operand::Value(v) => match body.values.kind(v) {
            ValueKind::Select { cond, then, else_ } => Some((
                Operand::Value(*cond),
                Operand::Value(*then),
                Operand::Value(*else_),
            )),
            _ => None,
        },
    }
}

/// Is this operand's type `bool`? A promoted value records its source type, and
/// one that recorded none answers no rather than panicking a read-only pass.
fn operand_is_bool(view: &impl BodyView, op: Operand) -> bool {
    match op {
        Operand::Expr(e) => view.body().exprs[e].type_id == TypeTable::BOOL,
        Operand::Value(v) => view.body().values.type_of(v) == Some(TypeTable::BOOL),
    }
}

/// Classify one conjunct by which side carries the constant: a constant on the
/// left of `<` / `<=` is a floor under the other side, anything else is read as
/// the familiar `left < right`.
fn classify_conjunct(engine: &Engine, binds: &Binds, op: Operand) -> Option<Conjunct> {
    let (left, op_kind, right) = cmp_parts(engine, binds, op)?;
    if let Some(c) = parse_const_i64(engine, binds, left) {
        let floor = match op_kind {
            NirBinaryOp::Lt => c.checked_add(1)?,
            NirBinaryOp::LtEq => c,
            _ => return None,
        };
        let (var, off) = parse_var_offset(engine, binds, right)?;
        return Some(Conjunct::AtLeast(var, off, floor));
    }
    (op_kind == NirBinaryOp::Lt).then_some(Conjunct::Lt(left, right))
}

/// The `(left, op, right)` of a `<` / `<=` comparison, skeleton or promoted.
fn cmp_parts(
    engine: &Engine,
    binds: &Binds,
    op: Operand,
) -> Option<(Operand, NirBinaryOp, Operand)> {
    let (left, kind, right) = binary_parts(engine.body, resolve_through_opaque(engine, binds, op))?;
    matches!(kind, NirBinaryOp::Lt | NirBinaryOp::LtEq).then_some((left, kind, right))
}

/// The `(left, right)` of a strict `left < right`, skeleton or promoted.
fn lt_operands(engine: &Engine, binds: &Binds, op: Operand) -> Option<(Operand, Operand)> {
    match cmp_parts(engine, binds, op)? {
        (left, NirBinaryOp::Lt, right) => Some((left, right)),
        _ => None,
    }
}

/// The constant `MASK` of a `value & MASK` (through copy temps / value pool), if
/// either operand is a constant.
fn bitand_mask(engine: &Engine, binds: &Binds, op: Operand) -> Option<i64> {
    let (left, NirBinaryOp::BitAnd, right) = binary_parts(engine.body, resolve(engine, binds, op))?
    else {
        return None;
    };
    parse_const_i64(engine, binds, right).or_else(|| parse_const_i64(engine, binds, left))
}

/// A pooled value's constant `i64`, if it is an `Int`. The pool holds the `u64` bit pattern, and every caller here
/// compares signed, so an unsigned constant past `i64::MAX` is refused rather
/// than read as the negative it would order as.
fn pool_int_const(view: &impl BodyView, v: ValueId) -> Option<i64> {
    let (val, ty) = view.body().values.kind(v).as_int()?;
    let signed = !view.types().is_unsigned_int(ty);
    (signed || i64::try_from(val).is_ok()).then_some(val as i64)
}

/// Conservatively, does statement `s` modify `var` or `bound`'s backing, as
/// [`modified_root`] counts a modification? Sound
/// over-approximation: a false "modifies" only forgoes an elimination. The
/// guard/check's own `panic(msg)` is a free call on neither root, so it does not
/// trip this — keeping a clean check eliminable.
pub(super) fn stmt_modifies(engine: &Engine, s: StmtId, var: u32, bound: BoundKey) -> bool {
    node_modifies(engine, NodeRef::Stmt(s), var, bound)
}

/// [`stmt_modifies`] over an arbitrary node subtree (e.g. the right operand of a
/// short-circuit `||`).
pub(super) fn node_modifies(engine: &Engine, node: NodeRef, var: u32, bound: BoundKey) -> bool {
    Summaries::default()
        .of(engine, node)
        .modifies_guard(engine, var, bound)
}

/// The kinds of object a read of `root` through `path` passes, as
/// [`read_kinds`](super::writes::read_kinds) names them: each container on the
/// way to the field. `None` where a type on the way has no fields registered.
fn path_read_kinds(engine: &Engine, root: u32, path: FieldPath) -> Option<Vec<TypeId>> {
    let types = engine.type_table();
    let mut container = engine.locals()[root as usize].type_id;
    let mut kinds = Vec::new();
    for field in path.fields() {
        kinds.push(types.object_kind(container));
        let holder = types.peel_spelled_refs(container);
        container = match types.get(holder) {
            ResolvedType::Struct { .. } => {
                *types.struct_field_types(holder)?.get(field as usize)?
            }
            ResolvedType::Tuple(elements) => *elements.get(field as usize)?,
            _ => return None,
        };
    }
    Some(kinds)
}

impl Summary {
    /// Whether the subtree may change `var` or what `bound` reads, as
    /// [`node_modifies`] answers. A store through an alias changes a field
    /// bound only where it reaches an object the bound's read passes: a write
    /// to a list's element leaves the list's length.
    fn modifies_guard(&self, engine: &Engine, var: u32, bound: BoundKey) -> bool {
        self.modifies(engine, var) || self.modifies_bound(engine, bound)
    }

    /// Whether the subtree may change what `bound` reads.
    fn modifies_bound(&self, engine: &Engine, bound: BoundKey) -> bool {
        match bound {
            BoundKey::Local(local) => self.modifies(engine, local),
            BoundKey::Field(root, path) => {
                let kinds = path_read_kinds(engine, root, path);
                self.modifies_read(engine, root, kinds.as_deref())
            }
            BoundKey::Const(_) => false,
        }
    }
}

/// Structural loop-guard BCE. Recognises the loop guard `if !(var < bound) { break }` at
/// the loop head and drives to `false` a dominated bounds-check
/// `if (var >= bound) { panic }` in the body — by **structural** comparison of
/// the skeleton reads plus a position-aware "no modification of `var`/`bound`
/// between the guard and the check" scan.
fn structural_loop_guard(
    engine: &mut Engine,
    parent: BlockId,
    loop_stmt: StmtId,
    loop_body: BlockId,
    binds: &Binds,
) -> bool {
    let head = guard_block(engine, loop_body);
    let Some((guard_idx, gcond)) = parse_break_guard_head(engine, head) else {
        return false;
    };
    let stmts = engine.body.blocks[head].stmts.clone();
    // What holds past the guard: the operand of `!(…)`, or a comparison
    // `if var >= bound { break }` turned round.
    let inner = negated_operand(engine, binds, gcond);
    let cmp = break_guard_cmp(engine, binds, gcond);
    // A floor guard `var >= C` proves the lower half of a range check, and no
    // upper half.
    let floor = match inner {
        Some(inner) => guard_floor(engine, binds, inner),
        None => cmp.and_then(cmp_floor),
    };
    if let Some(floor) = floor {
        let mut changed = false;
        for &s in stmts.iter().skip(guard_idx + 1) {
            if modifies_any_root(engine, NodeRef::Stmt(s), &[floor.var]) {
                break;
            }
            changed |= refute_panic_checks(
                engine,
                NodeRef::Stmt(s),
                binds,
                Some(floor),
                |_: &Engine, _: &Binds, _: Operand, _: Operand| false,
            );
        }
        return changed;
    }
    let Some((var, goff, bound, gop)) = cmp else {
        return false;
    };
    // Walk the statements after the guard in order, eliminating dominated checks
    // nested anywhere inside each — an inlined `index` check is an `If`
    // within the statement's expression block — and stopping at the first
    // statement that modifies `var` / `bound`. A `<` guard refutes only the same
    // wrapping index; a `<=` guard also refutes an offset bound; a constant
    // bound refutes by arithmetic on the upper bound it leaves.
    let strategy = match (gop, bound) {
        (_, BoundKey::Const(c)) => match guard_const_ub(goff, gop, c) {
            Some(ub) => GuardStrategy::ConstUb(ub),
            None => return false,
        },
        (NirBinaryOp::Lt, _) => GuardStrategy::SameOffset,
        (NirBinaryOp::LtEq, BoundKey::Local(gbl)) if goff == 0 => GuardStrategy::LeLocal(gbl),
        _ => return false,
    };
    // A `<` guard leaves `var` a step below its bound, so the `+ 1` of a
    // counting loop cannot wrap and the entry constant floors every iteration,
    // as does a `<=` guard on a constant below the most `var`'s type holds. A
    // `<=` guard on a local has no such headroom of its own. Under `var <= gbl`,
    // a check whose upper half is refuted reads a length `gbl + c` with
    // `c > 0`, which puts `gbl` below `i32::MAX`, so the floor holds for that
    // check alone; elsewhere `loop_version_bce` buys it back from the
    // versioning residual. That speaks for every earlier `+ 1` only while the
    // body leaves `gbl` as it was.
    let alone = gop == NirBinaryOp::Lt
        || matches!(strategy, GuardStrategy::ConstUb(ub)
            if local_int_max(engine, var).is_some_and(|max| ub < max));
    let hi = match strategy {
        GuardStrategy::ConstUb(ub) => Some(ub),
        GuardStrategy::SameOffset => below_type_max(engine, var),
        GuardStrategy::LeLocal(_) => None,
    };
    // A guard on a snapshot of the counter floors what the counter entered the
    // iteration with, which the snapshot holds.
    let counter = snapshot_source(engine, head, var).unwrap_or(var);
    let floor = (goff == 0
        && (alone
            || matches!(strategy, GuardStrategy::LeLocal(gbl)
                if !modifies_any_root(engine, NodeRef::Block(loop_body), &[gbl])))
        && !modified_outside_guard_block(engine, loop_body, head, counter))
    .then(|| induction_floor(engine, binds, parent, loop_stmt, head, counter))
    .flatten()
    .map(|lo| Floor { var, lo, alone, hi });
    // A `let c = var` under the guard holds what the guard proved of `var` for
    // as long as `c` is unwritten, past a later write to `var`: a range loop
    // reads its index from such a copy after stepping the counter.
    let mut guarded = vec![var];
    // The same `goff == 0` the floor rests on: a guard on a wrapping `var + goff`
    // caps nothing.
    let cap = hi.filter(|_| goff == 0);
    let mut changed = false;
    for &s in stmts.iter().skip(guard_idx + 1) {
        let summary = Summaries::default().of(engine, NodeRef::Stmt(s));
        guarded.retain(|&v| !summary.modifies_guard(engine, v, bound));
        if guarded.is_empty() {
            break;
        }
        for &v in &guarded {
            let floor = floor.map(|f| Floor { var: v, ..f });
            let node = NodeRef::Stmt(s);
            if let Some(cap) = cap {
                changed |= refute_past_cap(engine, node, binds, v, cap);
            }
            changed |= match strategy {
                GuardStrategy::SameOffset => {
                    eliminate_checks_in_node(engine, node, v, goff, bound, binds, floor)
                }
                GuardStrategy::LeLocal(gbl) => {
                    eliminate_le_checks_in_node(engine, node, v, gbl, binds, floor)
                }
                GuardStrategy::ConstUb(ub) => {
                    eliminate_const_ub_checks_in_node(engine, node, v, ub, binds, floor)
                }
            };
        }
        if let StmtKind::Let {
            local_index,
            value: Some(value),
            ..
        } = engine.body.stmts[s].kind
            && operand_local(engine.body, value).is_some_and(|v| guarded.contains(&v))
        {
            guarded.push(local_index);
        }
    }
    changed
}

/// Drive to `false` every `if` condition in `node` that asks whether `var`
/// reached past `cap`, the most a dominating guard leaves it: `var == C`,
/// `var > C` or `var >= C` with `C` above what `var` can hold there. A range's
/// step tests `current == T::MAX` under a guard that already rules it out.
fn refute_past_cap(engine: &mut Engine, node: NodeRef, binds: &Binds, var: u32, cap: i64) -> bool {
    let mut holders: Vec<(NodeRef, Operand)> = Vec::new();
    engine.body.for_each_node_under(node, |n| {
        let Some((cond, ..)) = if_parts(engine, n) else {
            return;
        };
        let Some((left, op, right)) = binary_parts(engine.body, resolve(engine, binds, cond))
        else {
            return;
        };
        // A copy `var` the guard covers may itself be bound to the counter it
        // copies, which a later write leaves behind; a read of `var` is `var`.
        let reads_var = |op: Operand| {
            operand_local(engine.body, op) == Some(var)
                || parse_var_offset(engine, binds, op) == Some((var, 0))
        };
        let (konst, op) = if reads_var(left) {
            (right, op)
        } else if reads_var(right)
            && let Some(converse) = op.converse()
        {
            (left, converse)
        } else {
            return;
        };
        let Some(c) = parse_const_i64(engine, binds, konst) else {
            return;
        };
        let past = match op {
            NirBinaryOp::Eq | NirBinaryOp::GtEq => c > cap,
            NirBinaryOp::Gt => c >= cap,
            _ => false,
        };
        if past && is_pure_operand(engine.body, cond) {
            holders.push((n, cond));
        }
    });
    let changed = !holders.is_empty();
    for (holder, cond) in holders {
        eliminate_condition(engine, holder, cond);
    }
    changed
}

/// The most `var`'s integer type holds, where the type table says.
fn local_int_max(engine: &Engine, var: u32) -> Option<i64> {
    let local = &engine.locals()[var as usize];
    let (_, max) = engine
        .type_table()
        .primitive_head(local.type_id)?
        .int_range()?;
    i64::try_from(max).ok()
}

/// The most `var` holds under `var < bound`: a step below its type's most.
fn below_type_max(engine: &Engine, var: u32) -> Option<i64> {
    local_int_max(engine, var).map(|max| max - 1)
}

/// How a parsed loop guard refutes the checks it dominates.
enum GuardStrategy {
    /// `var + goff < bound`: refutes a check at the identical offset and bound.
    SameOffset,
    /// `var <= gbound_local`: refutes a check whose bound is `gbound + c`.
    LeLocal(u32),
    /// `var <= ub`: refutes a check `var + j >= C` for every `ub + j < C`.
    ConstUb(i64),
}

/// A proven `var >= lo`. Unless `alone`, it holds only where the same check's
/// upper half is refuted too, which is what rules out the wrap it rests on.
/// `hi`, where a guard caps `var` too, is the most it holds there.
#[derive(Clone, Copy)]
struct Floor {
    var: u32,
    lo: i64,
    alone: bool,
    hi: Option<i64>,
}

/// Drive to `false` the condition of every `if <cond> { panic }` (no else)
/// nested in `node` for which `refute` proves the condition is false, and drop
/// a proven conjunct from one it proves only in part. Both `StmtKind::If` and
/// `ExprKind::If` holders are handled (an inlined bounds check sits in value
/// position). Candidates are collected first — the walk borrows the body
/// immutably — then rewritten.
fn refute_panic_checks(
    engine: &mut Engine,
    node: NodeRef,
    binds: &Binds,
    floor: Option<Floor>,
    refute: impl Refute,
) -> bool {
    let floor_alone = floor.filter(|f| f.alone);
    let mut holders: Vec<(NodeRef, Operand)> = Vec::new();
    let mut proven_conjuncts: Vec<ConjunctSlot> = Vec::new();
    engine.body.for_each_node_under(node, |n| {
        // Driving the condition to `false` drops the expression with it, so a
        // condition that writes — an `assert`'s operand capture spliced into
        // the comparison — would lose a store the surviving path still makes.
        let Some(cond) = panic_guard_check(engine, n) else {
            return;
        };
        if !is_pure_operand(engine.body, cond) {
            return;
        }
        if check_refuted(engine, binds, cond, floor, &refute) {
            holders.push((n, cond));
        } else {
            // One per check: dropping a conjunct reshapes the `&` tree the
            // other slots name. The fixpoint around this pass takes the rest.
            proven_conjuncts.extend(
                written_conjuncts(engine, cond)
                    .into_iter()
                    .find(|slot| conjunct_holds(engine, binds, slot.operand, floor_alone, &refute)),
            );
        }
    });
    let mut changed = false;
    for (holder, cond) in holders {
        eliminate_condition(engine, holder, cond);
        changed = true;
    }
    // A proven half of a range check: `!(0 <= i & i < n)` under a guard that
    // proves `i < n` keeps only `!(0 <= i)`.
    for slot in proven_conjuncts {
        changed |= slot.drop_from_check(engine);
    }
    changed
}

/// One conjunct of a check's `&` tree, as the operand slot of the `&` that
/// holds it.
struct ConjunctSlot {
    parent: ExprId,
    left: bool,
    operand: Operand,
}

impl ConjunctSlot {
    /// Rewrite the `&` holding this proven conjunct to its other operand.
    fn drop_from_check(&self, engine: &mut Engine) -> bool {
        let ExprKind::Binary { left, right, .. } = engine.body.exprs[self.parent].kind else {
            unreachable!("a conjunct slot is an operand of a `&`");
        };
        match if self.left { right } else { left } {
            Operand::Expr(other) => {
                engine.become_expr(self.parent, other);
                true
            }
            other => engine.redirect_expr(self.parent, other),
        }
    }
}

/// Whether the whole predicate a panic guard refutes is proven. A negated
/// conjunction — what `assert 0 <= i < n` lowers to — is dead only when every
/// conjunct holds.
fn check_refuted(
    engine: &Engine,
    binds: &Binds,
    cond: Operand,
    floor: Option<Floor>,
    refute: &impl Refute,
) -> bool {
    let Some(parts) = check_conjuncts(engine, binds, cond) else {
        return false;
    };
    // A floor not `alone` rests on an upper half this check must also refute.
    let has_upper = parts.iter().any(|p| matches!(p, Conjunct::Lt(..)));
    let floor = floor.filter(|f| f.alone || has_upper);
    parts
        .into_iter()
        .all(|part| part_holds(engine, binds, part, floor, refute))
}

/// Whether one conjunct of a check holds: an upper half by `refute`, a constant
/// floor by the caller's proven `floor` on that variable or by its own.
fn part_holds(
    engine: &Engine,
    binds: &Binds,
    part: Conjunct,
    floor: Option<Floor>,
    refute: &impl Refute,
) -> bool {
    match part {
        Conjunct::Lt(left, right) => refute.lt(engine, binds, left, right),
        // `var >= lo` bounds `var + off` only while the add cannot wrap: a
        // positive `off` needs a cap on `var` that keeps the sum in its type.
        Conjunct::AtLeast(v, off, f) => floor
            .into_iter()
            .chain(refute.own_floor(engine, binds, v))
            .any(|floor| {
                let no_wrap = off <= 0
                    || floor
                        .hi
                        .zip(local_int_max(engine, v))
                        .is_some_and(|(hi, max)| hi.checked_add(off).is_some_and(|top| top <= max));
                floor.var == v && no_wrap && floor.lo.checked_add(off).is_some_and(|l| l >= f)
            }),
    }
}

fn conjunct_holds(
    engine: &Engine,
    binds: &Binds,
    op: Operand,
    floor: Option<Floor>,
    refute: &impl Refute,
) -> bool {
    classify_conjunct(engine, binds, op)
        .is_some_and(|part| part_holds(engine, binds, part, floor, refute))
}

/// The conjuncts of a check `!(A & B …)` written in the condition itself, not
/// reached through a `let`: rewriting one of those would change the bound
/// value at its other reads. Empty for a check of one conjunct, which
/// [`check_refuted`] answers whole.
fn written_conjuncts(engine: &Engine, cond: Operand) -> Vec<ConjunctSlot> {
    let Operand::Expr(ce) = cond else {
        return Vec::new();
    };
    let ExprKind::Unary {
        op: NirUnaryOp::Not,
        expr: Operand::Expr(inner),
    } = engine.body.exprs[ce].kind
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    if is_conjunction(engine, inner) {
        collect_written_conjuncts(engine, inner, &mut out);
    }
    out
}

fn collect_written_conjuncts(engine: &Engine, e: ExprId, out: &mut Vec<ConjunctSlot>) {
    let ExprKind::Binary { left, right, .. } = engine.body.exprs[e].kind else {
        unreachable!("only a conjunction is walked");
    };
    for (operand, is_left) in [(left, true), (right, false)] {
        match operand {
            Operand::Expr(child) if is_conjunction(engine, child) => {
                collect_written_conjuncts(engine, child, out);
            }
            operand => out.push(ConjunctSlot {
                parent: e,
                left: is_left,
                operand,
            }),
        }
    }
}

fn is_conjunction(engine: &Engine, e: ExprId) -> bool {
    engine.body.exprs[e].type_id == TypeTable::BOOL
        && matches!(
            engine.body.exprs[e].kind,
            ExprKind::Binary {
                op: NirBinaryOp::And | NirBinaryOp::BitAnd,
                ..
            }
        )
}

/// Drive to `false` every else-less `if (var >= bound) { panic }` nested in
/// `node` whose `var` / `bound` match the guard structurally. The guard gives
/// `var + k < bound`, and a check `var + j >= bound` is refuted only for
/// `j == k`: Wado add wraps, so if `var + k` overflows the guard passes on a
/// wrapped-negative value while a smaller `var + j` stays in range.
fn eliminate_checks_in_node(
    engine: &mut Engine,
    node: NodeRef,
    var: u32,
    k: i64,
    bound: BoundKey,
    binds: &Binds,
    floor: Option<Floor>,
) -> bool {
    refute_panic_checks(
        engine,
        node,
        binds,
        floor,
        |engine: &Engine, binds: &Binds, left: Operand, right: Operand| {
            matches!(
                parse_ge_pair(engine, binds, left, right),
                Some((cvar, cj, cbound)) if cvar == var && cbound == bound && cj == k
            )
        },
    )
}

/// `<=` loop-guard elimination: under `var <= gbound`, drive to `false` each
/// dominated check `var + j >= B` where `B` is `gbound + c` with `c > j >= 0`.
fn eliminate_le_checks_in_node(
    engine: &mut Engine,
    node: NodeRef,
    var: u32,
    gbound: u32,
    binds: &Binds,
    floor: Option<Floor>,
) -> bool {
    refute_panic_checks(
        engine,
        node,
        binds,
        floor,
        |engine: &Engine, binds: &Binds, left: Operand, right: Operand| {
            let Some((cvar, cj)) = parse_var_offset(engine, binds, left) else {
                return false;
            };
            cvar == var
                && cj >= 0
                && bound_offset_over(engine, binds, right, gbound).is_some_and(|c| c > cj)
        },
    )
}

/// The constant upper bound a guard `var + goff OP C` leaves on its live path.
/// Only `goff == 0` yields one: Wado add wraps, so a guard on `var + goff` can
/// pass on a wrapped-negative sum while `var` itself is near `i32::MAX`.
fn guard_const_ub(goff: i64, op: NirBinaryOp, c: i64) -> Option<i64> {
    if goff != 0 {
        return None;
    }
    match op {
        NirBinaryOp::Lt => c.checked_sub(1),
        NirBinaryOp::LtEq => Some(c),
        _ => None,
    }
}

/// Drive to `false` every dominated check `var + j >= C` (both bounds constant)
/// that the guard's `var <= ub` refutes: `var + j <= ub + j < C`. No separate
/// no-wrap side condition is needed — `j >= 0` rules out an underflow, and
/// `ub + j < C` puts the sum below a constant the program already holds in the
/// index's own type, so it cannot have overflowed either.
fn eliminate_const_ub_checks_in_node(
    engine: &mut Engine,
    node: NodeRef,
    var: u32,
    ub: i64,
    binds: &Binds,
    floor: Option<Floor>,
) -> bool {
    refute_panic_checks(
        engine,
        node,
        binds,
        floor,
        |engine: &Engine, binds: &Binds, left: Operand, right: Operand| {
            matches!(
                parse_ge_pair(engine, binds, left, right),
                Some((cvar, cj, BoundKey::Const(c)))
                    if cvar == var && cj >= 0 && ub.checked_add(cj).is_some_and(|v| v < c)
            )
        },
    )
}

/// A dominating `if (var + K) < bound { … }` proves `var + K < bound` inside its
/// then-block (structural), and a conjunct `C <= var` of a
/// condition `C <= var && var + K < bound` also proves the floor a range check
/// `!(C <= var & var + K < bound)` asks for. Drive to `false` every dominated
/// bounds-check `var + K >= bound` (identical offset — wrapping-add makes the
/// weaker `var + j`, `j < K`, unsound) nested in the then-block, walked in order
/// and stopped once a statement modifies `var` / `bound` (so the fact no longer
/// holds past it).
fn apply_dominating_if(engine: &mut Engine, s: StmtId, binds: &Binds) -> bool {
    let StmtKind::If {
        condition,
        then_block,
        ..
    } = &engine.body.stmts[s].kind
    else {
        return false;
    };
    let (cond, then_b) = (*condition, *then_block);
    let mut conjuncts = Vec::new();
    collect_and_operands(engine, binds, cond, &mut conjuncts);
    // `<` proves `var + k < bound`; a later `var + j >= bound` is refuted only
    // for `j == k`, since Wado add wraps (`j < k` need not shrink the index).
    let Some((var, k, bound)) = conjuncts
        .iter()
        .find_map(|&c| match parse_cmp(engine, binds, c) {
            Some((var, k, bound, NirBinaryOp::Lt)) if k >= 0 => Some((var, k, bound)),
            _ => None,
        })
    else {
        return false;
    };
    // A conjunct after the comparison may move `var` or `bound` before the
    // branch runs.
    if cond
        .as_expr()
        .is_some_and(|ce| node_modifies(engine, NodeRef::Expr(ce), var, bound))
    {
        return false;
    }
    // `var < bound` caps `var`; `var + k < bound` caps nothing once it wraps.
    let floor = conjuncts
        .iter()
        .find_map(|&c| guard_floor(engine, binds, c).filter(|f| f.var == var))
        .map(|f| Floor {
            hi: if k == 0 {
                below_type_max(engine, var)
            } else {
                None
            },
            ..f
        });
    let mut changed = false;
    for &ts in &engine.body.blocks[then_b].stmts.clone() {
        if stmt_modifies(engine, ts, var, bound) {
            break;
        }
        changed |= eliminate_checks_in_node(engine, NodeRef::Stmt(ts), var, k, bound, binds, floor);
    }
    changed
}

/// The floor a guard conjunct `c` puts under a variable itself, written either
/// way round: `f <= var`, `f - 1 < var`, `var >= f` or `var > f - 1`.
fn guard_floor(engine: &Engine, binds: &Binds, c: Operand) -> Option<Floor> {
    let (BoundKey::Local(var), lo) = comparison_floor(engine, binds, c)? else {
        return None;
    };
    Some(Floor {
        var,
        lo,
        alone: true,
        hi: None,
    })
}

/// The floor a comparison `var >= C` or `var > C - 1` puts under `var`.
fn cmp_floor((var, off, bound, op): (u32, i64, BoundKey, NirBinaryOp)) -> Option<Floor> {
    let (0, BoundKey::Const(c)) = (off, bound) else {
        return None;
    };
    let lo = match op {
        NirBinaryOp::GtEq => c,
        NirBinaryOp::Gt => c.checked_add(1)?,
        _ => return None,
    };
    Some(Floor {
        var,
        lo,
        alone: true,
        hi: None,
    })
}

/// The comparison that holds past a guard `if cond { break }`: the operand of
/// `cond = !(…)`, or `cond` turned round.
pub(super) fn break_guard_cmp(
    engine: &Engine,
    binds: &Binds,
    cond: Operand,
) -> Option<(u32, i64, BoundKey, NirBinaryOp)> {
    if let Some(inner) = negated_operand(engine, binds, cond) {
        parse_cmp(engine, binds, inner)
    } else {
        let (var, off, bound, op) = parse_cmp(engine, binds, cond)?;
        Some((var, off, bound, op.opposite()?))
    }
}

/// A straight-line early-exit guard `if (var + K >= bound) { return/break }`:
/// after it, the surviving path has `var + K < bound` (structural). Returns
/// `(var, K, bound)`.
fn recognize_early_exit(engine: &Engine, s: StmtId, binds: &Binds) -> Option<(u32, i64, BoundKey)> {
    parse_check(engine, binds, early_exit_condition(engine, s)?)
}

/// The condition of an early exit `if cond { exit }`: no `else`, and a `then`
/// that always leaves, so `cond` is false past it.
fn early_exit_condition(engine: &Engine, s: StmtId) -> Option<Operand> {
    let StmtKind::If {
        condition,
        then_block,
        else_block: None,
    } = engine.body.stmts[s].kind
    else {
        return None;
    };
    block_always_exits(engine, then_block).then_some(condition)
}

fn process_block(engine: &mut Engine, block: BlockId, binds: &Binds) -> bool {
    let mut changed = false;
    // Structural early-exit facts `var < bound`: a fact is used
    // for a later statement's checks while no statement since the guard has
    // modified `var` / `bound` (`stmt_modifies`), then dropped when one does.
    let mut seguards: Vec<(u32, i64, BoundKey)> = Vec::new();
    // The places an early exit `if a >= b { exit }` left below their type's
    // most, `a < b` holding past it. A place needs no bound to be capped, so a
    // field the bounds keys cannot name (`self.inner.start`) is one too.
    let mut capped: Vec<(Place, i64)> = Vec::new();
    let stmts = engine.body.blocks[block].stmts.clone();
    for s in stmts {
        let node = NodeRef::Stmt(s);
        let carried = !seguards.is_empty() || !capped.is_empty();
        if carried {
            let before = Summaries::default().of(engine, node);
            for &(var, k, bound) in &seguards {
                if !before.modifies_guard(engine, var, bound) {
                    changed |= eliminate_checks_in_node(engine, node, var, k, bound, binds, None);
                }
            }
            for &((root, ref fields), cap) in &capped {
                if fields.is_empty() && !before.modifies(engine, root) {
                    changed |= refute_past_cap(engine, node, binds, root, cap);
                }
            }
        }
        changed |= apply_dominating_if(engine, s, binds);
        changed |= process_stmt(engine, block, s, binds);
        if carried {
            let after = Summaries::default().of(engine, node);
            seguards.retain(|&(var, _, bound)| !after.modifies_guard(engine, var, bound));
            capped.retain(|((root, _), _)| !after.modifies(engine, *root));
        }
        // As at a loop guard, a `let c = var` carries what is proven of `var`.
        if let StmtKind::Let {
            local_index,
            value: Some(value),
            ..
        } = engine.body.stmts[s].kind
        {
            if let Some(copied) = operand_local(engine.body, value) {
                let copies: Vec<_> = seguards
                    .iter()
                    .filter(|&&(var, ..)| var == copied)
                    .map(|&(_, k, bound)| (local_index, k, bound))
                    .collect();
                seguards.extend(copies);
            }
            let read = value.as_expr().and_then(|e| place_path(engine.body, e));
            if let Some(&(_, cap)) = capped
                .iter()
                .find(|(place, _)| Some(place) == read.as_ref())
            {
                capped.push(((local_index, Vec::new()), cap));
            }
        }
        if let Some(fact) = recognize_early_exit(engine, s, binds) {
            seguards.push(fact);
        }
        capped.extend(exit_cap(engine, binds, s));
    }
    changed
}

/// The place an early exit `if a >= b { exit }` leaves below its type's most,
/// and that most less one.
fn exit_cap(engine: &Engine, binds: &Binds, s: StmtId) -> Option<(Place, i64)> {
    // Pure, so the read it caps is the place's value after it too.
    let condition = early_exit_condition(engine, s).filter(|&c| is_pure_operand(engine.body, c))?;
    let (left, _) = ge_check_operands(engine, binds, condition)?;
    let read = resolve(engine, binds, left).as_expr()?;
    let place = place_path(engine.body, read)?;
    let (_, max) = int_range(engine, engine.body.exprs[read].type_id)?;
    Some((place, max - 1))
}

fn process_stmt(engine: &mut Engine, parent: BlockId, s: StmtId, binds: &Binds) -> bool {
    let shape = match &engine.body.stmts[s].kind {
        StmtKind::Loop { body: lb } => StmtShape::Loop(*lb),
        StmtKind::If {
            then_block,
            else_block,
            ..
        } => StmtShape::If(*then_block, *else_block),
        StmtKind::LabeledBlock { block, .. } => StmtShape::Labeled(*block),
        _ => StmtShape::None,
    };
    match shape {
        StmtShape::Loop(lb) => process_loop(engine, parent, s, lb, binds),
        StmtShape::If(then_b, else_b) => {
            let mut changed = process_block(engine, then_b, binds);
            if let Some(eb) = else_b {
                changed |= process_block(engine, eb, binds);
            }
            changed
        }
        StmtShape::Labeled(b) => process_block(engine, b, binds),
        // A block in *value* position — `let s = { … loop { … } … }`, the shape
        // inlining leaves behind — is a straight-line block like any other, and
        // without this its statements (the loop among them) are never visited.
        StmtShape::None => process_nested_blocks(engine, NodeRef::Stmt(s), binds),
    }
}

/// Run [`process_block`] on the outermost blocks nested in `node`'s expression
/// tree. The walk stops at each block, since `process_block` recurses itself.
fn process_nested_blocks(engine: &mut Engine, node: NodeRef, binds: &Binds) -> bool {
    let mut blocks: Vec<BlockId> = Vec::new();
    engine.body.walk_nodes_under::<()>(node, |n| match n {
        NodeRef::Block(b) => {
            blocks.push(b);
            ControlFlow::Continue(false)
        }
        _ => ControlFlow::Continue(true),
    });
    let mut changed = false;
    for b in blocks {
        changed |= process_block(engine, b, binds);
    }
    changed
}

enum StmtShape {
    Loop(BlockId),
    If(BlockId, Option<BlockId>),
    Labeled(BlockId),
    None,
}

fn process_loop(
    engine: &mut Engine,
    parent: BlockId,
    loop_stmt: StmtId,
    loop_body: BlockId,
    binds: &Binds,
) -> bool {
    // Loop-head guard `i < bound` / `i <= bound` → dominated body checks. Kept
    // as its own step because loop_version_bce keys on the guard/check shapes it
    // leaves (its target checks relate `H`/`B` only at the call site, so nothing
    // here can prove them false — they survive for loop_version to version on).
    let mut changed = structural_loop_guard(engine, parent, loop_stmt, loop_body, binds);
    // Treat the body as a straight-line block so early-exit guard facts, the
    // dominating-if rule, and every eliminator fire inside the loop, and nested
    // structures recurse (`process_stmt`). This is sound across the back edge:
    // `process_block` invalidates each early-exit fact the instant a statement
    // reassigns its `var`/`bound` (`stmt_modifies`) and only applies a fact to
    // statements textually after its establishing guard — which, being top-level
    // in the body, executes before them on every iteration.
    changed |= process_block(engine, loop_body, binds);
    changed
}

/// Whether every path through `block` leaves it — via `return`, `break`,
/// `continue` (skips the fall-through for the rest of the iteration), or an `if`
/// whose two arms both exit. An unconditional top-level exit makes the block
/// exit before its end, so `any` is sound (a statement is reached only when no
/// earlier one has already exited).
fn block_always_exits(engine: &Engine, block: BlockId) -> bool {
    engine.body.blocks[block]
        .stmts
        .iter()
        .any(|&s| stmt_always_exits(engine, s))
}

fn stmt_always_exits(engine: &Engine, s: StmtId) -> bool {
    match &engine.body.stmts[s].kind {
        StmtKind::Return { .. } | StmtKind::Break { .. } | StmtKind::Continue => true,
        StmtKind::If {
            then_block,
            else_block: Some(else_block),
            ..
        } => block_always_exits(engine, *then_block) && block_always_exits(engine, *else_block),
        _ => false,
    }
}

/// Promote the condition at `cond` to the constant `false` in its parent slot.
fn set_false(engine: &mut Engine, cond: ExprId) {
    engine.replace_expr_with_value(cond, Value::Bool(false));
}

/// Set the `if` condition held by `holder` (a `StmtKind::If` or `ExprKind::If`)
/// to a pooled `false`, for a **promoted** condition (`Operand::Value`) that has
/// no skeleton expr to [`set_false`]. Mirrors `replace_expr_with_value`'s end
/// state (the condition operand becomes `Operand::Value(false)`) for the operand
/// case.
fn force_condition_false(engine: &mut Engine, holder: NodeRef) {
    let false_v = engine
        .body
        .values
        .alloc_unshared(ValueKind::Bool(false), TypeTable::BOOL);
    match holder {
        NodeRef::Stmt(s) => {
            if let StmtKind::If { condition, .. } = &mut engine.body.stmts[s].kind {
                *condition = Operand::Value(false_v);
            }
        }
        NodeRef::Expr(e) => {
            if let ExprKind::If { condition, .. } = &mut engine.body.exprs[e].kind {
                *condition = Operand::Value(false_v);
            }
        }
        _ => {}
    }
    engine.enqueue(holder);
}

/// Drive the proven-false `if` condition held by `holder` to `false`: a skeleton
/// condition through [`set_false`] (graph-maintaining redirect, keeping the
/// default path byte-identical), a promoted condition through
/// [`force_condition_false`].
pub(super) fn eliminate_condition(engine: &mut Engine, holder: NodeRef, condition: Operand) {
    match condition {
        Operand::Expr(ce) => set_false(engine, ce),
        Operand::Value(_) => force_condition_false(engine, holder),
    }
}

/// Check if a block traps (bounds check failure path): a `panic`, or the bare
/// `unreachable` that `-f bare-asserts` lowers an assertion failure into.
pub(super) fn is_panic_block(engine: &Engine, block: BlockId) -> bool {
    engine.body.blocks[block]
        .stmts
        .iter()
        .any(|s| match &engine.body.stmts[*s].kind {
            StmtKind::Expr(expr) => expr.as_expr().is_some_and(|e| is_panic_call(engine, e)),
            _ => false,
        })
}

/// What proves the halves of a check: an upper half `left < right`, and the
/// floor a variable's own value gives it.
trait Refute {
    fn lt(&self, engine: &Engine, binds: &Binds, left: Operand, right: Operand) -> bool;

    fn own_floor(&self, engine: &Engine, binds: &Binds, var: u32) -> Option<Floor> {
        own_floor(engine, binds, var)
    }
}

impl<F: Fn(&Engine, &Binds, Operand, Operand) -> bool> Refute for F {
    fn lt(&self, engine: &Engine, binds: &Binds, left: Operand, right: Operand) -> bool {
        self(engine, binds, left, right)
    }
}

/// Refutes a check by its operands' own ranges alone, a local every write
/// stores a mask in ([`masked_locals`]) among them.
struct OwnRange {
    masks: hashmap::IndexMap<u32, i64>,
}

impl OwnRange {
    /// The mask `op` lies under: its own `x & MASK`, or its local's.
    fn mask(&self, engine: &Engine, binds: &Binds, op: Operand) -> Option<i64> {
        bitand_mask(engine, binds, op).or_else(|| {
            [op, resolve(engine, binds, op)]
                .into_iter()
                .find_map(|op| self.masks.get(&operand_local(engine.body, op)?).copied())
        })
    }
}

impl Refute for OwnRange {
    /// `left < right` against a constant `right`: a mask caps `left` at
    /// itself, and [`index_upper_bound`] caps a clamped index.
    fn lt(&self, engine: &Engine, binds: &Binds, left: Operand, right: Operand) -> bool {
        let Some(bound) = parse_const_i64(engine, binds, right) else {
            return false;
        };
        self.mask(engine, binds, left)
            .is_some_and(|mask| (0..bound).contains(&mask))
            || index_upper_bound(engine, binds, left).is_some_and(|ub| ub < bound)
    }

    fn own_floor(&self, engine: &Engine, binds: &Binds, var: u32) -> Option<Floor> {
        own_floor(engine, binds, var).or_else(|| {
            Some(Floor {
                var,
                lo: 0,
                alone: true,
                hi: Some(*self.masks.get(&var)?),
            })
        })
    }
}

/// The locals every value of which lies in `[0, MASK]`, each with the largest
/// such `MASK` ([`Bindings::local_mask`]).
fn masked_locals(engine: &Engine) -> hashmap::IndexMap<u32, i64> {
    let body = &*engine.body;
    let count = u32::try_from(engine.locals().len()).expect("a local count fits u32");
    let params = (0..count).filter(|&l| engine.is_param(l));
    let census = Bindings::of(body, params, engine.param_masks());
    let mut seen = MaskMemo::default();
    (0..count)
        .filter_map(|l| Some((l, census.local_mask(body, l, &mut seen)?)))
        .collect()
}

/// The floor `var`'s own value gives it: `let var = x & MASK` with `MASK >= 0`
/// lies in `[0, MASK]` wherever it is read.
fn own_floor(engine: &Engine, binds: &Binds, var: u32) -> Option<Floor> {
    let mask = bitand_mask(engine, binds, *binds.get(&var)?)?;
    (mask >= 0).then_some(Floor {
        var,
        lo: 0,
        alone: true,
        hi: Some(mask),
    })
}

/// Eliminates redundant bounds checks inside short-circuit `||` expressions
/// (structural): in `(var + k) >= bound || expr`, the right
/// operand only runs when `(var + k) < bound`, refuting every dominated check
/// `var + k >= bound` (identical offset; wrapping-add makes `j < k` unsound)
/// nested in it. Skipped when the right
/// operand modifies `var` / `bound` (the fact would no longer hold).
struct ShortCircuitEliminator<'a> {
    binds: &'a Binds,
}

impl ArenaOptVisitor for ShortCircuitEliminator<'_> {
    fn visit_expr(&mut self, engine: &mut Engine, e: ExprId, frames: &mut Frames) -> bool {
        let or_ids = match &engine.body.exprs[e].kind {
            ExprKind::Binary {
                left,
                op: NirBinaryOp::Or,
                right,
            } => Some((*left, *right)),
            _ => None,
        };
        if let Some((left, right)) = or_ids {
            let mut changed = match left.as_expr() {
                Some(le) => self.visit_expr(engine, le, frames),
                None => false,
            };
            if let Some((var, k, bound)) = parse_check(engine, self.binds, left)
                && let Some(re) = right.as_expr()
                && !node_modifies(engine, NodeRef::Expr(re), var, bound)
            {
                changed |= eliminate_checks_in_node(
                    engine,
                    NodeRef::Expr(re),
                    var,
                    k,
                    bound,
                    self.binds,
                    None,
                );
            }
            if let Some(re) = right.as_expr() {
                changed |= self.visit_expr(engine, re, frames);
            }
            return changed;
        }
        arena_opt_walk(self, engine, NodeRef::Expr(e), frames)
    }
}

fn index_upper_bound(engine: &Engine, binds: &Binds, op: Operand) -> Option<i64> {
    if let Some(c) = parse_const_i64(engine, binds, op) {
        return Some(c);
    }
    let Operand::Expr(e) = resolve(engine, binds, op) else {
        return None;
    };
    let ExprKind::If {
        condition,
        then_branch,
        else_branch: Some(else_branch),
    } = &engine.body.exprs[e].kind
    else {
        return None;
    };
    // The eliminated bounds check drops this inline clamp with its branch, so a
    // trapping (or effectful) arm would erase a trap the program takes: the
    // deletion predicate must be non-trapping, not just pure.
    if !is_pure_nontrapping_expr_typed(engine.body, e, Some(engine.type_table())) {
        return None;
    }
    let (condition, then_branch, else_branch) = (*condition, *then_branch, *else_branch);
    let Operand::Expr(ce) = resolve(engine, binds, condition) else {
        return None;
    };
    let ExprKind::Binary {
        left,
        op: cmp,
        right,
    } = &engine.body.exprs[ce].kind
    else {
        return None;
    };
    let (left, cmp, right) = (*left, *cmp, *right);
    let k = parse_const_i64(engine, binds, right)?;
    let then_const = parse_const_i64(engine, binds, engine.body.block_tail(then_branch)?)?;
    let else_tail = engine.body.block_tail(else_branch)?;
    if !operand_same(engine, binds, left, else_tail) {
        return None;
    }
    if let Operand::Expr(le) = resolve(engine, binds, left)
        && let ExprKind::Local { index, .. } = &engine.body.exprs[le].kind
    {
        let idx = *index;
        if engine.body.blocks[else_branch]
            .stmts
            .iter()
            .any(|&s| stmt_modifies(engine, s, idx, BoundKey::Local(idx)))
        {
            return None;
        }
    }
    let else_ub = match cmp {
        NirBinaryOp::Gt => k,
        NirBinaryOp::GtEq => k.checked_sub(1)?,
        _ => return None,
    };
    Some(then_const.max(else_ub))
}

pub(super) fn operand_same(engine: &Engine, binds: &Binds, a: Operand, b: Operand) -> bool {
    match (resolve(engine, binds, a), resolve(engine, binds, b)) {
        (Operand::Expr(ea), Operand::Expr(eb)) => {
            ea == eb
                || matches!(
                    (&engine.body.exprs[ea].kind, &engine.body.exprs[eb].kind),
                    (
                        ExprKind::Local { index: ia, .. },
                        ExprKind::Local { index: ib, .. },
                    ) if ia == ib
                )
        }
        (Operand::Value(va), Operand::Value(vb)) => engine.body.values.same(va, vb),
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// Redundant bounds-check elimination (forward, dominating panic-guards)
// ---------------------------------------------------------------------------

/// What [`rbce_walk`] holds proven at a point of the walk. A bound on a local
/// is on its unwrapped value, which is what lets a check at one offset speak
/// for another: `xs[i + 3]` passing puts `i` in `-3..len - 3`, and `xs[i]`
/// passing then leaves `i + 1` and `i + 2` in range with no check of their own.
#[derive(Clone, Copy)]
enum Fact {
    /// `key >= lo`: a local's floor, or a length's from an `if` condition.
    Floor {
        key: BoundKey,
        lo: i64,
    },
    /// `var <= hi`. A passed lower half `lo <= var + j` leaves it, since the
    /// sum it tested did not wrap.
    Max {
        var: u32,
        hi: i64,
    },
    /// `var + c < bound`, unwrapped. `var` is `None` for a constant index `c`.
    Ceil {
        var: Option<u32>,
        bound: BoundKey,
        c: i64,
    },
    /// `var + j < bound` held of the sum as it wrapped: it proves that same
    /// check again and nothing else.
    Exact {
        var: u32,
        j: i64,
        bound: BoundKey,
    },
    Site(Site),
}

/// A passed upper half `index < bound` that a later check on the same straight
/// path may move into, while nothing observable runs between them. Either
/// failing traps, and a contract asks only that a violation trap, not which
/// access reports it: `xs[i]; xs[i + 1]; xs[i + 2]` checks `i < len - 2` once.
#[derive(Clone, Copy)]
struct Site {
    /// The comparison: `index < bound`, or a bare check's `index >= bound`.
    cmp: ExprId,
    /// `None` for a constant index.
    var: Option<u32>,
    /// The index's offset from `var`, or the constant index.
    at: i64,
    /// The offset, or constant, the comparison now covers.
    reach: i64,
    bound: BoundKey,
    /// The `bound - d` a widening of a `var` index wrote into `cmp`.
    sub: Option<ExprId>,
}

/// The range of the integer type `ty`, when `i64` holds all of it.
fn int_range(engine: &Engine, ty: TypeId) -> Option<(i64, i64)> {
    let (min, max) = engine.type_table().primitive_head(ty)?.int_range()?;
    Some((i64::try_from(min).ok()?, i64::try_from(max).ok()?))
}

fn var_range(engine: &Engine, var: u32) -> Option<(i64, i64)> {
    int_range(engine, engine.locals()[var as usize].type_id)
}

/// The proven range of `var`'s value, inside its type's `range`. A ceiling
/// against a bound of `var`'s own type caps `var` under that type's most.
fn var_span(facts: &[Fact], var: u32, (tmin, tmax): (i64, i64)) -> (i64, i64) {
    let (mut lo, mut hi) = (tmin, tmax);
    for f in facts {
        match *f {
            Fact::Floor {
                key: BoundKey::Local(v),
                lo: l,
            } if v == var => lo = lo.max(l),
            Fact::Max { var: v, hi: h } if v == var => hi = hi.min(h),
            Fact::Ceil {
                var: Some(v),
                bound,
                c,
            } if v == var => {
                let most = match bound {
                    BoundKey::Const(b) => b,
                    BoundKey::Local(_) | BoundKey::Field(..) => tmax,
                };
                hi = hi.min(most.saturating_sub(c).saturating_sub(1));
            }
            Fact::Floor { .. }
            | Fact::Max { .. }
            | Fact::Ceil { .. }
            | Fact::Exact { .. }
            | Fact::Site(_) => {}
        }
    }
    (lo, hi)
}

/// The facts a conditional region starts from. A site stays behind: a check
/// that may not run cannot move into one that does.
fn branch_facts(facts: &[Fact]) -> Vec<Fact> {
    facts
        .iter()
        .copied()
        .filter(|f| !matches!(f, Fact::Site(_)))
        .collect()
}

/// The comparisons a check's condition is made of, each with its index on the
/// left and its bound on the right, as [`Site::cmp`] needs them.
fn check_comparisons(engine: &Engine, cond: Operand) -> Vec<ExprId> {
    let Operand::Expr(ce) = cond else {
        return Vec::new();
    };
    match engine.body.exprs[ce].kind {
        ExprKind::Binary {
            op: NirBinaryOp::GtEq,
            ..
        } => vec![ce],
        ExprKind::Unary {
            op: NirUnaryOp::Not,
            expr: Operand::Expr(inner),
        } => {
            let comparisons: Vec<ExprId> = if is_conjunction(engine, inner) {
                written_conjuncts(engine, cond)
                    .into_iter()
                    .filter_map(|slot| slot.operand.as_expr())
                    .collect()
            } else {
                vec![inner]
            };
            comparisons
                .into_iter()
                .filter(|&e| {
                    matches!(
                        engine.body.exprs[e].kind,
                        ExprKind::Binary {
                            op: NirBinaryOp::Lt,
                            ..
                        }
                    )
                })
                .collect()
        }
        _ => Vec::new(),
    }
}

/// Record a site for each upper half of the check `cond` just passed. A `var`
/// index needs its sum proven unwrapped, the `Ceil` [`learn_conjuncts`] leaves,
/// and a bound `bound - d` cannot wrap below: one [`is_non_negative`].
fn record_sites(engine: &mut Engine, binds: &Binds, cond: Operand, facts: &mut Vec<Fact>) {
    for cmp in check_comparisons(engine, cond) {
        let ExprKind::Binary { left, right, .. } = engine.body.exprs[cmp].kind else {
            unreachable!("a check comparison is binary");
        };
        let (Some(index), Some(bound)) = (
            parse_index(engine, binds, left),
            parse_bound(engine, binds, right),
        ) else {
            continue;
        };
        let (var, at) = match index {
            Index::Const(c) => (None, c),
            Index::Var(var, j) => {
                let unwrapped = facts.iter().any(|f| {
                    matches!(*f, Fact::Ceil { var: Some(v), bound: b, c }
                        if v == var && b == bound && c == j)
                });
                if !unwrapped || !is_non_negative(engine, binds, right) {
                    continue;
                }
                (Some(var), j)
            }
        };
        facts.push(Fact::Site(Site {
            cmp,
            var,
            at,
            reach: at,
            bound,
            sub: None,
        }));
    }
}

/// Move the later upper half `index < bound` into a site that reaches less far,
/// leaving the fact that proves it. `false` when no site covers it.
fn widen_site(engine: &mut Engine, facts: &mut Vec<Fact>, index: Index, bound: BoundKey) -> bool {
    let (var, k) = match index {
        Index::Var(var, k) => (Some(var), k),
        Index::Const(c) => (None, c),
    };
    let Some(slot) = facts.iter().position(
        |f| matches!(*f, Fact::Site(s) if s.var == var && s.bound == bound && s.reach < k),
    ) else {
        return false;
    };
    let Fact::Site(mut site) = facts[slot] else {
        unreachable!("found above");
    };
    let ExprKind::Binary { left, op, right } = engine.body.exprs[site.cmp].kind else {
        unreachable!("a site's comparison is binary");
    };
    let int =
        |engine: &mut Engine, ty, c: i64| engine.const_operand(ValueKind::Int(c as u64, ty), ty);
    if var.is_none() {
        // A constant index cannot wrap: it simply becomes the later one.
        let ty = engine.body.operand_type(left);
        let left = int(engine, ty, k);
        engine.replace_expr_kind(site.cmp, ExprKind::Binary { left, op, right });
    } else {
        let bound_op = match site.sub {
            Some(sub) => {
                let ExprKind::Binary { left: bound_op, .. } = engine.body.exprs[sub].kind else {
                    unreachable!("a site's `bound - d` is binary");
                };
                bound_op
            }
            None => right,
        };
        let ty = engine.body.operand_type(bound_op);
        // `bound >= 0` ([`record_sites`]), so `bound - d` stays in the type for
        // a `d` the type holds.
        let d = k - site.at;
        if int_range(engine, ty).is_none_or(|(_, tmax)| d > tmax) {
            return false;
        }
        let d = int(engine, ty, d);
        let difference = ExprKind::Binary {
            left: bound_op,
            op: NirBinaryOp::Sub,
            right: d,
        };
        if let Some(sub) = site.sub {
            engine.replace_expr_kind(sub, difference);
        } else {
            let span = engine.body.exprs[site.cmp].span;
            let sub = engine.alloc_expr(difference, ty, span);
            let right = Operand::Expr(sub);
            engine.replace_expr_kind(site.cmp, ExprKind::Binary { left, op, right });
            site.sub = Some(sub);
        }
    }
    site.reach = k;
    facts[slot] = Fact::Site(site);
    facts.push(Fact::Ceil { var, bound, c: k });
    true
}

/// Whether running `node` does nothing a trap would hide: no call that may
/// report, print or exit, and no loop, which might not end. A trap it holds
/// reports nothing but a failed contract. A check moved across it traps only
/// where the program would have trapped anyway.
fn is_quiet(engine: &Engine, node: NodeRef) -> bool {
    subtree_quiet(engine.body, node, |id| engine.is_quiet_callee(id))
}

/// Whether `var + j` cannot wrap for any `var` in `span`.
fn offset_in_range((lo, hi): (i64, i64), j: i64, (tmin, tmax): (i64, i64)) -> bool {
    lo.checked_add(j).is_some_and(|l| l >= tmin) && hi.checked_add(j).is_some_and(|h| h <= tmax)
}

/// A check's index: a local plus an offset, or a constant.
#[derive(Clone, Copy)]
enum Index {
    Var(u32, i64),
    Const(i64),
}

fn parse_index(engine: &Engine, binds: &Binds, op: Operand) -> Option<Index> {
    if let Some(c) = parse_const_i64(engine, binds, op) {
        return Some(Index::Const(c));
    }
    parse_var_offset(engine, binds, op).map(|(var, j)| Index::Var(var, j))
}

/// Whether `facts` prove one conjunct of a check.
fn conjunct_proven(engine: &Engine, binds: &Binds, facts: &[Fact], part: Conjunct) -> bool {
    match part {
        Conjunct::AtLeast(var, 0, lo) => {
            floor_of(facts, BoundKey::Local(var)).is_some_and(|have| have >= lo)
        }
        Conjunct::AtLeast(var, j, lo) => var_range(engine, var).is_some_and(|range| {
            let span = var_span(facts, var, range);
            offset_in_range(span, j, range) && span.0 + j >= lo
        }),
        Conjunct::Lt(left, right) => {
            let (Some(index), Some(bound)) = (
                parse_index(engine, binds, left),
                parse_bound(engine, binds, right),
            ) else {
                return false;
            };
            match index {
                Index::Const(c) => {
                    floor_of(facts, bound).is_some_and(|lo| lo > c)
                        || facts.iter().any(|f| {
                            matches!(*f, Fact::Ceil { var: None, bound: b, c: have }
                                if b == bound && have >= c)
                        })
                }
                Index::Var(var, j) => {
                    let exact = facts.iter().any(|f| {
                        matches!(*f, Fact::Exact { var: v, j: k, bound: b }
                            if v == var && k == j && b == bound)
                    });
                    exact
                        || var_range(engine, var).is_some_and(|range| {
                            let span = var_span(facts, var, range);
                            offset_in_range(span, j, range)
                                && (facts.iter().any(|f| {
                                    matches!(*f, Fact::Ceil { var: Some(v), bound: b, c }
                                        if v == var && b == bound && c >= j)
                                }) || matches!(bound, BoundKey::Const(b) if span.1 + j < b))
                        })
                }
            }
        }
    }
}

/// The facts a passed check leaves, its lower halves first: a floor rules out
/// the wrap an upper half's ceiling must not rest on.
fn learn_conjuncts(engine: &Engine, binds: &Binds, facts: &mut Vec<Fact>, parts: &[Conjunct]) {
    let (lowers, uppers): (Vec<Conjunct>, Vec<Conjunct>) = parts
        .iter()
        .partition(|p| matches!(p, Conjunct::AtLeast(..)));
    for part in lowers {
        let Conjunct::AtLeast(var, j, lo) = part else {
            unreachable!("partitioned above");
        };
        // Saturating weakens the floor, which stays true.
        let floor = Fact::Floor {
            key: BoundKey::Local(var),
            lo: lo.saturating_sub(j),
        };
        if j == 0 {
            facts.push(floor);
            continue;
        }
        let Some((tmin, tmax)) = var_range(engine, var) else {
            continue;
        };
        if offset_in_range(var_span(facts, var, (tmin, tmax)), j, (tmin, tmax)) {
            facts.push(floor);
        } else if j > 0 && lo >= tmin + j {
            // A sum past `tmax` wraps to at most `tmin + j - 1`, which fails
            // `lo <= var + j`: this one passed unwrapped.
            facts.push(floor);
            facts.push(Fact::Max { var, hi: tmax - j });
        }
    }
    for part in uppers {
        let Conjunct::Lt(left, right) = part else {
            unreachable!("partitioned above");
        };
        let (Some(index), Some(bound)) = (
            parse_index(engine, binds, left),
            parse_bound(engine, binds, right),
        ) else {
            continue;
        };
        match index {
            Index::Const(c) => facts.push(Fact::Ceil {
                var: None,
                bound,
                c,
            }),
            Index::Var(var, j) => {
                facts.push(Fact::Exact { var, j, bound });
                if let Some(range) = var_range(engine, var)
                    && offset_in_range(var_span(facts, var, range), j, range)
                {
                    facts.push(Fact::Ceil {
                        var: Some(var),
                        bound,
                        c: j,
                    });
                }
            }
        }
    }
}

/// The greatest proven floor under `key`.
fn floor_of(facts: &[Fact], key: BoundKey) -> Option<i64> {
    facts
        .iter()
        .filter_map(|f| match *f {
            Fact::Floor { key: k, lo } if k == key => Some(lo),
            _ => None,
        })
        .max()
}

/// Drop every fact whose `var` / `bound` root `node` may modify (conservative:
/// a false "modifies" only keeps a fact, never invents one).
fn invalidate(engine: &Engine, node: NodeRef, facts: &mut Vec<Fact>, summaries: &mut Summaries) {
    let summary = summaries.of(engine, node);
    // Most nodes write nothing, and then only a trap can cost a fact: a site
    // the code past it no longer stands behind.
    if summary.writes_nothing() {
        if !summary.quiet {
            facts.retain(|f| !matches!(f, Fact::Site(_)));
        }
        return;
    }
    let kept = |key: BoundKey| !summary.modifies_bound(engine, key);
    let quiet = !facts.iter().any(|f| matches!(f, Fact::Site(_))) || summary.quiet;
    facts.retain(|f| match *f {
        Fact::Site(Site { var, bound, .. }) => {
            quiet && var.is_none_or(|v| kept(BoundKey::Local(v))) && kept(bound)
        }
        Fact::Ceil { var, bound, .. } => {
            var.is_none_or(|v| kept(BoundKey::Local(v))) && kept(bound)
        }
        Fact::Floor { key, .. } => kept(key),
        Fact::Max { var, .. } => kept(BoundKey::Local(var)),
        Fact::Exact { var, bound, .. } => kept(BoundKey::Local(var)) && kept(bound),
    });
}

/// The floors an `if` condition proves inside its `then` branch: each conjunct
/// that bounds a local or a length from below by a constant.
fn condition_floors(engine: &Engine, binds: &Binds, cond: Operand) -> Vec<Fact> {
    let mut parts = Vec::new();
    collect_and_operands(engine, binds, cond, &mut parts);
    parts
        .into_iter()
        .filter_map(|p| comparison_floor(engine, binds, p))
        .map(|(key, lo)| Fact::Floor { key, lo })
        .collect()
}

/// `x > c`, `x >= c`, `c < x` or `c <= x` as the floor `(x, lo)` it puts
/// under `x`.
fn comparison_floor(engine: &Engine, binds: &Binds, op: Operand) -> Option<(BoundKey, i64)> {
    let (left, kind, right) = binary_parts(engine.body, resolve_through_opaque(engine, binds, op))?;
    let (x, c, strict) = match kind {
        NirBinaryOp::Gt | NirBinaryOp::GtEq => (left, right, kind == NirBinaryOp::Gt),
        NirBinaryOp::Lt | NirBinaryOp::LtEq => (right, left, kind == NirBinaryOp::Lt),
        _ => return None,
    };
    let c = parse_const_i64(engine, binds, c)?;
    let lo = if strict { c.checked_add(1)? } else { c };
    Some((parse_bound(engine, binds, x)?, lo))
}

/// The `(minuend, k)` of a `<expr> - k` (skeleton or promoted), if any.
fn sub_const(engine: &Engine, binds: &Binds, op: Operand) -> Option<(Operand, i64)> {
    let (minuend, NirBinaryOp::Sub, subtrahend) =
        binary_parts(engine.body, resolve(engine, binds, op))?
    else {
        return None;
    };
    parse_const_i64(engine, binds, subtrahend).map(|k| (minuend, k))
}

/// The facts a `let idx = <seq>.len() - k` (k >= 1) proves, as in the
/// `arr.last()` idiom: `idx + k - 1 < len`, and `idx >= lo - k` where `len >= lo`
/// is proven, `0` being always.
fn push_len_minus_facts(engine: &mut Engine, binds: &Binds, node: NodeRef, facts: &mut Vec<Fact>) {
    let Some((idx, k, bound)) = len_minus_fact(engine, binds, node) else {
        return;
    };
    let lo = floor_of(facts, bound).unwrap_or(0).max(0);
    facts.push(Fact::Floor {
        key: BoundKey::Local(idx),
        lo: lo - k,
    });
    facts.push(Fact::Ceil {
        var: Some(idx),
        bound,
        c: k - 1,
    });
}

/// The `(idx, k, len)` of a `let idx = <seq>.len() - k` with `k >= 1`. A length
/// is in `0..2^31`, so the difference does not wrap.
fn len_minus_fact(
    engine: &mut Engine,
    binds: &Binds,
    node: NodeRef,
) -> Option<(u32, i64, BoundKey)> {
    let NodeRef::Stmt(s) = node else {
        return None;
    };
    let StmtKind::Let {
        local_index,
        value: Some(value),
        ..
    } = &engine.body.stmts[s].kind
    else {
        return None;
    };
    let (local_index, value) = (*local_index, *value);
    let (minuend, k) = sub_const(engine, binds, value)?;
    if !(1..=i64::from(i32::MAX)).contains(&k) {
        return None;
    }
    let bound = parse_bound(engine, binds, minuend)?;
    is_length_valued(engine, binds, minuend).then_some((local_index, k, bound))
}

/// The constant a `+ 1` counting loop's variable enters at, when the enclosing
/// block leaves it a constant and the body's only write is `var = var + 1`.
///
/// This is a floor on `var` at every check **only once the caller has ruled out
/// the wrap**: Wado add wraps, so `var + 1` at the top of the range restarts at
/// the bottom. A `<` guard rules it out on its own (`var < B` leaves a step of
/// headroom); a `<=` guard needs the versioning residual to bound `H` below the
/// check bound. A step of two or more has no such headroom and is refused.
pub(super) fn induction_entry(
    engine: &Engine,
    binds: &Binds,
    parent: BlockId,
    loop_stmt: StmtId,
    loop_body: BlockId,
    var: u32,
) -> Option<i64> {
    let entry = sole_unconditional_write(engine, parent, var, Some(loop_stmt))?;
    let step = induction_step(engine, binds, loop_body, var)?;
    matches!(step, InductionStep::Const(1))
        .then(|| parse_const_i64(engine, binds, entry))
        .flatten()
}

/// A floor on what a `+ 1` counting loop's variable enters at: the constant
/// [`induction_entry`] reads, or `counter + k` for `k` of 0 or 1 and a read of
/// `counter` an enclosing loop's guard bounds ([`guarded_read_floor`]). The
/// guard leaves the read below its bound, so the `+ 1` cannot wrap. The caller rules out the
/// wrap of the loop's own steps, as for [`induction_entry`].
fn induction_floor(
    engine: &Engine,
    binds: &Binds,
    parent: BlockId,
    loop_stmt: StmtId,
    loop_body: BlockId,
    var: u32,
) -> Option<i64> {
    if let Some(entry) = induction_entry(engine, binds, parent, loop_stmt, loop_body, var) {
        return Some(entry);
    }
    let entry = sole_unconditional_write(engine, parent, var, Some(loop_stmt))?;
    let Some(InductionStep::Const(1)) = induction_step(engine, binds, loop_body, var) else {
        return None;
    };
    let (lo, k) = guarded_copy_offset(engine, binds, entry, None, 0)?;
    (0..=1).contains(&k).then_some(lo + k)
}

/// The value an immutable `let local` binds, which it holds wherever it is read.
fn immutable_let_value(engine: &Engine, local: u32) -> Option<Operand> {
    match engine.body.stmts[sole_let(engine, local)?].kind {
        StmtKind::Let {
            is_mut: false,
            value,
            ..
        } => value,
        _ => None,
    }
}

/// `op`, read at the statement `at`, as `counter + k` with the floor of a
/// [`guarded_read_floor`] read of `counter`, through immutable `let`s, each of
/// whose values is read where it binds.
fn guarded_copy_offset(
    engine: &Engine,
    binds: &Binds,
    op: Operand,
    at: Option<StmtId>,
    depth: u32,
) -> Option<(i64, i64)> {
    if depth >= VAR_OFFSET_MAX_DEPTH {
        return None;
    }
    if let Some(local) = operand_local(engine.body, op) {
        if let Some(lo) = at.and_then(|at| guarded_read_floor(engine, binds, local, at)) {
            return Some((lo, 0));
        }
        let value = binds
            .get(&local)
            .copied()
            .or_else(|| immutable_let_value(engine, local))?;
        return guarded_copy_offset(engine, binds, value, sole_let(engine, local), depth + 1);
    }
    let Operand::Expr(e) = resolve(engine, binds, op) else {
        return None;
    };
    let ExprKind::Binary {
        left,
        op: NirBinaryOp::Add,
        right,
    } = engine.body.exprs[e].kind
    else {
        return None;
    };
    let c = parse_const_i64(engine, binds, right)?;
    let (lo, k) = guarded_copy_offset(engine, binds, left, at, depth + 1)?;
    Some((lo, k.checked_add(c)?))
}

/// The floor of `var` read at `at`, a statement in the head of a loop guarded
/// by `var < bound`, ahead of any write to `var` there, where `var` counts up
/// by one from a constant: that constant. The guard leaves the read below
/// `bound`, so adding 1 to it cannot wrap.
fn guarded_read_floor(engine: &Engine, binds: &Binds, var: u32, at: StmtId) -> Option<i64> {
    let Some(NodeRef::Block(head)) = engine.parent_of(NodeRef::Stmt(at)) else {
        return None;
    };
    let mut up = NodeRef::Block(head);
    let (loop_stmt, loop_body) = loop {
        up = engine.parent_of(up)?;
        if let NodeRef::Stmt(s) = up
            && let StmtKind::Loop { body } = engine.body.stmts[s].kind
        {
            break (s, body);
        }
    };
    if guard_block(engine, loop_body) != head
        || modified_outside_guard_block(engine, loop_body, head, var)
    {
        return None;
    }
    let (guard_idx, gcond) = parse_break_guard_head(engine, head)?;
    let (gvar, 0, _, NirBinaryOp::Lt) = break_guard_cmp(engine, binds, gcond)? else {
        return None;
    };
    let at_idx = position_before_write(engine, head, at, var)?;
    if gvar != var || at_idx < guard_idx {
        return None;
    }
    let Some(NodeRef::Block(parent)) = engine.parent_of(NodeRef::Stmt(loop_stmt)) else {
        return None;
    };
    induction_entry(engine, binds, parent, loop_stmt, head, var)
}

/// How far `var` advances each iteration: a constant, or a local the caller
/// must still prove loop-invariant.
pub(super) enum InductionStep {
    Const(i64),
    Local(u32),
}

/// The step of a counting loop whose body's only write to `var` is
/// `var = var + <constant or local>`.
pub(super) fn induction_step(
    engine: &Engine,
    binds: &Binds,
    loop_body: BlockId,
    var: u32,
) -> Option<InductionStep> {
    let step = sole_unconditional_write(engine, loop_body, var, None)?;
    if let Some((mut v, mut k)) = parse_var_offset(engine, binds, step) {
        // An immutable `let` ahead of the write holds what it read of `var`
        // then, as the step does: `let next = current + 1; var = next`.
        for _ in 0..VAR_OFFSET_MAX_DEPTH {
            if v == var || is_snapshot_before_write(engine, loop_body, v, var) {
                return Some(InductionStep::Const(k));
            }
            let value = immutable_let_value(engine, v)
                .filter(|_| is_let_before_write(engine, loop_body, v, var))?;
            let (inner, offset) = parse_var_offset(engine, binds, value)?;
            v = inner;
            k = k.checked_add(offset)?;
        }
        return None;
    }
    let Operand::Expr(e) = resolve(engine, binds, step) else {
        return None;
    };
    let ExprKind::Binary {
        left,
        op: NirBinaryOp::Add,
        right,
    } = &engine.body.exprs[e].kind
    else {
        return None;
    };
    if parse_var_offset(engine, binds, *left) != Some((var, 0)) {
        return None;
    }
    let rhs = peel_capture_block(engine, binds, *right);
    operand_local(engine.body, rhs).map(InductionStep::Local)
}

/// Whether `copy` holds `var`'s value where `block` first writes `var`: its
/// one write before then is `let copy = var`. A range loop steps its counter
/// from such a copy, which the copy bindings cannot see through once the copy
/// is read again past the step.
fn is_snapshot_before_write(engine: &Engine, block: BlockId, copy: u32, var: u32) -> bool {
    sole_unconditional_write(engine, block, copy, first_write(engine, block, var))
        .is_some_and(|value| operand_local(engine.body, value) == Some(var))
}

/// The counter `var` snapshots in `head`: `let var = counter` ahead of the
/// first write to `counter`, as a read of the counter reused for the loop's
/// guard binds.
fn snapshot_source(engine: &Engine, head: BlockId, var: u32) -> Option<u32> {
    let counter = operand_local(engine.body, immutable_let_value(engine, var)?)?;
    is_snapshot_before_write(engine, head, var, counter).then_some(counter)
}

/// The first of `block`'s statements that writes `var`.
fn first_write(engine: &Engine, block: BlockId, var: u32) -> Option<StmtId> {
    engine.body.blocks[block]
        .stmts
        .iter()
        .copied()
        .find(|&s| write_count(engine, s, var) > 0)
}

/// Whether `local`'s `let` is one of `block`'s statements ahead of its first
/// write to `var`.
fn is_let_before_write(engine: &Engine, block: BlockId, local: u32, var: u32) -> bool {
    sole_let(engine, local)
        .and_then(|def| position_before_write(engine, block, def, var))
        .is_some()
}

/// The `let` binding `local`, when no other binds it: a value read off the
/// first of several may not be the one a read sees.
fn sole_let(engine: &Engine, local: u32) -> Option<StmtId> {
    if engine.local_bindings(local) == 1 {
        engine.local_def(local)
    } else {
        None
    }
}

/// Where `stmt` stands among `block`'s statements, when it is one of them ahead
/// of the first that writes `var`.
fn position_before_write(engine: &Engine, block: BlockId, stmt: StmtId, var: u32) -> Option<usize> {
    let stmts = &engine.body.blocks[block].stmts;
    let position = |s| stmts.iter().position(|&t| t == s);
    let at = position(stmt)?;
    first_write(engine, block, var)
        .and_then(position)
        .is_none_or(|write| at < write)
        .then_some(at)
}

/// The operand `block` writes to `var` when exactly one of its own statements
/// is that write. `stop` ends the scan at a statement, for a caller that means
/// "before this one".
///
/// A write nested inside an `if` runs on some paths, and a second write runs
/// again; either way the operand is not what `var` holds, so both refuse.
fn sole_unconditional_write(
    engine: &Engine,
    block: BlockId,
    var: u32,
    stop: Option<StmtId>,
) -> Option<Operand> {
    let mut written = None;
    for &s in &engine.body.blocks[block].stmts {
        if Some(s) == stop {
            break;
        }
        match write_count(engine, s, var) {
            // `node_modifies` recognises a channel `write_count` has no node
            // for — an auto-`&mut` receiver — and a change it cannot place is
            // still a change.
            0 if node_modifies(engine, NodeRef::Stmt(s), var, BoundKey::Const(0)) => return None,
            0 => {}
            1 if written.is_none() => written = Some(stmt_written_value(engine, s, var)?),
            _ => return None,
        }
    }
    written
}

/// How many times `s` writes `var`, counting a `let`, an assignment, a `&mut`
/// escape, and a destructuring bind alike. `arena_query::local_written_by` is
/// what the module means by a write; a binding statement is the form it has no
/// expression node for.
fn write_count(engine: &Engine, s: StmtId, var: u32) -> usize {
    let mut writes = 0;
    engine.body.for_each_node_under(NodeRef::Stmt(s), |n| {
        let binds_var = match n {
            NodeRef::Stmt(i) => match &engine.body.stmts[i].kind {
                StmtKind::Let { local_index, .. } => *local_index == var,
                // The pattern could name `var`; reading it is `subtree_redefines`'
                // job, and counting it as a write is the same refusal.
                StmtKind::LetDestructure { .. } => true,
                _ => false,
            },
            _ => local_written_by(engine.body, n) == Some(var),
        };
        writes += usize::from(binds_var);
    });
    writes
}

/// The operand a statement writes to `var` at its own level: a `let`, or a
/// statement that is nothing but the assignment. Anything deeper belongs to
/// something nested, which is never unconditional.
fn stmt_written_value(engine: &Engine, s: StmtId, var: u32) -> Option<Operand> {
    match &engine.body.stmts[s].kind {
        StmtKind::Let {
            local_index, value, ..
        } if *local_index == var => *value,
        StmtKind::Expr(op) => match &engine.body.exprs[op.as_expr()?].kind {
            ExprKind::Assign { target, value } => matches!(
                &engine.body.exprs[*target].kind,
                ExprKind::Local { index, .. } if *index == var
            )
            .then_some(*value),
            _ => None,
        },
        _ => None,
    }
}

/// A panic-guard `if <check> { panic }` (no else, `then` a panic block): the
/// implicit bounds check every `arr[i]` lowers to. Returns its check condition.
pub(super) fn panic_guard_check(engine: &Engine, node: NodeRef) -> Option<Operand> {
    let (cond, then_b, None) = if_parts(engine, node)? else {
        return None;
    };
    is_panic_block(engine, then_b).then_some(cond)
}

/// The `if`'s `(condition, then, else)` when `node` is a `StmtKind::If` /
/// `ExprKind::If` — the two share a shape but different field names.
pub(super) fn if_parts(
    view: &impl BodyView,
    node: NodeRef,
) -> Option<(Operand, BlockId, Option<BlockId>)> {
    let body = view.body();
    match node {
        NodeRef::Stmt(s) => match &body.stmts[s].kind {
            StmtKind::If {
                condition,
                then_block,
                else_block,
            } => Some((*condition, *then_block, *else_block)),
            _ => None,
        },
        NodeRef::Expr(e) => match &body.exprs[e].kind {
            ExprKind::If {
                condition,
                then_branch,
                else_branch,
            } => Some((*condition, *then_branch, *else_branch)),
            _ => None,
        },
        _ => None,
    }
}

/// The short-circuit `&&` / `||` operands of `node`, if any: the left runs
/// unconditionally, the right only conditionally.
fn short_circuit_parts(engine: &Engine, node: NodeRef) -> Option<(Operand, Operand)> {
    let NodeRef::Expr(e) = node else { return None };
    match &engine.body.exprs[e].kind {
        ExprKind::Binary {
            left,
            op: NirBinaryOp::And | NirBinaryOp::Or,
            right,
        } => Some((*left, *right)),
        _ => None,
    }
}

/// Forward redundant-bounds-check elimination: walk `node` in execution order,
/// harvesting proven `var + off < bound` facts and floors from panic-guard checks
/// at unconditionally-executed positions, and floors from an `if` condition into
/// its `then` branch, and driving to `false` any later check they refute. Facts thread by `&mut` through straight-line positions, by clone into
/// conditional ones, and afresh into loop bodies; [`invalidate`] drops stale ones.
fn rbce_walk(
    engine: &mut Engine,
    node: NodeRef,
    facts: &mut Vec<Fact>,
    binds: &Binds,
    frames: &mut Frames,
    summaries: &mut Summaries,
) -> bool {
    if let Some(cond) = panic_guard_check(engine, node) {
        // A check passed proves every conjunct of it. One whose conjuncts are
        // all proven already is dead, and a proven one drops out of the rest.
        if let Some(parts) = check_conjuncts(engine, binds, cond) {
            // Only a check whose failure reports nothing but a failed contract
            // moves into another, or takes one in.
            let movable = if_parts(engine, node)
                .is_some_and(|(_, then_b, _)| is_quiet(engine, NodeRef::Block(then_b)));
            let mut widened = false;
            if movable {
                for &part in &parts {
                    if let Conjunct::Lt(left, right) = part
                        && !conjunct_proven(engine, binds, facts, part)
                        && let (Some(index), Some(bound)) = (
                            parse_index(engine, binds, left),
                            parse_bound(engine, binds, right),
                        )
                    {
                        widened |= widen_site(engine, facts, index, bound);
                    }
                }
            }
            // A widening's ceiling also caps `var`, which can prove a lower half.
            if parts
                .iter()
                .all(|&p| conjunct_proven(engine, binds, facts, p))
            {
                eliminate_condition(engine, node, cond);
                return true;
            }
            // One per check, as in `refute_panic_checks`: dropping one reshapes
            // the `&` tree the other slots name.
            let changed = written_conjuncts(engine, cond)
                .into_iter()
                .find(|slot| {
                    classify_conjunct(engine, binds, slot.operand)
                        .is_some_and(|p| conjunct_proven(engine, binds, facts, p))
                })
                .is_some_and(|slot| slot.drop_from_check(engine));
            learn_conjuncts(engine, binds, facts, &parts);
            if movable {
                record_sites(engine, binds, cond, facts);
            }
            return changed || widened;
        }
        if let Some(ce) = cond.as_expr() {
            return rbce_walk(engine, NodeRef::Expr(ce), facts, binds, frames, summaries);
        }
        return false;
    }

    if let Some((cond, then_b, else_b)) = if_parts(engine, node) {
        let mut changed = false;
        if let Some(ce) = cond.as_expr() {
            changed |= rbce_walk(engine, NodeRef::Expr(ce), facts, binds, frames, summaries);
            invalidate(engine, NodeRef::Expr(ce), facts, summaries);
        }
        let mut floors = condition_floors(engine, binds, cond);
        if let Some(ce) = cond.as_expr() {
            invalidate(engine, NodeRef::Expr(ce), &mut floors, summaries);
        }
        let mut ft = branch_facts(facts);
        ft.extend(floors);
        changed |= rbce_walk(
            engine,
            NodeRef::Block(then_b),
            &mut ft,
            binds,
            frames,
            summaries,
        );
        if let Some(eb) = else_b {
            let mut fe = branch_facts(facts);
            changed |= rbce_walk(
                engine,
                NodeRef::Block(eb),
                &mut fe,
                binds,
                frames,
                summaries,
            );
            invalidate(engine, NodeRef::Block(eb), facts, summaries);
        }
        invalidate(engine, NodeRef::Block(then_b), facts, summaries);
        return changed;
    }

    if let Some((left, right)) = short_circuit_parts(engine, node) {
        let mut changed = false;
        if let Some(le) = left.as_expr() {
            changed |= rbce_walk(engine, NodeRef::Expr(le), facts, binds, frames, summaries);
            invalidate(engine, NodeRef::Expr(le), facts, summaries);
        }
        if let Some(re) = right.as_expr() {
            let mut fr = branch_facts(facts);
            changed |= rbce_walk(engine, NodeRef::Expr(re), &mut fr, binds, frames, summaries);
            invalidate(engine, NodeRef::Expr(re), facts, summaries);
        }
        return changed;
    }

    // A block something breaks to is a fresh region: the break skips the rest of
    // it, so a fact proven inside need not hold where the block's value lands.
    // A block nothing breaks to runs straight through, and its facts flow like
    // any other statement sequence — which is what the grouping blocks every
    // index expression expands into depend on.
    let fresh_region = match node {
        NodeRef::Stmt(s) => match &engine.body.stmts[s].kind {
            StmtKind::Loop { .. } => true,
            StmtKind::LabeledBlock { block, label, .. } => {
                engine.body.breaks_to(NodeRef::Block(*block), label)
            }
            _ => false,
        },
        NodeRef::Expr(e) => match &engine.body.exprs[e].kind {
            ExprKind::LabeledBlock { block, label, .. } => {
                engine.body.breaks_to(NodeRef::Block(*block), label)
            }
            _ => false,
        },
        _ => false,
    };
    if fresh_region {
        let mut inner: Vec<Fact> = Vec::new();
        let mut changed = false;
        let base = frames.len();
        engine.body.for_each_child(node, |c| frames.push(c));
        for i in base..frames.len() {
            let c = frames[i];
            changed |= rbce_walk(engine, c, &mut inner, binds, frames, summaries);
        }
        frames.truncate(base);
        invalidate(engine, node, facts, summaries);
        return changed;
    }

    // Scrutinee runs unconditionally, arms conditionally. Identify the scrutinee
    // by the node's fields, not positionally: a scrutinee promoted to
    // `Operand::Value` yields no child, so a positional guess would misread an
    // arm's guard/body as unconditional and leak its facts.
    let scrutinee = match node {
        NodeRef::Expr(e) => match &engine.body.exprs[e].kind {
            ExprKind::Match { expr, .. } => Some(*expr),
            ExprKind::Switch { scrutinee, .. } => Some(*scrutinee),
            _ => None,
        },
        _ => None,
    };
    if let Some(scrutinee) = scrutinee {
        let scrut_child = scrutinee.as_expr().map(NodeRef::Expr);
        let mut changed = false;
        let base = frames.len();
        engine.body.for_each_child(node, |c| frames.push(c));
        for i in base..frames.len() {
            let c = frames[i];
            if Some(c) == scrut_child {
                changed |= rbce_walk(engine, c, facts, binds, frames, summaries);
                invalidate(engine, c, facts, summaries);
            } else {
                let mut arm = branch_facts(facts);
                changed |= rbce_walk(engine, c, &mut arm, binds, frames, summaries);
            }
        }
        frames.truncate(base);
        invalidate(engine, node, facts, summaries);
        return changed;
    }

    // Every child runs unconditionally in order; a `let idx = arr.len() - k`
    // harvests `idx < arr.len()` for the checks that follow it.
    let mut changed = false;
    let base = frames.len();
    engine.body.for_each_child(node, |c| frames.push(c));
    for i in base..frames.len() {
        let c = frames[i];
        changed |= rbce_walk(engine, c, facts, binds, frames, summaries);
        invalidate(engine, c, facts, summaries);
        push_len_minus_facts(engine, binds, c, facts);
    }
    frames.truncate(base);
    changed
}

// ---------------------------------------------------------------------------
// Arena opt-visitor
// ---------------------------------------------------------------------------

/// Child ids of the levels a depth-first mutating walk currently has open. One
/// buffer per walk, not per node: a level appends at the tail and truncates
/// back, so the peak is the deepest path, not the tree.
type Frames = Vec<NodeRef>;

/// A mutating arena walk that returns `true` when any node changed. The default
/// `visit_*` delegate to [`arena_opt_walk`], which recurses into every
/// id-bearing child; the eliminators override the nodes they rewrite.
trait ArenaOptVisitor {
    fn visit_stmt(&mut self, engine: &mut Engine, s: StmtId, frames: &mut Frames) -> bool
    where
        Self: Sized,
    {
        arena_opt_walk(self, engine, NodeRef::Stmt(s), frames)
    }
    fn visit_expr(&mut self, engine: &mut Engine, e: ExprId, frames: &mut Frames) -> bool
    where
        Self: Sized,
    {
        arena_opt_walk(self, engine, NodeRef::Expr(e), frames)
    }
    fn visit_block(&mut self, engine: &mut Engine, b: BlockId, frames: &mut Frames) -> bool
    where
        Self: Sized,
    {
        arena_opt_walk(self, engine, NodeRef::Block(b), frames)
    }
    fn visit_pattern(&mut self, engine: &mut Engine, p: PatId, frames: &mut Frames) -> bool
    where
        Self: Sized,
    {
        arena_opt_walk(self, engine, NodeRef::Pat(p), frames)
    }
}

/// Recurse into every id-bearing child of `node`, dispatching by category, and
/// OR the per-child change flags. The eliminators here only rewrite condition
/// kinds in place (never add/remove nodes), so the child snapshot stays valid
/// through the walk.
///
/// The snapshot is needed because `v` mutates the body the callback borrows.
/// `frames` is one buffer for the whole walk: each level appends its children
/// at the tail, indexes them out by value, and truncates back on the way out.
fn arena_opt_walk<V: ArenaOptVisitor>(
    v: &mut V,
    engine: &mut Engine,
    node: NodeRef,
    frames: &mut Frames,
) -> bool {
    let base = frames.len();
    engine.body.for_each_child(node, |c| frames.push(c));
    let mut changed = false;
    for i in base..frames.len() {
        let c = frames[i];
        changed |= match c {
            NodeRef::Stmt(s) => v.visit_stmt(engine, s, frames),
            NodeRef::Expr(e) => v.visit_expr(engine, e, frames),
            NodeRef::Block(b) => v.visit_block(engine, b, frames),
            NodeRef::Pat(p) => v.visit_pattern(engine, p, frames),
        };
    }
    frames.truncate(base);
    changed
}
