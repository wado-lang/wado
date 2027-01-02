//! Load reuse: a field read whose value an earlier point already holds reads
//! that instead. The holder is a `let` of the same value, the value an earlier
//! assignment stored to the field, or an earlier read of it, which a `let` then
//! pins ahead of its statement. A scratch walk says which expressions see one
//! value; the structured tree says which holder dominates the read.
//!
//! A repeated array element read takes the `let` bound to an earlier read of
//! the same array at the same index, where nothing between may write an array
//! element. The read may trap, so a first read is never pinned ahead of its
//! statement.
//!
//! An array lent to a call through its field is a read of that field where
//! [`LentArrays`] says so.
//!
//! An assignment that stores the value its field already holds is not made;
//! its value is still computed. The same walk says what the field holds, so
//! this needs no proof that nothing reads the field in between, which the
//! overwritten-store rule (`nir/overwritten_stores`) does.
//!
//! A value is not kept live across a call in a cold region: the register it
//! takes is saved on every entry to the function, which the rare call does not
//! repay. See `.claude/skills/wado-performance/trade-offs.md`.

use cranelift_entity::EntityRef;

use crate::hashmap::{IndexMap, IndexSet};
use crate::lower::plan::value_copy::needs_value_copy;
use crate::nir::{FuncId, FuncParts, NirUnaryOp};
use crate::nir_arena::{BlockId, Body, ExprId, ExprKind, NodeRef, Operand, StmtId, StmtKind};
use crate::nir_engine::{Beside, Engine};
use crate::nir_package::NirPackage;
use crate::nir_value_graph::{HeapVersion, ValueId, ValueKind, ValuePool};
use crate::rarity::Rarity;
use crate::tir::{ArrayElementAccess, ResolvedType, TypeId};

use super::arena_query::{MarkerBuiltins, RareRuns, local_available_at, stmt_diverges};
use super::extract::is_place_read;
use super::gate::{FunctionGate, GatedPass};
use super::heap_effect::HeapEffectsCache;
use super::mod_ref::ModRef;

/// What the local pinning a reused load is called.
const REUSED_LOAD: &str = "load";

/// Whether the array a call is lent through a field, `&mut buf.repr`, is a
/// load to reuse. Binding one hides the field from the passes that match on
/// it, so the optimization loop keeps it in place and the run after it does
/// not.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum LentArrays {
    InPlace,
    Reused,
}

/// Reuse loads in the functions `gate` still holds.
pub fn reuse_loads(
    project: &mut NirPackage,
    gate: &mut FunctionGate,
    heap: &mut HeapEffectsCache,
    lent_arrays: LentArrays,
) -> bool {
    let type_table = project.type_table.borrow();
    let facts = gate.engine_facts(project, &type_table);
    let effects = heap.effects(project, &type_table, gate.exec());
    let markers = MarkerBuiltins::of(project);
    let element_reads = element_reads(project);
    let functions = &project.functions;
    gate.run_gated_par(GatedPass::LoadReuse, functions.len(), |buffers, fid| {
        let mut func = functions[fid.index()].borrow_mut();
        let id = func.id;
        let Some(FuncParts {
            body,
            locals,
            params,
            address_taken_locals,
            ..
        }) = func.parts()
        else {
            return false;
        };
        let call_writes = effects.body_call_writes(body);
        let cold = RareRuns::of(body, markers, Rarity::Cold).exprs(body);
        let mut engine = facts.engine(id, body, buffers, locals, params, address_taken_locals);
        engine.seed_params();
        engine.set_call_writes(call_writes);
        reuse_in(
            engine,
            address_taken_locals.clone(),
            markers,
            &element_reads,
            &cold,
            lent_arrays,
        )
    })
}

/// The builtins that read an array element out as a value, which a second
/// call on the same array and index reads again unless an element was written
/// in between.
fn element_reads(project: &NirPackage) -> IndexSet<FuncId> {
    project
        .functions
        .iter()
        .enumerate()
        .filter_map(|(i, f)| {
            let declaration = project.builtin_declarations.get(&*f.borrow())?;
            let (array, access) = declaration.element_access?;
            (access == ArrayElementAccess::Read && declaration.reads_out_of(array))
                .then(|| FuncId::new(i))
        })
        .collect()
}

fn reuse_in(
    mut engine: Engine,
    mut unsafe_locals: IndexSet<u32>,
    markers: MarkerBuiltins,
    element_reads: &IndexSet<FuncId>,
    cold: &IndexSet<ExprId>,
    lent_arrays: LentArrays,
) -> bool {
    let mut scratch = engine.body.values.clone();
    let walk = engine.walk_body(&mut scratch);
    let values: IndexMap<ExprId, ValueId> = walk.values.into_iter().collect();
    unsafe_locals.extend(engine.body_address_taken().iter().copied());
    let local_count = engine.locals().len() as u32;
    let one_version: IndexSet<u32> = (0..local_count)
        .filter(|&i| !unsafe_locals.contains(&i) && engine.local_has_one_version(i))
        .collect();
    let mut scan = Scan {
        engine: &engine,
        scratch: &scratch,
        values: &values,
        entry_version: &walk.stmt_entry_version,
        stored: &walk.stored,
        one_version: &one_version,
        markers,
        element_reads,
        cold,
        lent_arrays,
        cold_calls: 0,
        element_writes: 0,
        pending: IndexMap::default(),
        at: None,
        avail: Avail::default(),
        elements: Avail::default(),
        holders: Vec::new(),
        uses: Vec::new(),
    };
    scan.block(engine.body.root());
    let Scan { holders, uses, .. } = scan;
    let unchanged = unchanged_stores(&engine, &walk.unchanged);
    let reused = apply(&mut engine, &holders, &uses);
    for &assign in &unchanged {
        // Read after `apply`: a holder may have moved the value into a binding.
        let ExprKind::Assign {
            value: Operand::Expr(value),
            ..
        } = engine.body.exprs[assign].kind
        else {
            unreachable!("an unchanged store assigns an expression");
        };
        engine.become_expr(assign, value);
    }
    reused || !unchanged.is_empty()
}

/// Each assignment statement that stores the value its field already holds: the
/// write changes nothing, so only the value is evaluated. The place's receivers
/// are dropped with it, so they must run without effect.
fn unchanged_stores(engine: &Engine, unchanged: &IndexSet<ExprId>) -> Vec<ExprId> {
    let body: &Body = engine.body;
    unchanged
        .iter()
        .filter_map(|&assign| {
            let Some(NodeRef::Stmt(stmt)) = engine.parent_of(NodeRef::Expr(assign)) else {
                return None;
            };
            if !matches!(body.stmts[stmt].kind, StmtKind::Expr(_)) {
                return None;
            }
            // A promoted constant has no node to keep as the statement; the
            // binding a holder moves the value into is an expression.
            let ExprKind::Assign {
                target,
                value: Operand::Expr(_),
            } = body.exprs[assign].kind
            else {
                return None;
            };
            let place = ModRef::of_expr_typed(body, target, Some(engine.type_table()));
            (!place.may_trap && !place.calls && !place.heap.writes).then_some(assign)
        })
        .collect()
}

/// What holds a value a later read can take.
#[derive(Clone, Copy)]
enum Holder {
    /// A local bound once, holding it for every read its binding dominates.
    Local(u32),
    /// A local bound once to a field read without the copy, naming the
    /// object the slot names, as a pinned read does.
    Alias(u32),
    /// A local bound once to `&mut` of a field, of this type. It names the
    /// object the slot names, so a read that reaches into the object goes
    /// through it, and no read takes it for the value.
    Reference(u32, TypeId),
    /// The value `stmt`, an assignment to a field, stores: `value`.
    Stored {
        block: BlockId,
        stmt: StmtId,
        value: ExprId,
    },
    /// The first read of it, pinned ahead of `stmt`.
    Read {
        block: BlockId,
        stmt: StmtId,
        read: ExprId,
    },
}

/// The values held at the current point of the scan: one stack per key, and
/// the order they were pushed in so a block's exit pops what it pushed.
struct Avail<K> {
    order: Vec<K>,
    by_key: IndexMap<K, Vec<Held>>,
}

impl<K> Default for Avail<K> {
    fn default() -> Self {
        Self {
            order: Vec::new(),
            by_key: IndexMap::default(),
        }
    }
}

/// An element read: the builtin, the values of its arguments, and the element
/// writes the scan had passed.
type ElementKey = (FuncId, Vec<ValueId>, u32);

#[derive(Clone, Copy)]
struct Held {
    holder: usize,
    type_id: TypeId,
    /// The cold calls passed before the holder took the value.
    cold_calls: u32,
}

impl<K: Clone + Eq + std::hash::Hash> Avail<K> {
    fn push(&mut self, key: K, held: Held) {
        self.order.push(key.clone());
        self.by_key.entry(key).or_default().push(held);
    }

    fn top(&self, key: &K) -> Option<Held> {
        self.by_key.get(key)?.last().copied()
    }

    fn truncate(&mut self, len: usize) {
        while self.order.len() > len {
            let key = self.order.pop().expect("longer than len");
            self.by_key
                .get_mut(&key)
                .expect("pushed with its key")
                .pop();
        }
    }
}

struct Scan<'a, 'e> {
    engine: &'a Engine<'e>,
    scratch: &'a ValuePool,
    values: &'a IndexMap<ExprId, ValueId>,
    entry_version: &'a IndexMap<StmtId, HeapVersion>,
    stored: &'a IndexMap<ExprId, ValueId>,
    one_version: &'a IndexSet<u32>,
    markers: MarkerBuiltins,
    element_reads: &'a IndexSet<FuncId>,
    cold: &'a IndexSet<ExprId>,
    lent_arrays: LentArrays,
    /// The nodes passed that may write an array element. A loop counts its
    /// own on entry, as for `cold_calls`.
    element_writes: u32,
    /// The cold calls the scan has passed, in evaluation order. A loop counts
    /// its own on entry, since a later iteration runs them before an earlier
    /// read's next one.
    cold_calls: u32,
    /// The cold calls each label's `break`s carry past the block they leave.
    pending: IndexMap<String, u32>,
    /// The statement being scanned, in its block, and the cold calls passed
    /// before it began.
    at: Option<(BlockId, StmtId, u32)>,
    avail: Avail<ValueId>,
    elements: Avail<ElementKey>,
    holders: Vec<Holder>,
    /// Each read and the holder it takes its value from.
    uses: Vec<(ExprId, usize)>,
}

impl Scan<'_, '_> {
    fn body(&self) -> &Body {
        self.engine.body
    }

    fn block(&mut self, block: BlockId) {
        let mark = self.avail.order.len();
        let element_mark = self.elements.order.len();
        let entry_cold_calls = self.cold_calls;
        let stmts = self.body().blocks[block].stmts.clone();
        for &stmt in &stmts {
            self.stmt(block, stmt);
        }
        self.avail.truncate(mark);
        self.elements.truncate(element_mark);
        // A block that diverges carries its cold calls only where it lands. A
        // return or a trap lands nowhere, and a loop counted on entry those a
        // `continue` or a plain `break` carries; a labeled block counts those
        // a `break` to it carries once the scan leaves it.
        let Some(&last) = stmts.last() else {
            return;
        };
        if !stmt_diverges(self.body(), last, self.engine.type_table()) {
            return;
        }
        if let StmtKind::Break {
            label: Some(label), ..
        } = &self.body().stmts[last].kind
        {
            *self.pending.entry(label.clone()).or_default() += self.cold_calls - entry_cold_calls;
        }
        self.cold_calls = entry_cold_calls;
    }

    fn stmt(&mut self, block: BlockId, stmt: StmtId) {
        let outer = self.at.replace((block, stmt, self.cold_calls));
        if let StmtKind::Loop { body } = self.body().stmts[stmt].kind {
            if !self.cold.is_empty() {
                self.cold_calls += self.count_under(NodeRef::Block(body), Self::is_cold_call);
            }
            self.element_writes += self.count_under(NodeRef::Block(body), Self::may_write_element);
        }
        self.children(NodeRef::Stmt(stmt));
        if let StmtKind::LabeledBlock { label, .. } = &self.body().stmts[stmt].kind {
            self.land_breaks(&label.clone());
        }
        self.at = outer;
        self.hold_after(block, stmt);
    }

    /// Count the cold calls the `break`s to `label` carried past its block.
    fn land_breaks(&mut self, label: &str) {
        self.cold_calls += self.pending.swap_remove(label).unwrap_or(0);
    }

    fn children(&mut self, node: NodeRef) {
        let mut kids = Vec::new();
        self.body().for_each_child(node, |c| kids.push(c));
        for kid in kids {
            match kid {
                NodeRef::Expr(e) => self.expr(e),
                NodeRef::Block(b) => self.block(b),
                NodeRef::Stmt(_) | NodeRef::Pat(_) => self.children(kid),
            }
        }
    }

    fn expr(&mut self, e: ExprId) {
        self.children(NodeRef::Expr(e));
        if let ExprKind::LabeledBlock { label, .. } = &self.body().exprs[e].kind {
            self.land_breaks(&label.clone());
        }
        if self.is_cold_call(e) {
            self.cold_calls += 1;
        }
        if self.may_write_element(e) {
            self.element_writes += 1;
        }
        let type_id = self.body().exprs[e].type_id;
        if let Some(key) = self.element_key(e) {
            if let Some(held) = self.elements.top(&key)
                && held.type_id == type_id
                && held.cold_calls == self.cold_calls
            {
                self.uses.push((e, held.holder));
            }
            return;
        }
        let Some(value) = self.reusable_read(e) else {
            return;
        };
        if let Some(held) = self.avail.top(&value)
            && held.type_id == type_id
            && held.cold_calls == self.cold_calls
            && match self.holders[held.holder] {
                Holder::Read { .. } | Holder::Alias(_) => true,
                Holder::Reference(..) => reaches_field_read(self.engine, e),
                Holder::Local(_) | Holder::Stored { .. } => !self.copied(type_id),
            }
        {
            self.uses.push((e, held.holder));
            return;
        }
        let (block, stmt, cold_calls) = self.at.expect("an expression lies in a statement");
        if self.pinnable(e, value, stmt) {
            self.hold(
                value,
                type_id,
                cold_calls,
                Holder::Read {
                    block,
                    stmt,
                    read: e,
                },
            );
        }
    }

    /// What `stmt` holds for the statements after it.
    fn hold_after(&mut self, block: BlockId, stmt: StmtId) {
        match self.body().stmts[stmt].kind {
            StmtKind::Let {
                local_index,
                value: Some(Operand::Expr(value)),
                type_id,
                ..
            } if self.one_version.contains(&local_index) => {
                if let Some(place) = self.object_lent_mut(value) {
                    if let Some(v) = self.nonconstant_value(place) {
                        let held = self.body().exprs[place].type_id;
                        let holder = Holder::Reference(local_index, type_id);
                        self.hold(v, held, self.cold_calls, holder);
                    }
                } else if let Some(key) = self.element_key(value) {
                    if !self.copied(type_id) {
                        let held = self.held(type_id, self.cold_calls, Holder::Local(local_index));
                        self.elements.push(key, held);
                    }
                } else if let Some(v) = self.nonconstant_value(value) {
                    let holder = if self.body().interior_binding(stmt).is_some() {
                        Holder::Alias(local_index)
                    } else {
                        Holder::Local(local_index)
                    };
                    self.hold(v, type_id, self.cold_calls, holder);
                }
            }
            StmtKind::Expr(Operand::Expr(e)) => {
                let ExprKind::Assign {
                    target,
                    value: Operand::Expr(value),
                } = self.body().exprs[e].kind
                else {
                    return;
                };
                let Some(root) = self.body().field_chain_root(target) else {
                    return;
                };
                let Some(&v) = self.stored.get(&e) else {
                    return;
                };
                if self.scratch.kind(v).is_operand_constant() {
                    return;
                }
                let type_id = self.body().exprs[value].type_id;
                let holder = match self.body().exprs[value].kind {
                    ExprKind::Local { index, .. } if self.one_version.contains(&index) => {
                        Holder::Local(index)
                    }
                    _ if self.place_survives_hoist(target, root, value) => {
                        Holder::Stored { block, stmt, value }
                    }
                    _ => return,
                };
                self.hold(v, type_id, self.cold_calls, holder);
            }
            _ => {}
        }
    }

    /// Whether `value`, bound ahead of the assignment to `target`, leaves the
    /// place naming what it named: the place is evaluated first, so only a
    /// write in `value` to the root, or to a field the place loads, can tell.
    fn place_survives_hoist(&self, target: ExprId, root: u32, value: ExprId) -> bool {
        let effects = ModRef::of_expr(self.body(), value);
        let deep = !matches!(
            self.body().exprs[target].kind,
            ExprKind::FieldAccess {
                expr: Operand::Expr(receiver),
                ..
            } if matches!(self.body().exprs[receiver].kind, ExprKind::Local { .. })
        );
        !effects.local_writes.contains(&root) && !(deep && (effects.heap.writes || effects.calls))
    }

    fn hold(&mut self, value: ValueId, type_id: TypeId, cold_calls: u32, holder: Holder) {
        let held = self.held(type_id, cold_calls, holder);
        self.avail.push(value, held);
    }

    fn held(&mut self, type_id: TypeId, cold_calls: u32, holder: Holder) -> Held {
        self.holders.push(holder);
        Held {
            holder: self.holders.len() - 1,
            type_id,
            cold_calls,
        }
    }

    /// The key of `e` where it reads an array element out as a value. A
    /// second read under the same key sees no write the first did not, so it
    /// reads the same element and the same value.
    fn element_key(&self, e: ExprId) -> Option<ElementKey> {
        let ExprKind::Call { func_id, args, .. } = &self.body().exprs[e].kind else {
            return None;
        };
        if !self.element_reads.contains(func_id) {
            return None;
        }
        // A reference to a local is taken anew at each call; what it names is
        // the local's value.
        let referent = |op: Operand| match op {
            Operand::Expr(a) => match self.body().exprs[a].kind {
                ExprKind::Unary {
                    op: NirUnaryOp::Ref | NirUnaryOp::MutRef,
                    expr,
                } => expr,
                _ => op,
            },
            Operand::Value(_) => op,
        };
        let values = args
            .iter()
            .map(|arg| match referent(arg.expr) {
                Operand::Value(v) => Some(v),
                Operand::Expr(a) => self.values.get(&a).copied(),
            })
            .collect::<Option<Vec<_>>>()?;
        Some((*func_id, values, self.element_writes))
    }

    /// Whether `e` may write an array element: a call that may write an array,
    /// or an assignment to anything but a local or a field.
    fn may_write_element(&self, e: ExprId) -> bool {
        match &self.body().exprs[e].kind {
            ExprKind::Call { .. } | ExprKind::IndirectCall { .. } | ExprKind::CmRawCall { .. } => {
                self.engine.call_writes(e).is_none_or(|written| {
                    written.is_any()
                        || written.keys().any(|key| {
                            matches!(
                                self.engine.type_table().get(key),
                                ResolvedType::BuiltinArray(_)
                            )
                        })
                })
            }
            ExprKind::Assign { target, .. } => {
                !matches!(self.body().exprs[*target].kind, ExprKind::Local { .. })
                    && self.body().field_chain_root(*target).is_none()
            }
            _ => false,
        }
    }

    fn nonconstant_value(&self, e: ExprId) -> Option<ValueId> {
        let v = *self.values.get(&e)?;
        (!self.scratch.kind(v).is_operand_constant()).then_some(v)
    }

    /// The value of `e` where it is a read this pass may replace: a field of a
    /// chain of fields over a local, so a second read and the first are one
    /// value. It is read as a value of a type no copy separates from the slot,
    /// as the object a further field read reaches into, as the array a call is
    /// lent, or as what a `let` that skips the copy binds; such a `let` names
    /// the slot's object, as a pinned read does. A constant is
    /// `store_load_forward`'s.
    fn reusable_read(&self, e: ExprId) -> Option<ValueId> {
        let body = self.body();
        if !matches!(body.exprs[e].kind, ExprKind::FieldAccess { .. })
            || body.field_chain_root(e).is_none()
        {
            return None;
        }
        let read = if is_place_read(self.engine, e) {
            reaches_field_read(self.engine, e)
                || (self.lent_arrays == LentArrays::Reused && lends_array(self.engine, e))
        } else {
            !self.copied(body.exprs[e].type_id) || self.bound_without_copy(e)
        };
        read.then(|| self.nonconstant_value(e)).flatten()
    }

    /// The field chain `e` takes a `&mut` of, where the reference is the object
    /// in the field rather than a cell around the slot.
    fn object_lent_mut(&self, e: ExprId) -> Option<ExprId> {
        let body = self.body();
        let ExprKind::Unary {
            op: NirUnaryOp::MutRef,
            expr: Operand::Expr(place),
        } = body.exprs[e].kind
        else {
            return None;
        };
        let type_table = self.engine.type_table();
        (matches!(body.exprs[place].kind, ExprKind::FieldAccess { .. })
            && body.field_chain_root(place).is_some()
            && type_table.cell_payload(body.exprs[e].type_id).is_none())
        .then_some(place)
    }

    fn bound_without_copy(&self, e: ExprId) -> bool {
        matches!(
            self.engine.parent_of(NodeRef::Expr(e)),
            Some(NodeRef::Stmt(s)) if self.body().interior_binding(s).is_some()
        )
    }

    /// Whether a `let` or a store of a `ty` value holds a copy of it, which a
    /// write through the slot it came from leaves as it was. Only the read it
    /// pins, bound without the copy, names the slot's object.
    fn copied(&self, ty: TypeId) -> bool {
        needs_value_copy(ty, self.engine.type_table())
    }

    /// Whether the read `e` of `value` may be pinned in a `let` ahead of
    /// `stmt`: its root holds one value there, and no write earlier in `stmt`
    /// reached any field the chain loads.
    fn pinnable(&self, e: ExprId, value: ValueId, stmt: StmtId) -> bool {
        let root = self
            .body()
            .field_chain_root(e)
            .expect("a reusable read has a root");
        let Some(&mark) = self.entry_version.get(&stmt) else {
            return false;
        };
        let mut v = value;
        loop {
            match self.scratch.kind(v) {
                ValueKind::FieldAccess {
                    receiver, heap_ver, ..
                } if *heap_ver < mark => v = *receiver,
                ValueKind::Opaque(o) if self.scratch.opaque_local(*o) == Some(root) => break,
                _ => return false,
            }
        }
        self.one_version.contains(&root)
            && local_available_at(self.engine, root, stmt)
            && !ModRef::of_expr_typed(self.body(), e, Some(self.engine.type_table())).may_trap
    }

    /// A cold call that may return: one that does not leaves nothing live.
    fn is_cold_call(&self, e: ExprId) -> bool {
        self.cold.contains(&e)
            && !self
                .engine
                .type_table()
                .is_never(self.body().exprs[e].type_id)
            && match self.body().exprs[e].kind {
                ExprKind::Call { func_id, .. } => self.markers.mark(func_id).is_none(),
                ExprKind::IndirectCall { .. } | ExprKind::CmRawCall { .. } => true,
                _ => false,
            }
    }

    /// How many expressions under `node` `counts`.
    fn count_under(&self, node: NodeRef, counts: fn(&Self, ExprId) -> bool) -> u32 {
        let mut n = 0;
        self.body().for_each_node_under(node, |c| {
            if let NodeRef::Expr(e) = c
                && counts(self, e)
            {
                n += 1;
            }
        });
        n
    }
}

/// Whether `e` is read only to reach into it: the receiver of a field read.
/// The binding that holds it skips the copy, so it names the slot's object,
/// and the chain reaches the same field whatever it ends in: a value, a
/// reference taken to a place, or the target of an assignment.
fn reaches_field_read(engine: &Engine, e: ExprId) -> bool {
    matches!(
        engine.parent_of(NodeRef::Expr(e)),
        Some(NodeRef::Expr(parent)) if matches!(
            engine.body.exprs[parent].kind,
            ExprKind::FieldAccess { expr: Operand::Expr(receiver), .. } if receiver == e
        )
    )
}

/// Whether `e` is an array a call takes a reference to: `buf.repr` in
/// `array_set(&mut buf.repr, i, b)`. The reference is the array object itself,
/// not a cell the call could store another array in, so a binding that names
/// the object lends the same one.
fn lends_array(engine: &Engine, e: ExprId) -> bool {
    let body: &Body = engine.body;
    let type_table = engine.type_table();
    if !matches!(
        type_table.get(body.exprs[e].type_id),
        ResolvedType::BuiltinArray(_)
    ) {
        return false;
    }
    let Some(NodeRef::Expr(reference)) = engine.parent_of(NodeRef::Expr(e)) else {
        return false;
    };
    matches!(
        body.exprs[reference].kind,
        ExprKind::Unary {
            op: NirUnaryOp::Ref | NirUnaryOp::MutRef,
            ..
        }
    ) && type_table
        .cell_payload(body.exprs[reference].type_id)
        .is_none()
        && matches!(
            engine.parent_of(NodeRef::Expr(reference)),
            Some(NodeRef::Expr(call)) if matches!(body.exprs[call].kind, ExprKind::Call { .. })
        )
}

/// Bind each holder a read takes from, and point the reads at it.
/// Holders bind in the order the scan found them, so a read pinned inside
/// another's chain (`self.input` in `self.input.start`) is bound ahead of it.
fn apply(engine: &mut Engine, holders: &[Holder], uses: &[(ExprId, usize)]) -> bool {
    let mut taken: Vec<usize> = uses.iter().map(|&(_, holder)| holder).collect();
    taken.sort_unstable();
    taken.dedup();
    let bound: IndexMap<usize, u32> = taken
        .into_iter()
        .map(|holder| (holder, bind(engine, holders[holder])))
        .collect();
    for &(read, holder) in uses {
        let local = bound[&holder];
        let ty = match holders[holder] {
            Holder::Reference(_, ty) => ty,
            Holder::Local(_) | Holder::Alias(_) | Holder::Stored { .. } | Holder::Read { .. } => {
                engine.body.exprs[read].type_id
            }
        };
        let span = engine.body.exprs[read].span;
        let name = engine.local_name(local);
        let get = engine.alloc_expr(ExprKind::Local { index: local, name }, ty, span);
        engine.redirect_expr(read, Operand::Expr(get));
    }
    !uses.is_empty()
}

/// The local `holder` holds its value in, binding one where it has none. The
/// expression moves into the binding rather than being copied, so a read
/// inside it that another holder or use names stays the one in the tree.
fn bind(engine: &mut Engine, holder: Holder) -> u32 {
    let (block, stmt, source) = match holder {
        Holder::Local(local) | Holder::Alias(local) | Holder::Reference(local, _) => return local,
        Holder::Stored { block, stmt, value } => (block, stmt, value),
        Holder::Read { block, stmt, read } => (block, stmt, read),
    };
    let ty = engine.body.exprs[source].type_id;
    let span = engine.body.exprs[source].span;
    let index = engine.alloc_minted_local(REUSED_LOAD, ty, false);
    let name = engine.local_name(index);
    let get = engine.alloc_expr(
        ExprKind::Local {
            index,
            name: name.clone(),
        },
        ty,
        span,
    );
    assert!(
        engine.redirect_expr(source, Operand::Expr(get)),
        "a held expression sits in an operand slot"
    );
    let bound = engine.alloc_stmt(
        StmtKind::Let {
            name,
            local_index: index,
            is_mut: false,
            type_id: ty,
            value: Some(Operand::Expr(source)),
            skip_value_copy: true,
        },
        span,
    );
    engine.place_stmt(block, stmt, Beside::Before, bound);
    index
}
