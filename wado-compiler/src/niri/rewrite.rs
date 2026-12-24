//! Writing a value back into the IR: what becomes of an expression once the
//! projection says what it denotes. Every edit goes through an [`EditSink`], so
//! the same rewrites serve the throwaway frame body and the real one. A scalar
//! promotes to a pure operand, and every other value to the literal tree the
//! lower phase emits for it.

use crate::compiler_item::SeqField;
use crate::const_eval::Value;
use crate::nir::{NirBinaryOp, NirUnaryOp};
use crate::nir_arena::{
    ArenaStructField, ArmData, BlockId, Body, ExprId, ExprKind, ExprNode, NodeRef, Operand,
    PackedData, PatId, PatKind, StmtId, StmtKind,
};
use crate::nir_value_graph::{Side, ValueKind, constant_kind, neutral_int};
use crate::optimize::arena_query::{shed_marker_calls, unconditional_markers};
use crate::primitive::PrimitiveType;
use crate::tir::{ResolvedType, TypeId};
use crate::type_table::TypeTable;

use super::lattice::is_provably_exhaustive;
use super::pattern::{PatternMatch, int_value_as_i128};
use super::place::named_local;
use super::{BodySink, CtfeBuiltin, EditSink, Interpreter, Lattice, PatBindings};
use crate::token::Span;
use crate::{compiler_trace, hashmap};

/// A set of local indices, in the form [`crate::nir_value_graph::ValueGraph`]'s
/// opaque-local collection hands back.
type LocalIndexSet = hashmap::IndexSet<u32>;

/// Widest literal tree the writer will emit, counted in the operands it would
/// place. A value the engine holds is bounded per sequence and by nothing across
/// nesting, and past this the loop that computes it is the smaller program.
///
/// A safety valve rather than a tuning knob: the sweep that chose it measured
/// every value written at under 16 operands across the benchmark and `wasm-size`
/// corpora, and every ceiling from there up emitting the same bytes.
const MAX_MATERIALIZED_LEAVES: usize = 1024;

impl Interpreter<'_> {
    /// Splice each constant-condition `if` statement of `block` into `block`
    /// itself, leaving the arm the condition chooses.
    pub fn reduce_local_block<S: EditSink>(&mut self, sink: &mut S, block: BlockId) -> bool {
        let body = sink.body();
        let has_constant_if = body.blocks[block].stmts.iter().any(|s| {
            matches!(
                &body.stmts[*s].kind,
                StmtKind::If { condition, .. }
                    if operand_bool(body, *condition).is_some()
            )
        });
        if !has_constant_if {
            return false;
        }
        let old_stmts = body.blocks[block].stmts.clone();
        let mut new_stmts: Vec<StmtId> = Vec::new();
        for s in old_stmts {
            let body = sink.body();
            let spliced = if let StmtKind::If {
                condition,
                then_block,
                else_block,
            } = &body.stmts[s].kind
            {
                operand_bool(body, *condition).map(|value| (value, *then_block, *else_block))
            } else {
                None
            };
            if let Some((value, then_block, else_block)) = spliced {
                if let Some(taken) = if value { Some(then_block) } else { else_block } {
                    self.shed_markers(sink, NodeRef::Block(taken));
                    new_stmts.extend(sink.body().blocks[taken].stmts.clone());
                }
                continue;
            }
            new_stmts.push(s);
        }
        sink.set_block_stmts(block, new_stmts);
        true
    }

    /// Reduce `e` to its flow-sensitive constant value or collapse a constant
    /// branch, committing every edit through `sink`. Both value sources — the
    /// flow-sensitive candidate and a self-contained region run — land through
    /// `Self::commit_fold`, so what is promoted, materialized, memoized, and
    /// refused is decided in one place.
    pub fn reduce_local<S: EditSink>(&mut self, sink: &mut S, e: ExprId) -> bool {
        if let Some(value) = self.flow_fold_candidate(sink.body(), e)
            && self.commit_fold(sink, e, value)
        {
            return true;
        }
        if let Some(value) = self.try_region_fold(sink.body(), e)
            && self.commit_fold(sink, e, value)
        {
            return true;
        }
        if rewrite_short_circuit_via(sink, e) {
            return true;
        }
        if rewrite_arith_identity_via(sink, e) {
            return true;
        }
        if self.rewrite_if_expr_via(sink, e) {
            return true;
        }
        if self.rewrite_switch_expr_via(sink, e) {
            return true;
        }
        self.rewrite_match_expr_via(sink, e)
    }

    /// Reduce `e` to the constant it denotes where control enters it, a region
    /// that writes outer locals: [`Self::reduce_local`] runs after the walk of
    /// `e`, which no longer knows what those locals held.
    pub fn reduce_entered_region<S: EditSink>(&mut self, sink: &mut S, e: ExprId) -> bool {
        self.try_entry_region_fold(sink.body(), e)
            .is_some_and(|value| self.commit_fold(sink, e, value))
    }

    /// Take `value` over `e`: promote a scalar, write an aggregate back as the
    /// literal the lower phase emits for it, memoize what the sink declined, and
    /// report whether the node was rewritten. A reference-typed node is refused —
    /// a fresh literal where the program yields an alias, which `ref.eq` can tell
    /// apart — and so is a leaf under it.
    fn commit_fold<S: EditSink>(&mut self, sink: &mut S, e: ExprId, value: Value) -> bool {
        if self.holds_rarity_marker(sink.body(), e)
            || binds_local_read_outside(sink.body(), e, &value)
        {
            return false;
        }
        let node_type = sink.body().exprs[e].type_id;
        if value.is_scalar() {
            if self.type_table.is_spelled_reference(node_type) {
                compiler_trace!("region_seed", "commit {e:?}: refused, reference-shaped");
                return false;
            }
            if sink.replace_with_value(e, value.clone()) {
                return true;
            }
            self.frame.scratch_folds.insert(e, value);
            return false;
        }
        // A backing array is storage, not a value: it reaches the IR as its
        // container's field, where the length says how much of it is live.
        // Writing a literal over the `array_new` that opens a buffer would hand
        // the writes that follow a data segment's worth of zeros instead. A
        // clone is the exception: every element it copies is live.
        if matches!(value, Value::Seq { .. }) && !self.is_array_clone(sink.body(), e) {
            compiler_trace!("region_seed", "commit {e:?}: a bare backing array");
            return false;
        }
        if sink.edits_the_program() && !self.yields_own_object(sink.body(), e) {
            compiler_trace!("region_seed", "commit {e:?}: not an object of its own");
            return false;
        }
        let consumes = consumes_its_source(&sink.body().exprs[e].kind);
        let committed = self.materialize_via(sink, e, &value);
        compiler_trace!(
            "region_seed",
            "commit {e:?} ({}): aggregate materialize -> {committed} (consumes={consumes})",
            self.type_table.name(node_type)
        );
        if consumes {
            self.frame.scratch_folds.insert(e, value);
        }
        committed
    }

    fn is_array_clone(&self, body: &Body, e: ExprId) -> bool {
        let ExprKind::Call { func_id, .. } = &body.exprs[e].kind else {
            return false;
        };
        self.facts.builtin(func_id) == Some(CtfeBuiltin::ArrayClonePrefix)
    }

    /// Whether `e` yields an object nothing else in the body reaches, so writing
    /// a literal over it keeps the program's identities. A call and a region
    /// hand back what they built, an element read aside, and a literal is one
    /// already. A read of a
    /// local does too while nothing else reaches what it holds: two reads, or a
    /// `&p` beside one, leave the program two objects where it had one, which
    /// `ref.eq` tells apart.
    fn yields_own_object(&self, body: &Body, e: ExprId) -> bool {
        match &body.exprs[e].kind {
            // An element read hands back the array's own object.
            ExprKind::Call { func_id, .. } => {
                self.facts.builtin(func_id) != Some(CtfeBuiltin::ArrayGet)
            }
            ExprKind::StructLiteral { .. }
            | ExprKind::TupleLiteral { .. }
            | ExprKind::ArrayLiteral { .. }
            | ExprKind::PackedArray(_)
            | ExprKind::VariantConstruct { .. } => true,
            // A block hands back what it yields, so it owns an object only where
            // that does. A region whose exits no single operand names built its
            // value, and so did one yielding a local it bound itself; `{ p }`
            // around a local from outside is that local's read.
            ExprKind::LabeledBlock { block, .. } => {
                let block = *block;
                body.block_yield(e)
                    .and_then(Operand::as_expr)
                    .is_none_or(|inner| match &body.exprs[inner].kind {
                        ExprKind::Local { index, .. } => {
                            block_binds_local(body, block, *index)
                                || self.frame.unshared_locals.contains(*index)
                        }
                        _ => self.yields_own_object(body, inner),
                    })
            }
            ExprKind::Local { index, .. } => self.frame.unshared_locals.contains(*index),
            _ => false,
        }
    }

    /// A sequence container still computing its contents: the shape whose
    /// value is worth asking the lattice for, because writing the constant
    /// over one drops an allocation and a copy.
    fn is_unmaterialized_seq_literal(&self, body: &Body, e: ExprId) -> bool {
        self.seq_literal_backing(body, e)
            .is_some_and(|b| !matches!(b, ExprKind::PackedArray(_)))
    }

    /// The backing array a sequence container literal is built over.
    fn seq_literal_backing<'b>(&self, body: &'b Body, e: ExprId) -> Option<&'b ExprKind> {
        let ExprKind::StructLiteral {
            struct_type,
            fields,
            ..
        } = &body.exprs[e].kind
        else {
            return None;
        };
        if !self.type_table.is_seq_container(*struct_type) {
            return None;
        }
        fields
            .iter()
            .find(|f| f.field_index == SeqField::Backing.index())?
            .value
            .as_expr()
            .map(|b| &body.exprs[b].kind)
    }

    /// Write `value` over `e` as the literal tree the lower phase emits for it,
    /// reporting whether anything changed. The walk reuses every node that
    /// already spells its part of the value, so a node the writer itself
    /// produced is left alone and the worklist settles.
    fn materialize_via<S: EditSink>(&self, sink: &mut S, e: ExprId, value: &Value) -> bool {
        let ExprNode { type_id, span, .. } = sink.body().exprs[e];
        let mut budget = MAX_MATERIALIZED_LEAVES;
        if charge_leaves(value, self.type_table, &mut budget).is_none() {
            return false;
        }
        let Some(written) = self.write_value(sink, Some(Operand::Expr(e)), value, type_id, span)
        else {
            return false;
        };
        match written {
            Operand::Expr(fresh) if fresh != e => {
                sink.become_expr(e, fresh);
                true
            }
            _ => false,
        }
    }

    /// The operand spelling `value` at type `ty`, reusing `existing` where it
    /// already spells it and allocating where it does not. `None` refuses the
    /// whole tree: a reference leaf, or a shape the engine cannot name.
    fn write_value<S: EditSink>(
        &self,
        sink: &mut S,
        existing: Option<Operand>,
        value: &Value,
        ty: TypeId,
        span: Span,
    ) -> Option<Operand> {
        // A reference names storage; a literal is a fresh object, and `ref.eq`
        // tells the two apart. The node's own type answers for the root, and
        // this answers for every leaf under it.
        if self.type_table.is_spelled_reference(ty) {
            return None;
        }
        match value {
            Value::Aggregate { type_id, fields } => {
                match container_backing(value, *type_id, self.type_table) {
                    Some(backing) => {
                        self.write_container(sink, existing, backing, *type_id, ty, span)
                    }
                    None => self.write_aggregate(sink, existing, fields, *type_id, ty, span),
                }
            }
            Value::Seq { type_id, elements } => {
                self.write_seq(sink, existing, elements, *type_id, ty, span)
            }
            Value::Variant {
                type_id,
                case_index,
                payload: Some(payload),
            } => self.write_variant(sink, existing, *type_id, *case_index, payload, ty, span),
            Value::Variant { type_id, .. } if *type_id != ty => None,
            scalar => {
                let kind = constant_kind(scalar, ty);
                if let Some(Operand::Value(v)) = existing
                    && sink.body().values.kind(v) == &kind
                    && sink.body().values.type_of(v) == Some(ty)
                {
                    return existing;
                }
                Some(sink.const_operand(kind, ty))
            }
        }
    }

    /// A `String` or a `List<T>`: the struct over a backing array and a length
    /// the lower phase writes. The backing is cut to that length — capacity is
    /// not observable, and cutting it is what puts a formatted string's bytes in
    /// a data segment sized to the string. Identified by type, never by shape:
    /// over a `Chunk { data, tag }` the literal would read `tag` as a length.
    fn write_container<S: EditSink>(
        &self,
        sink: &mut S,
        existing: Option<Operand>,
        backing: (&Value, TypeId, &[Value]),
        type_id: TypeId,
        ty: TypeId,
        span: Span,
    ) -> Option<Operand> {
        if ty != type_id {
            return None;
        }
        let (length, backing_type, live) = backing;
        // An empty container carries nothing, so a literal over one can only
        // trade a buffer for a smaller buffer — and an opened buffer is exactly
        // what the region about to fill it is holding.
        if live.is_empty() && existing.is_some() {
            return existing;
        }
        let cut = Value::seq(backing_type, live.to_vec())?;
        let previous = existing_fields(sink.body(), existing, type_id);
        let slot = |index: SeqField| slot_at(&previous, index.index() as usize);
        let backing = self.write_value(sink, slot(SeqField::Backing), &cut, backing_type, span)?;
        let len = self.write_value(sink, slot(SeqField::Len), length, TypeTable::I32, span)?;
        let fields = [(SeqField::Backing, backing), (SeqField::Len, len)];
        assert!(
            fields
                .iter()
                .enumerate()
                .all(|(k, (field, _))| field.index() as usize == k)
        );
        self.struct_literal(
            sink,
            existing,
            previous,
            type_id,
            fields
                .into_iter()
                .map(|(field, op)| (field.field_name().to_string(), op))
                .collect(),
            span,
        )
    }

    /// A struct or a tuple. A tuple's element types come from the type itself;
    /// every other struct needs the declaration shape, and a type the index does
    /// not name is refused.
    fn write_aggregate<S: EditSink>(
        &self,
        sink: &mut S,
        existing: Option<Operand>,
        fields: &[(u32, Value)],
        type_id: TypeId,
        ty: TypeId,
        span: Span,
    ) -> Option<Operand> {
        if ty != type_id {
            return None;
        }
        let tuple = self.type_table.as_tuple(type_id);
        let names: Vec<(String, TypeId)> = match &tuple {
            Some(elements) => elements
                .iter()
                .enumerate()
                .map(|(i, t)| (i.to_string(), *t))
                .collect(),
            None => self
                .facts
                .shapes?
                .fields(type_id, self.type_table)?
                .iter()
                .map(|f| (f.name.clone(), f.type_id))
                .collect(),
        };
        if fields.len() != names.len() {
            return None;
        }
        let previous = if tuple.is_some() {
            existing_elements(sink.body(), existing)
        } else {
            existing_fields(sink.body(), existing, type_id)
        };
        let mut written = Vec::with_capacity(names.len());
        for (index, (name, field_type)) in names.into_iter().enumerate() {
            let (recorded, field) = &fields[index];
            // The literal lowers positionally, so a value whose fields do not
            // cover `0..N` in order has no literal to be written as.
            if *recorded != index as u32 {
                return None;
            }
            let slot = slot_at(&previous, index);
            written.push((name, self.write_value(sink, slot, field, field_type, span)?));
        }
        if tuple.is_some() {
            let elements: Vec<Operand> = written.into_iter().map(|(_, op)| op).collect();
            if already_holds(&previous, elements.iter().copied()) {
                return existing;
            }
            return Some(Operand::Expr(sink.alloc_expr(
                ExprKind::TupleLiteral { elements },
                type_id,
                span,
            )));
        }
        self.struct_literal(sink, existing, previous, type_id, written, span)
    }

    /// `elements` as the backing array: a `PackedArray` for a primitive with a
    /// data width, an `ArrayLiteral` for anything else.
    fn write_seq<S: EditSink>(
        &self,
        sink: &mut S,
        existing: Option<Operand>,
        elements: &[Value],
        type_id: TypeId,
        ty: TypeId,
        span: Span,
    ) -> Option<Operand> {
        if ty != type_id {
            return None;
        }
        let ResolvedType::BuiltinArray(element_type) = *self.type_table.get(type_id) else {
            return None;
        };
        if let Some(elem) = self.type_table.packed_element(type_id) {
            let packed = PackedData::from_values(elements, elem)?;
            if let Some(Operand::Expr(previous)) = existing
                && matches!(&sink.body().exprs[previous].kind, ExprKind::PackedArray(p) if *p == packed)
            {
                return existing;
            }
            return Some(Operand::Expr(sink.alloc_expr(
                ExprKind::PackedArray(packed),
                type_id,
                span,
            )));
        }
        let previous = existing_elements(sink.body(), existing);
        let mut written = Vec::with_capacity(elements.len());
        for (index, element) in elements.iter().enumerate() {
            let slot = slot_at(&previous, index);
            written.push(self.write_value(sink, slot, element, element_type, span)?);
        }
        if already_holds(&previous, written.iter().copied()) {
            return existing;
        }
        Some(Operand::Expr(sink.alloc_expr(
            ExprKind::ArrayLiteral { elements: written },
            type_id,
            span,
        )))
    }

    /// A variant case and its payload. The shape index answers for the payload's
    /// type and for the name that spells the case the value holds.
    fn write_variant<S: EditSink>(
        &self,
        sink: &mut S,
        existing: Option<Operand>,
        type_id: TypeId,
        case_index: u32,
        payload: &Value,
        ty: TypeId,
        span: Span,
    ) -> Option<Operand> {
        if ty != type_id {
            return None;
        }
        let (case_name, case) = self
            .facts
            .shapes?
            .case_at(type_id, case_index, self.type_table)?;
        let previous = match existing.and_then(Operand::as_expr) {
            Some(e) => match &sink.body().exprs[e].kind {
                ExprKind::VariantConstruct {
                    variant_type,
                    case_index: held,
                    payload,
                    ..
                } if *variant_type == type_id && *held == case_index => Some(*payload),
                _ => None,
            },
            None => None,
        };
        let written = self.write_value(sink, previous, payload, case.payload, span)?;
        if previous == Some(written) {
            return existing;
        }
        Some(Operand::Expr(sink.alloc_expr(
            ExprKind::VariantConstruct {
                variant_type: type_id,
                case_index,
                case_name: case_name.to_string(),
                payload: written,
            },
            type_id,
            span,
        )))
    }

    /// `fields` as a `StructLiteral`, reusing `existing` when `previous` already
    /// holds exactly these operands.
    fn struct_literal<S: EditSink>(
        &self,
        sink: &mut S,
        existing: Option<Operand>,
        previous: Option<Vec<Option<Operand>>>,
        type_id: TypeId,
        fields: Vec<(String, Operand)>,
        span: Span,
    ) -> Option<Operand> {
        if already_holds(&previous, fields.iter().map(|(_, op)| *op)) {
            return existing;
        }
        Some(Operand::Expr(
            sink.alloc_expr(
                ExprKind::StructLiteral {
                    struct_type: type_id,
                    struct_name: self.type_table.struct_type_mangled_name(type_id),
                    fields: fields
                        .into_iter()
                        .enumerate()
                        .map(|(index, (name, value))| ArenaStructField {
                            name,
                            value,
                            field_index: index as u32,
                        })
                        .collect(),
                },
                type_id,
                span,
            ),
        ))
    }

    /// The environment-free constant scalar `e` denotes: literal arithmetic,
    /// projection out of a constant aggregate, and pure CTFE. `None` when `e`
    /// needs per-function state to fold.
    ///
    /// A caller must keep the interpreter's `env` empty, since a projection's
    /// receiver resolves through it. Env-bound reads belong to
    /// [`Self::flow_fold_value`] instead.
    pub fn const_fold_value(&mut self, body: &Body, e: ExprId) -> Option<Value> {
        if self.holds_rarity_marker(body, e) {
            return None;
        }
        self.const_fold_candidate(body, e).filter(Value::is_scalar)
    }

    /// Whether writing a value over `e` would erase a marker: the interpreter
    /// runs one as a no-op, so `e` can have a value all the same.
    fn holds_rarity_marker(&self, body: &Body, e: ExprId) -> bool {
        !self
            .unconditional_markers(body, NodeRef::Expr(e))
            .is_empty()
    }

    /// The markers that run wherever `root` does. Without the builtin map the
    /// interpreter cannot run a marker, so no value it finds reaches past one,
    /// and no branch it collapses is decided past one.
    fn unconditional_markers(&self, body: &Body, root: NodeRef) -> Vec<ExprId> {
        let Some(builtins) = self.facts.ctfe_builtins else {
            return Vec::new();
        };
        unconditional_markers(body, root, |f| {
            matches!(builtins.get(&f), Some(CtfeBuiltin::RarityMarker))
        })
    }

    /// Shed the markers of the arm a constant branch takes, as
    /// [`crate::optimize::arena_query::shed_unconditional_markers`] does.
    fn shed_markers<S: EditSink>(&self, sink: &mut S, root: NodeRef) {
        let calls = self.unconditional_markers(sink.body(), root);
        shed_marker_calls(sink, calls);
    }

    fn const_fold_candidate(&mut self, body: &Body, e: ExprId) -> Option<Value> {
        if let Lattice::Const(v) = self.try_fold(body, e) {
            return Some(v);
        }
        if let Some(v) = self.field_projection_value(body, e) {
            return Some(v);
        }
        if let Lattice::Const(v) = self.try_call_fold(body, e) {
            return Some(v);
        }
        if let Some(v) = self.seq_literal_value(body, e) {
            return Some(v);
        }
        None
    }

    /// The constant a sequence container still computing its contents denotes.
    /// The sources above answer for operators, projections and calls; a
    /// container literal's value comes from the projection, and is worth asking
    /// for only where [`Self::commit_fold`] can write it back.
    fn seq_literal_value(&self, body: &Body, e: ExprId) -> Option<Value> {
        if !self.is_unmaterialized_seq_literal(body, e) {
            return None;
        }
        self.expr_to_lattice(body, e).as_const()
    }

    /// The constant a `receiver.field` node reads, when the receiver is a
    /// constant aggregate. Discarding the receiver is safe precisely because it
    /// is constant: nothing observable is dropped and the read cannot trap.
    ///
    /// A call receiver folds here rather than in
    /// [`Self::field_access_lattice`], which cannot run CTFE from `&self` —
    /// that is what lets `factory().field` reduce.
    fn field_projection_value(&mut self, body: &Body, e: ExprId) -> Option<Value> {
        let ExprKind::FieldAccess {
            expr: inner,
            field_index,
            field_name,
        } = &body.exprs[e].kind
        else {
            return None;
        };
        let (inner, field_index) = (*inner, *field_index);
        if let Some(v) = self
            .field_access_lattice(body, inner, field_index, field_name)
            .as_const()
        {
            return Some(v);
        }
        let receiver = self.try_call_fold(body, inner.as_expr()?).as_const()?;
        receiver.field(field_index).cloned()
    }

    /// The flow-sensitive constant scalar `e` denotes: everything
    /// [`Self::const_fold_value`] answers, plus `env`-bound locals and
    /// immutable globals. The structural collapses are not included.
    ///
    /// A scalar because only one has an operand form: a constant aggregate
    /// keeps its skeleton node, and only the scalars projected out of it fold.
    pub fn flow_fold_value(&mut self, body: &Body, e: ExprId) -> Option<Value> {
        self.flow_fold_candidate(body, e).filter(Value::is_scalar)
    }

    fn flow_fold_candidate(&mut self, body: &Body, e: ExprId) -> Option<Value> {
        self.const_fold_candidate(body, e)
            .or_else(|| self.bound_read_value(body, e))
    }

    /// The constant a bare read stands for, out of the per-function state the
    /// environment-free path has none of. Only a `Local` or a `GlobalVarGet`
    /// node reaches an answer here, and neither is a shape
    /// [`Self::const_fold_candidate`] can decide, so which of the two runs
    /// first does not change what folds.
    ///
    /// This is what still folds a `let x = <const>; … x …` that store→load
    /// forwarding missed. A mutable local is recorded `NonConst`, so the value
    /// read here cannot be a stale one.
    fn bound_read_value(&self, body: &Body, e: ExprId) -> Option<Value> {
        match &body.exprs[e].kind {
            ExprKind::Local { .. } => self.expr_to_lattice(body, e).as_const(),
            ExprKind::GlobalVarGet {
                module_source,
                name,
            } => self.global_lattice(module_source, name).as_const(),
            _ => None,
        }
    }

    /// Bottom-up reduce the subtree rooted at `e`, so a child fold is
    /// observable at its parent. Used by CTFE to evaluate a callee body whose
    /// children no outer walk has pre-reduced.
    ///
    /// The children come from [`Body::for_each_child`], so a node kind added to
    /// the IR is walked here without anyone remembering to.
    ///
    /// This keeps no flow-sensitive env: reducing an expression is not running
    /// it, and a walk that performs nothing must not record bindings.
    pub fn reduce_in_place(&mut self, body: &mut Body, e: ExprId) -> bool {
        self.reduce_in_place_node(body, NodeRef::Expr(e))
    }

    /// Splice in the branch the `match` or `if` at `e` selects, reducing only
    /// what selects it. The branch is left unreduced for the frame to run: it
    /// may read a local it writes first, and reducing it ahead of the write
    /// reads the stale value.
    pub fn select_branch_in_place(&mut self, body: &mut Body, e: ExprId) {
        if let ExprKind::Match {
            expr: scrutinee, ..
        } = &body.exprs[e].kind
        {
            let scrutinee = *scrutinee;
            self.reduce_in_place_operand(body, scrutinee);
            self.rewrite_match_expr_via(&mut BodySink { body }, e);
        } else if let ExprKind::If { condition, .. } = &body.exprs[e].kind {
            let condition = *condition;
            self.reduce_in_place_operand(body, condition);
            self.rewrite_if_expr_via(&mut BodySink { body }, e);
        }
    }

    fn reduce_in_place_node(&mut self, body: &mut Body, node: NodeRef) -> bool {
        let mut changed = match node {
            NodeRef::Expr(e) => self.reduce_children(body, e),
            NodeRef::Block(_) | NodeRef::Stmt(_) | NodeRef::Pat(_) => {
                self.walk_children(body, node)
            }
        };
        changed |= match node {
            NodeRef::Expr(e) => self.reduce_local(&mut BodySink { body }, e),
            NodeRef::Block(b) => self.reduce_local_block(&mut BodySink { body }, b),
            NodeRef::Stmt(_) | NodeRef::Pat(_) => false,
        };
        changed
    }

    /// The children of an expression, with the two the generic walk must not
    /// hand over as-is.
    ///
    /// A `Match` arm reduces under the bindings its own pattern makes, so each
    /// is walked in its own scope. An `Assign` target names storage rather than
    /// a value, so it is not walked at all: a literal cannot stand where the
    /// program writes. Only the receiver it projects out of is descended into.
    fn reduce_children(&mut self, body: &mut Body, e: ExprId) -> bool {
        match &body.exprs[e].kind {
            ExprKind::Match {
                expr: scrutinee,
                arms,
            } => {
                let scrutinee = *scrutinee;
                let arm_data: Vec<(Option<Operand>, PatId, Operand)> =
                    arms.iter().map(|a| (a.guard, a.pattern, a.body)).collect();
                let mut changed = self.reduce_in_place_operand(body, scrutinee);
                for (guard, pattern, arm_body) in arm_data {
                    let binds = self.arm_bindings(body, scrutinee, pattern);
                    let scope = self.enter_arm(&binds);
                    if let Some(g) = guard {
                        changed |= self.reduce_in_place_operand(body, g);
                    }
                    changed |= self.reduce_in_place_operand(body, arm_body);
                    self.leave_arm(scope);
                }
                changed
            }
            ExprKind::Assign { target, value } => {
                let (target, value) = (*target, *value);
                let mut changed = self.reduce_in_place_operand(body, value);
                let receiver = match &body.exprs[target].kind {
                    ExprKind::FieldAccess { expr: inner, .. }
                    | ExprKind::Index { expr: inner, .. } => Some(*inner),
                    _ => None,
                };
                if let Some(receiver) = receiver {
                    changed |= self.reduce_in_place_operand(body, receiver);
                }
                changed
            }
            // A container written as a literal has its backing cut to the
            // length, so a read of the backing itself would see the cut
            // capacity. The receiver keeps its node; only what it reads reduces.
            ExprKind::FieldAccess {
                expr: Operand::Expr(receiver),
                field_index,
                ..
            } if *field_index == SeqField::Backing.index()
                && self
                    .type_table
                    .is_seq_container(body.exprs[*receiver].type_id) =>
            {
                let receiver = *receiver;
                self.reduce_children(body, receiver)
            }
            _ => self.walk_children(body, NodeRef::Expr(e)),
        }
    }

    /// The snapshot is needed because the reduction mutates the body the
    /// callback borrows. Its own `Vec` rather than a threaded frame stack: this
    /// walk runs only where `niri` const-evaluates, which no compile profile
    /// puts on the allocator's hot list, and threading one would reach five
    /// signatures.
    fn walk_children(&mut self, body: &mut Body, node: NodeRef) -> bool {
        let mut children = Vec::new();
        body.for_each_child(node, |c| children.push(c));
        let mut changed = false;
        for child in children {
            changed |= self.reduce_in_place_node(body, child);
        }
        changed
    }

    /// Reduce an operand in place: a no-op (`false`) for a promoted pure value
    /// (already reduced), else reduce the skeleton subtree.
    fn reduce_in_place_operand(&mut self, body: &mut Body, op: Operand) -> bool {
        op.as_expr().is_some_and(|e| self.reduce_in_place(body, e))
    }

    /// Project `e` to a lattice, assuming its children are already reduced (the
    /// const-fold visitor walks bottom-up): `try_fold` sees folded children
    /// directly, and a non-foldable node falls through to `expr_to_lattice`.
    pub fn reduce_to_lattice(&self, body: &Body, e: ExprId) -> Lattice {
        match self.try_fold(body, e) {
            Lattice::Unevaluated => self.expr_to_lattice(body, e),
            other => other,
        }
    }

    /// Collapse an `if` with a constant condition or equal arms.
    fn rewrite_if_expr_via<S: EditSink>(&mut self, sink: &mut S, e: ExprId) -> bool {
        let (condition, then_branch, else_branch) = match &sink.body().exprs[e].kind {
            ExprKind::If {
                condition,
                then_branch,
                else_branch,
            } => (*condition, *then_branch, *else_branch),
            _ => return false,
        };
        if let Lattice::Const(Value::Bool(taken)) = self.operand_to_lattice(sink.body(), condition)
        {
            let chosen = if taken {
                Some(then_branch)
            } else {
                else_branch
            };
            if let Some(branch) = chosen {
                self.shed_markers(sink, NodeRef::Block(branch));
            }
            splice_chosen_if_branch(sink, e, taken, then_branch, else_branch);
            return true;
        }
        let Some(else_branch) = else_branch else {
            return false;
        };
        let (Lattice::Const(then_value), Lattice::Const(else_value)) = (
            self.block_lattice(sink.body(), then_branch),
            self.block_lattice(sink.body(), else_branch),
        ) else {
            return false;
        };
        collapse_bool_arms(sink, e, condition, &then_value, &else_value)
            || collapse_equal_arms(sink, e, condition, then_value, else_value)
    }

    /// Replace a `Switch` whose scrutinee is constant with the block it
    /// dispatches to. `match_to_switch` runs before the inliner, so a call site's
    /// constant reaches a callee's scrutinee only once the switch is built.
    fn rewrite_switch_expr_via<S: EditSink>(&mut self, sink: &mut S, e: ExprId) -> bool {
        let ExprKind::Switch {
            scrutinee,
            min_value,
            table,
            arms,
            default,
        } = &sink.body().exprs[e].kind
        else {
            return false;
        };
        let Lattice::Const(value) = self.operand_to_lattice(sink.body(), *scrutinee) else {
            return false;
        };
        let taken = switch_key(&value)
            .and_then(|key| key.checked_sub(*min_value))
            .and_then(|offset| usize::try_from(offset).ok())
            .and_then(|offset| table.get(offset).copied().flatten())
            .map_or(*default, |arm| arms[arm]);
        self.shed_markers(sink, NodeRef::Block(taken));
        let ty = sink.body().exprs[e].type_id;
        sink.replace_kind(e, ExprKind::plain_block(taken, ty, "switch_arm"));
        true
    }

    /// Collapse a `match` with a constant scrutinee or a bool-discriminator
    /// shape.
    ///
    /// A constant scrutinee decides the whole rewrite: the arm it picks is the
    /// only sound one, so failing to pick it rules out the other collapses too.
    fn rewrite_match_expr_via<S: EditSink>(&mut self, sink: &mut S, e: ExprId) -> bool {
        let ExprKind::Match {
            expr: scrutinee,
            arms,
        } = &sink.body().exprs[e].kind
        else {
            return false;
        };
        if arms.is_empty() {
            return false;
        }
        let (scrutinee, arms) = (*scrutinee, ArmParts::of(arms));
        if let Lattice::Const(scrutinee_value) = self.operand_to_lattice(sink.body(), scrutinee) {
            return self.splice_chosen_match_arm(sink, e, &scrutinee_value, &arms);
        }
        rewrite_bool_discriminator(sink, e, scrutinee, &arms)
            || self.collapse_equal_match_arms(sink, e, scrutinee, &arms)
    }

    /// Replace the `match` with the arm a constant scrutinee selects, wrapped in
    /// a block.
    ///
    /// A guard is only meaningful with the arm's bindings in scope, and an
    /// undecided one may still be taken, leaving every later arm unreachable.
    /// Splicing also strips the pattern, so an arm whose body still reads a
    /// binding is left alone rather than left dangling.
    fn splice_chosen_match_arm<S: EditSink>(
        &mut self,
        sink: &mut S,
        e: ExprId,
        scrutinee_value: &Value,
        arms_data: &[ArmParts],
    ) -> bool {
        let mut chosen: Option<(&ArmParts, PatBindings)> = None;
        for arm in arms_data {
            let mut binds = PatBindings::new();
            match self.pattern_matches(sink.body(), scrutinee_value, arm.pattern, &mut binds) {
                PatternMatch::No => continue,
                PatternMatch::Unknown => return false,
                PatternMatch::Yes => {}
            }
            match arm.guard {
                None => {}
                Some(g) => match self.guard_under_bindings(sink.body(), g, &binds) {
                    Some(true) => {}
                    Some(false) => continue,
                    None => return false,
                },
            }
            chosen = Some((arm, binds));
            break;
        }
        let Some((arm, binds)) = chosen else {
            return false;
        };
        let body_op = arm.body;
        if operand_reads_any_local(sink.body(), body_op, &binds) {
            return false;
        }
        // Splicing keeps the body and drops the guard, which is sound only while
        // the guard is a test. A nested pattern lowers its sub-bindings into one
        // (`… && { let x = p.end.x; true }`), and dropping that leaves the body
        // reading a local nothing binds any more.
        if arm
            .guard
            .is_some_and(|g| guard_bindings_escape(sink.body(), g, body_op))
        {
            return false;
        }
        let span = match body_op {
            Operand::Expr(ex) => {
                self.shed_markers(sink, NodeRef::Expr(ex));
                sink.body().exprs[ex].span
            }
            Operand::Value(_) => arm.span,
        };
        let stmt = sink.alloc_stmt(StmtKind::Expr(body_op), span);
        let block = sink.alloc_block(vec![stmt], span);
        let ty = sink.body().exprs[e].type_id;
        sink.replace_kind(e, ExprKind::plain_block(block, ty, "arm"));
        true
    }

    /// Every arm constant and equal makes the `match` denote that constant,
    /// once the scrutinee is one the rewrite may delete. A promoted
    /// `Operand::Value` scrutinee is itself a constant.
    fn collapse_equal_match_arms<S: EditSink>(
        &mut self,
        sink: &mut S,
        e: ExprId,
        scrutinee: Operand,
        arms_data: &[ArmParts],
    ) -> bool {
        if !is_discardable_operand(sink.body(), scrutinee) {
            return false;
        }
        if arms_data.iter().any(|a| a.guard.is_some()) {
            return false;
        }
        if !is_provably_exhaustive(sink.body(), ArmParts::coverage(arms_data)) {
            return false;
        }
        let mut common: Option<Value> = None;
        for arm in arms_data {
            let Lattice::Const(v) = self.operand_to_lattice(sink.body(), arm.body) else {
                return false;
            };
            match common {
                None => common = Some(v),
                Some(ref c) if !c.denotes_same(&v) => return false,
                Some(_) => {}
            }
        }
        sink.replace_with_value(e, common.expect("at least one arm"))
    }
}

/// The parts of a match arm the rewrites read, lifted out of the body so the
/// sink can be borrowed mutably while they are consulted.
pub(super) struct ArmParts {
    guard: Option<Operand>,
    pattern: PatId,
    body: Operand,
    span: Span,
}

impl ArmParts {
    fn of(arms: &[ArmData]) -> Vec<Self> {
        arms.iter()
            .map(|a| Self {
                guard: a.guard,
                pattern: a.pattern,
                body: a.body,
                span: a.span,
            })
            .collect()
    }

    /// What [`is_provably_exhaustive`] asks of each arm.
    fn coverage(arms: &[Self]) -> impl Iterator<Item = (Option<Operand>, PatId)> + '_ {
        arms.iter().map(|a| (a.guard, a.pattern))
    }
}

/// Rewrite `match X { Case => true, _ => false }` to the equality test it is.
/// The scrutinee moves inside the synthesised `Binary`, and the `Match` node
/// keeps its own span — only its kind is replaced.
fn rewrite_bool_discriminator<S: EditSink>(
    sink: &mut S,
    e: ExprId,
    scrutinee: Operand,
    arms_data: &[ArmParts],
) -> bool {
    let Some(replacement) = try_match_bool_discriminator(sink.body(), arms_data) else {
        return false;
    };
    let right = sink.alloc_expr(
        ExprKind::EnumConstruct {
            enum_type: replacement.enum_type,
            case_index: replacement.case_index,
            case_name: replacement.case_name,
        },
        replacement.enum_type,
        replacement.span,
    );
    sink.replace_kind(
        e,
        ExprKind::Binary {
            left: scrutinee,
            op: NirBinaryOp::Eq,
            right: right.into(),
        },
    );
    true
}

/// The key a `Switch` table is indexed by for `value`, as `match_to_switch`
/// keys its patterns: an integer, `char` or enum by value. An unsigned value
/// past `i64::MAX` has no key, so it takes the default.
fn switch_key(value: &Value) -> Option<i64> {
    match value {
        Value::Int { value, prim } => {
            let wide = int_value_as_i128(*value, *prim).expect("a Switch keys an integer");
            i64::try_from(wide).ok()
        }
        Value::Char(c) => Some(i64::from(u32::from(*c))),
        _ => unreachable!("a Switch scrutinee is an integer, a char or an enum"),
    }
}

/// Replace the `if` with the branch its constant condition chooses. A missing
/// `else` evaluates to unit, whose skeleton form is an empty block — the unit
/// value has no node.
fn splice_chosen_if_branch<S: EditSink>(
    sink: &mut S,
    e: ExprId,
    taken: bool,
    then_branch: BlockId,
    else_branch: Option<BlockId>,
) {
    let ExprNode { span, type_id, .. } = sink.body().exprs[e];
    let block = match (taken, else_branch) {
        (true, _) => then_branch,
        (false, Some(eb)) => eb,
        (false, None) => sink.alloc_block(Vec::new(), span),
    };
    sink.replace_kind(e, ExprKind::plain_block(block, type_id, "branch"));
}

/// `if c { true } else { false }` ≡ `c`, and the mirrored form ≡ `!c`. Splicing
/// the condition in needs its skeleton node — a promoted value has none to
/// clone.
fn collapse_bool_arms<S: EditSink>(
    sink: &mut S,
    e: ExprId,
    condition: Operand,
    then_value: &Value,
    else_value: &Value,
) -> bool {
    let (Value::Bool(then_bool), Value::Bool(else_bool)) = (then_value, else_value) else {
        return false;
    };
    if then_bool == else_bool {
        return false;
    }
    if *then_bool {
        let Some(cond_e) = condition.as_expr() else {
            return false;
        };
        let cond_kind = sink.body().exprs[cond_e].kind.clone();
        sink.replace_kind(e, cond_kind);
    } else {
        sink.replace_kind(
            e,
            ExprKind::Unary {
                op: NirUnaryOp::Not,
                expr: condition,
            },
        );
    }
    true
}

/// Two equal constant arms make the `if` denote that constant, once the
/// condition is one the rewrite may delete.
fn collapse_equal_arms<S: EditSink>(
    sink: &mut S,
    e: ExprId,
    condition: Operand,
    then_value: Value,
    else_value: Value,
) -> bool {
    if !then_value.denotes_same(&else_value) {
        return false;
    }
    if !is_discardable_operand(sink.body(), condition) {
        return false;
    }
    sink.replace_with_value(e, then_value)
}

/// The locals a match-arm guard declares. Non-empty means the guard is more
/// than a test: this lowering puts a nested pattern's sub-bindings inside it,
/// and the arm body reads them, so neither folding it to its value nor
/// splicing the arm without it preserves the program.
///
/// A promoted guard is a pure value, so it declares nothing.
fn guard_bound_locals(body: &Body, guard: Operand) -> LocalIndexSet {
    let mut locals = LocalIndexSet::default();
    if let Some(g) = guard.as_expr() {
        body.for_each_node_under(NodeRef::Expr(g), |node| {
            if let NodeRef::Stmt(_) = node {
                locals.extend(body.bound_local(node));
            }
        });
    }
    locals
}

/// Whether `guard` is more than a test — see [`guard_bound_locals`].
pub(crate) fn guard_declares_locals(body: &Body, guard: Operand) -> bool {
    !guard_bound_locals(body, guard).is_empty()
}

/// Whether `guard` binds a local that `body_op` reads — the locals a nested
/// pattern's sub-bindings occupy, which only the guard declares.
fn guard_bindings_escape(body: &Body, guard: Operand, body_op: Operand) -> bool {
    let bound = guard_bound_locals(body, guard);
    !bound.is_empty() && operand_reads_any_of(body, body_op, &bound)
}

/// Whether the subtree under `op` reads any of the locals `binds` binds.
pub(super) fn operand_reads_any_local(body: &Body, op: Operand, binds: &PatBindings) -> bool {
    let locals: LocalIndexSet = binds.iter().map(|(bound, _)| *bound).collect();
    operand_reads_any_of(body, op, &locals)
}

/// Whether the subtree under `op` reads any of `locals`, in either form: a
/// skeleton `Local` node, or a promoted operand that extracts back to one.
fn operand_reads_any_of(body: &Body, op: Operand, locals: &LocalIndexSet) -> bool {
    match op {
        Operand::Expr(e) => body
            .find_in_nodes_under(NodeRef::Expr(e), |node| {
                node_reads_any_of(body, node, locals).then_some(())
            })
            .is_some(),
        Operand::Value(_) => value_reads_any_of(body, op, locals),
    }
}

/// Whether `node` itself, its children aside, reads any of `locals`. A promoted
/// operand reads its local just as a skeleton `Local` does.
fn node_reads_any_of(body: &Body, node: NodeRef, locals: &LocalIndexSet) -> bool {
    if let NodeRef::Expr(e) = node
        && let ExprKind::Local { index, .. } = &body.exprs[e].kind
        && locals.contains(index)
    {
        return true;
    }
    let mut found = false;
    body.for_each_operand(node, |op| {
        found = found || value_reads_any_of(body, op, locals);
    });
    found
}

fn value_reads_any_of(body: &Body, op: Operand, locals: &LocalIndexSet) -> bool {
    let Some(v) = op.as_value() else {
        return false;
    };
    let mut opaque = LocalIndexSet::default();
    body.values.collect_opaque_locals(v, &mut opaque);
    opaque.iter().any(|l| locals.contains(l))
}

/// Simplify a short-circuit one operand already decides. The neutral element
/// keeps the other operand (`true && x` / `false || x` — and their mirrors —
/// become `x`); the absorbing element becomes the result (`false && x` /
/// `true || x` become `false` / `true`).
///
/// A fully-constant short-circuit is left to the const-fold path, which has a
/// value to promote.
pub(super) fn rewrite_short_circuit_via<S: EditSink>(sink: &mut S, e: ExprId) -> bool {
    if let Some(absorbing) = absorbing_short_circuit(sink.body(), e) {
        return sink.replace_with_value(e, Value::Bool(absorbing));
    }
    let body = sink.body();
    let keep: Operand = match &body.exprs[e].kind {
        ExprKind::Binary { left, op, right } => {
            let (left, op, right) = (*left, *op, *right);
            let Some(neutral) = op.bool_identity() else {
                return false;
            };
            if operand_bool(body, left) == Some(neutral) {
                right
            } else if operand_bool(body, right) == Some(neutral) {
                left
            } else {
                return false;
            }
        }
        _ => return false,
    };
    // The surviving side may be promoted, and then there is no node to move
    // into `e` — the slot takes the value instead.
    match keep {
        Operand::Expr(keep_e) => {
            sink.become_expr(e, keep_e);
            true
        }
        Operand::Value(v) => sink.redirect_to_value(e, v),
    }
}

/// Drop an integer operand that is its operator's neutral element, keeping the
/// other one: `x + 0`, `x - 0`, `x * 1`, `x / 1`, `x | 0`, `x ^ 0`, `x << 0`,
/// `x >> 0`, and the commutative mirrors.
///
/// Integers only: `x + 0.0` is `+0.0` rather than `x` when `x` is `-0.0`. Both
/// operands run either way, so unlike a short-circuit nothing here has to be
/// discardable — a promoted constant is all that is dropped.
pub(super) fn rewrite_arith_identity_via<S: EditSink>(sink: &mut S, e: ExprId) -> bool {
    let body = sink.body();
    let ExprKind::Binary { left, op, right } = &body.exprs[e].kind else {
        return false;
    };
    let (left, op, right) = (*left, *op, *right);
    let keep = if operand_int(body, right).is_some_and(|n| neutral_int(op, n, Side::Right)) {
        left
    } else if operand_int(body, left).is_some_and(|n| neutral_int(op, n, Side::Left)) {
        right
    } else {
        return false;
    };
    match keep {
        Operand::Expr(keep_e) => {
            sink.become_expr(e, keep_e);
            true
        }
        Operand::Value(v) => sink.redirect_to_value(e, v),
    }
}

/// The value a short-circuit collapses to when one operand is its absorbing
/// element — `true` for `||`, `false` for `&&`. `None` unless the *other*
/// operand is discardable: `x || true` still evaluates `x` first, so deleting
/// it is only sound when it can neither trap nor be observed.
pub(super) fn absorbing_short_circuit(body: &Body, e: ExprId) -> Option<bool> {
    let ExprKind::Binary { left, op, right } = &body.exprs[e].kind else {
        return None;
    };
    let (left, op, right) = (*left, *op, *right);
    let absorbing = match op {
        NirBinaryOp::Or | NirBinaryOp::BitOr => true,
        NirBinaryOp::And | NirBinaryOp::BitAnd => false,
        _ => return None,
    };
    let discarded = if operand_bool(body, left) == Some(absorbing) {
        right
    } else if operand_bool(body, right) == Some(absorbing) {
        left
    } else {
        return None;
    };
    is_discardable_operand(body, discarded).then_some(absorbing)
}

/// Whether `e` can be deleted outright: side-effect-free, and trap-free on top
/// of that.
///
/// A `FieldAccess` is excluded even though nothing observes it: a field read
/// traps on a null reference, and deleting one erases a trap the program is
/// entitled to observe. A `Cast` is total, so it goes with its operand.
pub(super) fn is_discardable(body: &Body, e: ExprId) -> bool {
    match &body.exprs[e].kind {
        ExprKind::Local { .. } => true,
        ExprKind::Binary { left, op, right } => {
            !op.may_trap()
                && is_discardable_operand(body, *left)
                && is_discardable_operand(body, *right)
        }
        ExprKind::Unary { op, expr: inner } => {
            !op.may_trap() && is_discardable_operand(body, *inner)
        }
        ExprKind::Cast { expr: inner, .. } => is_discardable_operand(body, *inner),
        _ => false,
    }
}

/// Operand form of [`is_discardable`]. A promoted value is pure, and
/// discardable unless it traps.
pub(super) fn is_discardable_operand(body: &Body, op: Operand) -> bool {
    match op {
        Operand::Expr(e) => is_discardable(body, e),
        Operand::Value(v) => !body.values.may_trap(v),
    }
}

/// The shapes whose fold consumes what produced the value: a call body run to
/// completion, a region run as a frame. Rewriting one replaces the node with a
/// kind no rewrite matches again, so re-materializing cannot ping the worklist
/// forever — and the value is worth memoizing, since a revisit would otherwise
/// run the body again.
fn consumes_its_source(kind: &ExprKind) -> bool {
    matches!(kind, ExprKind::Call { .. } | ExprKind::LabeledBlock { .. })
}

/// Charge `budget` one per operand writing `value` would place, failing as soon
/// as it runs out.
fn charge_leaves(value: &Value, type_table: &TypeTable, budget: &mut usize) -> Option<()> {
    // The operand this value becomes wherever it sits; a composite also holds
    // the operands under it.
    *budget = budget.checked_sub(1)?;
    match value {
        Value::Aggregate { type_id, fields } => {
            // A container is charged what `write_container` places: its length
            // and its backing array beside the struct above, and the backing cut
            // to that length. Capacity is never written, so a barely-filled
            // buffer must not be priced by how big it was opened.
            if let Some((_, backing_type, live)) = container_backing(value, *type_id, type_table) {
                *budget = budget.checked_sub(2)?;
                return charge_elements(backing_type, live, type_table, budget);
            }
            for (_, field) in fields.iter() {
                charge_leaves(field, type_table, budget)?;
            }
            Some(())
        }
        Value::Seq { type_id, elements } => charge_elements(*type_id, elements, type_table, budget),
        Value::Variant { payload, .. } => match payload.as_deref() {
            Some(payload) => charge_leaves(payload, type_table, budget),
            None => Some(()),
        },
        _ => Some(()),
    }
}

/// Charge the operands inside an array literal — none where they pack into the
/// single `PackedArray` the array becomes however long it is.
fn charge_elements(
    type_id: TypeId,
    elements: &[Value],
    type_table: &TypeTable,
    budget: &mut usize,
) -> Option<()> {
    if matches!(type_table.get(type_id), ResolvedType::BuiltinArray(_))
        && type_table.packed_element(type_id).is_some()
    {
        return Some(());
    }
    for element in elements {
        charge_leaves(element, type_table, budget)?;
    }
    Some(())
}

/// A sequence container's length, its backing type, and the elements the length
/// keeps. Capacity past it is not observable, so nothing writes or prices it.
/// `None` for anything else, which is a plain aggregate.
///
/// `Value::Int` holds the sign-extended bit pattern, so a negative length reads
/// as a huge `u64` until it is decoded at its own width.
fn container_backing<'v>(
    value: &'v Value,
    type_id: TypeId,
    type_table: &TypeTable,
) -> Option<(&'v Value, TypeId, &'v [Value])> {
    if !type_table.is_seq_container(type_id) {
        return None;
    }
    let length = value.field(SeqField::Len.index())?;
    let (used, PrimitiveType::I32) = length.as_int()? else {
        return None;
    };
    let Value::Seq {
        type_id: backing,
        elements,
    } = value.field(SeqField::Backing.index())?
    else {
        return None;
    };
    Some((
        length,
        *backing,
        elements.get(..usize::try_from(used as i32).ok()?)?,
    ))
}

/// The operands a struct literal of `type_id` already holds, in `field_index`
/// order. `None` when `existing` is not one, which makes every slot fresh.
fn existing_fields(
    body: &Body,
    existing: Option<Operand>,
    type_id: TypeId,
) -> Option<Vec<Option<Operand>>> {
    let ExprKind::StructLiteral {
        struct_type,
        fields,
        ..
    } = &body.exprs[existing?.as_expr()?].kind
    else {
        return None;
    };
    if *struct_type != type_id {
        return None;
    }
    let mut slots = vec![None; fields.len()];
    for field in fields {
        *slots.get_mut(field.field_index as usize)? = Some(field.value);
    }
    Some(slots)
}

/// Whether `e` declares a local that something outside `e` reads. Folding `e`
/// drops the declaration, and drop elaboration reads a block's locals after
/// the block it binds ahead.
fn binds_local_read_outside(body: &Body, e: ExprId, value: &Value) -> bool {
    let mut declared = LocalIndexSet::default();
    body.for_each_node_under(NodeRef::Expr(e), |node| {
        declared.extend(body.bound_local(node));
    });
    if declared.is_empty() {
        return false;
    }
    read_outside(body, e, Some(value), &declared, Dropped::Declarations)
}

/// What folding a node takes away from the locals something outside it names.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Dropped {
    /// Their `let`s, so an assignment to one misses its declaration as a read
    /// does.
    Declarations,
    /// Only the values written to them, so an assignment to one is no read, and
    /// a read after it does not see what was dropped.
    Writes,
}

/// The local that `e`, an assignment to a whole local, writes, with the node
/// naming it.
fn assigned_local(body: &Body, e: ExprId) -> Option<(u32, ExprId)> {
    let ExprKind::Assign { target, .. } = &body.exprs[e].kind else {
        return None;
    };
    Some((named_local(body, Operand::Expr(*target))?, *target))
}

/// Whether something outside `e` reads one of `locals`, as
/// [`reads_live_outside`] judges a read. `value` is what `e` folds to,
/// where that is known.
///
/// A match guard folding to `false` makes its arm body dead, so the body's
/// reads do not count.
pub(super) fn read_outside(
    body: &Body,
    e: ExprId,
    value: Option<&Value>,
    locals: &LocalIndexSet,
    dropped: Dropped,
) -> bool {
    let mut path = Vec::new();
    let root = NodeRef::Block(body.root());
    // An edit earlier in the walk may have detached `e`, and nothing the body
    // runs reads what a detached node binds or writes.
    if !path_to(body, root, NodeRef::Expr(e), &mut path) {
        return false;
    }
    let mut skip = vec![NodeRef::Expr(e)];
    if matches!(value, Some(Value::Bool(false)))
        && let [.., NodeRef::Expr(parent), _] = path[..]
        && let ExprKind::Match { arms, .. } = &body.exprs[parent].kind
        && let Some(arm) = arms.iter().find(|a| a.guard == Some(Operand::Expr(e)))
        && let Operand::Expr(arm_body) = arm.body
    {
        skip.push(NodeRef::Expr(arm_body));
    }
    reads_live_outside(body, root, &skip, &path, locals, dropped)
}

/// Push the nodes from `node` down to `target`, reporting whether `target`
/// lies under `node`.
fn path_to(body: &Body, node: NodeRef, target: NodeRef, path: &mut Vec<NodeRef>) -> bool {
    path.push(node);
    if node == target {
        return true;
    }
    let mut found = false;
    body.for_each_child(node, |c| {
        found = found || path_to(body, c, target, path);
    });
    if !found {
        path.pop();
    }
    found
}

/// Whether a node under `node`, outside every `skip`, reads one of `live`
/// before a `let` rebinds it or, where only writes are `dropped`, an assignment
/// replaces it. Either hides the rest of its block, except where the folded
/// node, the end of `path`, comes later in that block: a read after it reads
/// what the node declared or wrote.
fn reads_live_outside(
    body: &Body,
    node: NodeRef,
    skip: &[NodeRef],
    path: &[NodeRef],
    live: &LocalIndexSet,
    dropped: Dropped,
) -> bool {
    if skip.contains(&node) {
        return false;
    }
    let overwritten = |e| match dropped {
        Dropped::Declarations => None,
        Dropped::Writes => assigned_local(body, e),
    };
    if let NodeRef::Block(block) = node {
        let stmts = &body.blocks[block].stmts;
        let folded_at = stmts.iter().position(|s| path.contains(&NodeRef::Stmt(*s)));
        let mut live = live.clone();
        for (i, &s) in stmts.iter().enumerate() {
            let stmt = NodeRef::Stmt(s);
            if reads_live_outside(body, stmt, skip, path, &live, dropped) {
                return true;
            }
            let replaced = match &body.stmts[s].kind {
                StmtKind::Expr(Operand::Expr(e)) => overwritten(*e).map(|(local, _)| local),
                _ => body.bound_local(stmt),
            };
            if let Some(local) = replaced
                && folded_at.is_none_or(|at| i > at)
            {
                live.swap_remove(&local);
                if live.is_empty() {
                    return false;
                }
            }
        }
        return false;
    }
    let target = match node {
        NodeRef::Expr(e) => overwritten(e).map(|(_, target)| NodeRef::Expr(target)),
        NodeRef::Stmt(_) | NodeRef::Block(_) | NodeRef::Pat(_) => None,
    };
    let mut found = node_reads_any_of(body, node, live);
    body.for_each_child(node, |c| {
        found =
            found || (Some(c) != target && reads_live_outside(body, c, skip, path, live, dropped));
    });
    found
}

/// Whether anything inside `block` binds `local` — storage the block opened, as
/// against a local it read from outside.
fn block_binds_local(body: &Body, block: BlockId, local: u32) -> bool {
    body.find_in_nodes_under(NodeRef::Block(block), |node| {
        body.binds_local(node, local).then_some(())
    })
    .is_some()
}

/// The operand `previous` holds at `index`, or `None` where it holds none.
fn slot_at(previous: &Option<Vec<Option<Operand>>>, index: usize) -> Option<Operand> {
    previous.as_ref()?.get(index).copied().flatten()
}

/// Whether `previous` already spells `written`, so the node holding it stands.
fn already_holds(
    previous: &Option<Vec<Option<Operand>>>,
    written: impl IntoIterator<Item = Operand>,
) -> bool {
    previous
        .as_ref()
        .is_some_and(|p| p.iter().copied().eq(written.into_iter().map(Some)))
}

/// The operands a positional literal already holds. `None` when `existing` is
/// not one.
fn existing_elements(body: &Body, existing: Option<Operand>) -> Option<Vec<Option<Operand>>> {
    let (ExprKind::ArrayLiteral { elements } | ExprKind::TupleLiteral { elements }) =
        &body.exprs[existing?.as_expr()?].kind
    else {
        return None;
    };
    Some(elements.iter().copied().map(Some).collect())
}

/// The boolean value of an operand: a promoted `ValueKind::Bool` in the pool.
/// `None` for any other operand.
pub(super) fn operand_bool(body: &Body, op: Operand) -> Option<bool> {
    match body.values.kind(op.as_value()?) {
        ValueKind::Bool(b) => Some(*b),
        _ => None,
    }
}

/// The integer value of an operand: a promoted `ValueKind::Int` in the pool.
/// A float is a different kind, which is what keeps [`neutral_int`] off them.
fn operand_int(body: &Body, op: Operand) -> Option<u64> {
    match body.values.kind(op.as_value()?) {
        ValueKind::Int(n, _) => Some(*n),
        _ => None,
    }
}

/// Recognize `match X { Case => true, _ => false }` as an equality test.
pub(super) fn try_match_bool_discriminator(
    body: &Body,
    arms: &[ArmParts],
) -> Option<EnumEqReplacement> {
    let [yes_arm, no_arm] = arms else {
        return None;
    };
    if yes_arm.guard.is_some() || no_arm.guard.is_some() {
        return None;
    }
    if !matches!(body.pats[no_arm.pattern].kind, PatKind::Wildcard) {
        return None;
    }
    if operand_bool(body, yes_arm.body) != Some(true) {
        return None;
    }
    if operand_bool(body, no_arm.body) != Some(false) {
        return None;
    }
    let PatKind::Enum {
        enum_type,
        case_name,
        case_index,
    } = &body.pats[yes_arm.pattern].kind
    else {
        return None;
    };
    Some(EnumEqReplacement {
        enum_type: *enum_type,
        case_index: *case_index,
        case_name: case_name.clone(),
        span: yes_arm.span,
    })
}

/// The comparison [`try_match_bool_discriminator`] recognised, less the
/// scrutinee, which the caller plugs in.
///
/// Enums only. A `PatKind::Variant` would need the variant decl's case list to
/// synthesise its `VariantTest`, and the pattern does not carry it.
pub(super) struct EnumEqReplacement {
    enum_type: TypeId,
    case_index: u32,
    case_name: String,
    span: Span,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nir_arena::{BlockNode, ExprNode, StmtNode};
    use crate::niri::BodySink;
    use crate::primitive::PrimitiveType;
    use crate::token::Span;

    /// `20 + 22`, as the two pooled operands the skeleton carries.
    fn add_body(left: u64, right: u64) -> (Body, ExprId) {
        let mut body = Body::empty();
        let l = body
            .values
            .alloc_unshared(ValueKind::Int(left, TypeTable::I32), TypeTable::I32);
        let r = body
            .values
            .alloc_unshared(ValueKind::Int(right, TypeTable::I32), TypeTable::I32);
        let e = body.exprs.push(ExprNode {
            kind: ExprKind::Binary {
                left: Operand::Value(l),
                op: NirBinaryOp::Add,
                right: Operand::Value(r),
            },
            type_id: TypeTable::I32,
            span: Span::default(),
        });
        let stmt = body.stmts.push(StmtNode {
            kind: StmtKind::Expr(Operand::Expr(e)),
            span: Span::default(),
        });
        body.push_root(BlockNode {
            stmts: vec![stmt],
            span: Span::default(),
        });
        (body, e)
    }

    fn int(value: u64) -> Value {
        Value::Int {
            value,
            prim: PrimitiveType::I32,
        }
    }

    /// A short circuit decides the same way in either tier. `false && x` is
    /// `false` however unevaluable `x` is, and the pool holds that `Binary`
    /// verbatim: `binary_folded` folds the neutral identities, not the
    /// absorbing ones. Evaluating a promoted operand by rules of its own is how
    /// this answered `Unevaluated` where the skeleton answered `Const(false)`.
    #[test]
    fn a_short_circuit_decides_in_the_pool_too() {
        let table = TypeTable::new();
        let interp = Interpreter::new(&table);
        let mut body = Body::empty();

        let never = body.values.fresh_opaque();
        body.values.set_type(never, TypeTable::BOOL);
        assert_eq!(
            interp.value_to_lattice_for_test(&body, never),
            Lattice::Unevaluated,
            "the right operand has to be unevaluable for the test to mean anything"
        );

        for (op, konst, expected) in [
            (NirBinaryOp::And, false, false),
            (NirBinaryOp::Or, true, true),
        ] {
            let lhs = body.values.bool(konst);
            body.values.set_type(lhs, TypeTable::BOOL);
            let v = body.values.binary(op, lhs, never, TypeTable::BOOL);
            body.values.set_type(v, TypeTable::BOOL);
            assert_eq!(
                interp.value_to_lattice_for_test(&body, v),
                Lattice::Const(Value::Bool(expected)),
                "{konst:?} {op:?} <unevaluable>"
            );
        }
    }

    /// A declined fold is remembered whichever backend declined it: the node a
    /// value was folded from does not always survive the rewrite that takes it,
    /// so a later read cannot be asked to recompute.
    #[test]
    fn a_declined_fold_is_remembered() {
        let table = TypeTable::new();
        let mut interp = Interpreter::new(&table);
        let (mut body, e) = add_body(20, 22);

        interp.reduce_local(&mut BodySink { body: &mut body }, e);

        assert_eq!(interp.expr_to_lattice(&body, e), Lattice::Const(int(42)));
    }
}
