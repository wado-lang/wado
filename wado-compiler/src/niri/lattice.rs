//! What an expression denotes. A projection only reads, and every method taking
//! `&self` is load-bearing: the engine walks the same node any number of times,
//! so anything performed here would be performed again — what must happen once
//! belongs to the frame. A reference denotes its referent's value, the engine
//! having no reference values of its own.

use std::sync::Arc;

use crate::compiler_item::SeqField;
use crate::const_eval::{
    MAX_SEQ_ELEMENTS, Value, eval_binary, eval_cast, eval_unary, is_moved_marker, prim_of,
};
use crate::module_source::ModuleSource;
use crate::nir::{NirBinaryOp, NirUnaryOp, builtin_type_args};
use crate::nir_arena::{ArmData, BlockId, Body, ExprId, ExprKind, Operand, PatId, StmtKind};
use crate::nir_value_graph::{ValueId, ValueKind, value_kind_to_const};
use crate::primitive::PrimitiveType;
use crate::tir::{ResolvedType, TypeId};

use super::CtfeBuiltin;
use super::pattern::PatternMatch;
use super::place::named_local;
use super::rewrite::{is_discardable, is_discardable_operand};
use super::{GlobalKey, Interpreter, Lattice, PatBindings, let_ref_global};
use crate::nir_arena::StmtId;

impl Interpreter<'_> {
    /// What an operand denotes: the promoted constant for `Operand::Value`,
    /// else the skeleton subtree's lattice. Promoted pure values live in
    /// `body.values`, so a literal that left the skeleton still folds.
    pub fn operand_to_lattice(&self, body: &Body, op: Operand) -> Lattice {
        match op {
            Operand::Expr(e) => self.expr_to_lattice(body, e),
            Operand::Value(v) => self.value_to_lattice(body, v),
        }
    }

    /// A promoted pure value as a `Lattice`, through the one projection,
    /// [`crate::nir_value_graph::value_kind_to_const`]. A copy here would
    /// silently drop whatever kind it was not taught about.
    #[cfg(test)]
    pub(super) fn value_to_lattice_for_test(&self, body: &Body, v: ValueId) -> Lattice {
        self.value_to_lattice(body, v)
    }

    fn value_to_lattice(&self, body: &Body, v: ValueId) -> Lattice {
        let Some(ty) = body.values.type_of(v) else {
            return Lattice::Unevaluated;
        };
        // An enum case is promoted under the enum's own type, so the pool holds
        // an `i32` that `prim_of` cannot name.
        let prim = prim_of(ty, self.type_table).or_else(|| {
            matches!(self.type_table.get(ty), ResolvedType::Enum { .. })
                .then_some(PrimitiveType::I32)
        });
        if let Some(value) = value_kind_to_const(body.values.kind(v), prim) {
            return Lattice::Const(value);
        }
        // Not a bare constant. A promoted operand holds the computation the
        // skeleton would have held, so it goes to the same rules: `try_fold` for
        // arithmetic, the frame for a local leaf. Stopping at the pool boundary
        // is what leaves a frozen `i * i` unevaluable, and a foldable loop then
        // survives to run time.
        if let ValueKind::Opaque(oid) = body.values.kind(v) {
            return match body.values.opaque_local(*oid) {
                Some(idx) => self.local_lattice(idx),
                None => Lattice::Unevaluated,
            };
        }
        self.try_fold_operand(body, Operand::Value(v))
    }

    /// What a local denotes at this point. An aliased local is read through its
    /// place, never out of `env`; only [`Self::projected_lattice`] resolves one,
    /// unless nothing can write the place, where the reference reads as its
    /// referent's value just as `&place` itself does.
    pub(super) fn local_lattice(&self, idx: u32) -> Lattice {
        if self.frame.holds_place_field(idx, &[]) {
            return Lattice::Unevaluated;
        }
        if let Some((root, path)) = self.frame.place_aliases.get(&idx) {
            if !self.frame.const_views.contains(idx) {
                return Lattice::Unevaluated;
            }
            return self
                .place_value(*root, path)
                .map_or(Lattice::Unevaluated, Lattice::Const);
        }
        self.frame
            .env
            .get(&idx)
            .cloned()
            .unwrap_or(Lattice::Unevaluated)
    }

    /// The global a field read resolves against: a direct `GLOBAL.f`, or a
    /// local bound to `&GLOBAL` earlier in this body.
    fn global_receiver_key(&self, body: &Body, inner: Operand) -> Option<GlobalKey> {
        match inner.as_expr().map(|e| &body.exprs[e].kind)? {
            ExprKind::GlobalVarGet {
                module_source,
                name,
            } => Some((module_source.clone(), name.clone())),
            ExprKind::Local { index, .. } => {
                let (stmt, key) = self.frame.ref_global_aliases.get(index)?;
                debug_assert_eq!(
                    body.stmts
                        .get(*stmt)
                        .and_then(|st| let_ref_global(body, &st.kind)),
                    Some((*index, key.clone())),
                    "ref_global_aliases holds {key:?} for local {index}, but the body being \
                     folded does not bind it there — per-function alias state leaked across a \
                     body boundary (e.g. a CTFE scratch reduction that did not save/clear it)",
                );
                Some(key.clone())
            }
            _ => None,
        }
    }

    /// The lattice of `receiver.field`: the [`GlobalFieldEnv`] entry for a
    /// global receiver, else the field projected out of a constant aggregate
    /// receiver (a literal, an env-bound local, or a CTFE-folded call result).
    ///
    /// The field env wins where it has an answer — it knows fields no
    /// initializer shows, such as the length body globalization records for a
    /// hoisted sequence — and otherwise the receiver's own value decides: the
    /// global's, where a local only refers to one.
    pub(super) fn field_access_lattice(
        &self,
        body: &Body,
        inner: Operand,
        field_index: u32,
        field_name: &str,
    ) -> Lattice {
        let receiver = if let Some(key) = self.global_receiver_key(body, inner) {
            let known = self.global_field(&key, field_name);
            if !matches!(known, Lattice::Unevaluated) {
                return known;
            }
            self.global_lattice(&key.0, &key.1)
        } else if let Some(read) = self.place_field_read(body, inner, Some(field_index)) {
            return read;
        } else {
            self.projected_lattice(body, inner)
        };
        match receiver {
            Lattice::Const(receiver) => receiver
                .field(field_index)
                .cloned()
                .map_or(Lattice::Unevaluated, Lattice::Const),
            Lattice::NonConst => Lattice::NonConst,
            Lattice::Unevaluated => Lattice::Unevaluated,
        }
    }

    /// What a projection's receiver denotes, resolving a frame place alias.
    ///
    /// Reading *through* a reference is what a reference is for, so a field read,
    /// an element read and a deref all reach the place's current value. Reading
    /// the reference *itself* is a different act — it names storage the engine
    /// has no value for — and [`Self::expr_to_lattice`] leaves that
    /// unevaluated, so a rebind or a capture never turns into a copy.
    pub(super) fn projected_lattice(&self, body: &Body, op: Operand) -> Lattice {
        if let Some(read) = self.place_field_read(body, op, None) {
            return read;
        }
        if let Some(index) = named_local(body, op)
            && let Some((root, path)) = self.frame.place_aliases.get(&index)
        {
            return self
                .place_value(*root, path)
                .map_or(Lattice::Unevaluated, Lattice::Const);
        }
        self.operand_to_lattice(body, op)
    }

    /// Read an element out of a constant sequence. An index past the end is
    /// `NonConst`, so the run-time trap survives.
    pub(super) fn index_lattice(&self, body: &Body, receiver: Operand, index: Operand) -> Lattice {
        let (Lattice::Const(receiver), Lattice::Const(index)) = (
            self.projected_lattice(body, receiver),
            self.operand_to_lattice(body, index),
        ) else {
            return Lattice::Unevaluated;
        };
        let Some((index, _)) = index.as_int() else {
            return Lattice::Unevaluated;
        };
        receiver
            .element(index)
            .cloned()
            .map_or(Lattice::NonConst, Lattice::Const)
    }

    /// `Const` only when every element is itself constant, and only up to
    /// [`MAX_SEQ_ELEMENTS`].
    fn seq_lattice(&self, body: &Body, type_id: TypeId, elements: &[Operand]) -> Lattice {
        if elements.len() > MAX_SEQ_ELEMENTS {
            return Lattice::NonConst;
        }
        let mut values = Vec::with_capacity(elements.len());
        for op in elements {
            if self.holds_written_storage(body, *op) {
                return Lattice::NonConst;
            }
            match self.operand_to_lattice(body, *op) {
                Lattice::Const(v) => values.push(v),
                Lattice::NonConst => return Lattice::NonConst,
                Lattice::Unevaluated => return Lattice::Unevaluated,
            }
        }
        Value::seq(type_id, values).map_or(Lattice::NonConst, Lattice::Const)
    }

    /// Whether `op` is a `&mut`: storage its holder shares with every copy of
    /// itself, so what the holder was built with says nothing of what a later
    /// read through it finds.
    fn holds_written_storage(&self, body: &Body, op: Operand) -> bool {
        operand_type(body, op).is_some_and(|ty| self.type_table.is_spelled_mut_ref(ty))
    }

    /// The lattice of a struct / tuple literal: `Const` only when every field
    /// is itself constant, since a partially-known aggregate is not a value the
    /// engine can substitute or compare.
    fn aggregate_lattice(
        &self,
        body: &Body,
        type_id: TypeId,
        fields: impl Iterator<Item = (u32, Operand)>,
    ) -> Lattice {
        let mut values = Vec::new();
        let mut has_non_const = false;
        for (field_index, op) in fields {
            if self.holds_written_storage(body, op) {
                has_non_const = true;
                continue;
            }
            match self.operand_to_lattice(body, op) {
                Lattice::Const(v) => values.push((field_index, v)),
                Lattice::NonConst => has_non_const = true,
                Lattice::Unevaluated => return Lattice::Unevaluated,
            }
        }
        if has_non_const {
            return Lattice::NonConst;
        }
        Lattice::Const(Value::aggregate(type_id, values))
    }

    /// The lattice of a variant construction: the case it names, plus its
    /// payload where it carries one. A payload that is not itself constant
    /// leaves the whole value unknown, as an aggregate field does.
    fn variant_lattice(
        &self,
        body: &Body,
        type_id: TypeId,
        case_index: u32,
        payload: Operand,
    ) -> Lattice {
        if self.holds_written_storage(body, payload) {
            return Lattice::NonConst;
        }
        match self.operand_to_lattice(body, payload) {
            Lattice::Const(v) => Lattice::Const(Value::Variant {
                type_id,
                case_index,
                payload: Some(Arc::new(v)),
            }),
            other => other,
        }
    }

    /// What `project` reads off the variant `inner` denotes, given its case and
    /// payload. A projection it answers `None` for stays unevaluated, as does a
    /// variant the frame does not hold as one.
    fn variant_projection(
        &self,
        body: &Body,
        inner: Operand,
        project: impl FnOnce(u32, Option<&Value>) -> Option<Value>,
    ) -> Lattice {
        match self.projected_lattice(body, inner) {
            Lattice::Const(Value::Variant {
                case_index,
                payload,
                ..
            }) => {
                project(case_index, payload.as_deref()).map_or(Lattice::Unevaluated, Lattice::Const)
            }
            // An enum is a variant whose cases carry nothing, its value the
            // case index `EnumConstruct` denotes.
            Lattice::Const(Value::Int { value, .. }) => {
                let case = u32::try_from(value).expect("an enum case index fits a u32");
                project(case, None).map_or(Lattice::Unevaluated, Lattice::Const)
            }
            // A place moved out of holds `null`, and what drops the variant it
            // held stands behind an `is_moved` test, so this read never runs.
            Lattice::Const(Value::Null) => Lattice::Unevaluated,
            Lattice::Const(other) => unreachable!("a variant operand evaluated to {other:?}"),
            Lattice::Unevaluated => Lattice::Unevaluated,
            Lattice::NonConst => Lattice::NonConst,
        }
    }

    /// An array literal denotes the whole container, not just its elements:
    /// `wir_build` lowers it to `{ backing: array.new_fixed, len: N }`.
    fn array_literal_lattice(&self, body: &Body, type_id: TypeId, elements: &[Operand]) -> Lattice {
        // A raw `Array<T>` — what a `[e0, e1, …]` literal denotes (WEP
        // 2026-08-24) — *is* the sequence. Only the `List<T>`-typed node
        // `optimize::array_literal` materializes wraps it in `{ repr, used }`.
        if matches!(self.type_table.get(type_id), ResolvedType::BuiltinArray(_)) {
            return self.seq_lattice(body, type_id, elements);
        }
        match self.seq_lattice(body, type_id, elements) {
            Lattice::Const(backing) => Lattice::Const(Value::aggregate(
                type_id,
                vec![
                    (SeqField::Backing.index(), backing),
                    (
                        SeqField::Len.index(),
                        Value::Int {
                            value: elements.len() as u64,
                            prim: PrimitiveType::I32,
                        },
                    ),
                ],
            )),
            other => other,
        }
    }

    pub fn expr_to_lattice(&self, body: &Body, e: ExprId) -> Lattice {
        if let Some(v) = self.frame.scratch_folds.get(&e) {
            return Lattice::Const(v.clone());
        }
        let node = &body.exprs[e];
        match &node.kind {
            ExprKind::Local { index, .. } => self.local_lattice(*index),
            ExprKind::FieldAccess {
                expr: inner,
                field_index,
                field_name,
            } => self.field_access_lattice(body, *inner, *field_index, field_name),
            ExprKind::StructLiteral { fields, .. } => self.aggregate_lattice(
                body,
                node.type_id,
                fields.iter().map(|f| (f.field_index, f.value)),
            ),
            ExprKind::TupleLiteral { elements } => self.aggregate_lattice(
                body,
                node.type_id,
                elements
                    .iter()
                    .enumerate()
                    .map(|(i, op)| (u32::try_from(i).expect("tuple arity fits u32"), *op)),
            ),
            ExprKind::ArrayLiteral { elements } => {
                self.array_literal_lattice(body, node.type_id, elements)
            }
            ExprKind::PackedArray(data) => data
                .to_value(node.type_id)
                .map_or(Lattice::NonConst, Lattice::Const),
            // A plain enum case is its discriminant, which is the whole value:
            // an enum carries no payload, so nothing else distinguishes two
            // values of one case.
            ExprKind::EnumConstruct { case_index, .. } => Lattice::Const(Value::Int {
                value: u64::from(*case_index),
                prim: PrimitiveType::I32,
            }),
            ExprKind::VariantConstruct {
                variant_type,
                case_index,
                payload,
                ..
            } => self.variant_lattice(body, *variant_type, *case_index, *payload),
            ExprKind::Index { expr: inner, index } => self.index_lattice(body, *inner, *index),
            ExprKind::VariantTag { expr: inner } => {
                self.variant_projection(body, *inner, |case, _| {
                    Some(Value::Int {
                        value: u64::from(case),
                        prim: PrimitiveType::I32,
                    })
                })
            }
            ExprKind::VariantTest {
                expr: inner,
                case_index: tested,
                ..
            } => {
                self.variant_projection(body, *inner, |case, _| Some(Value::Bool(case == *tested)))
            }
            // A payload read off another case traps, so it stays for the program
            // to run.
            ExprKind::VariantPayload {
                expr: inner,
                case_index: read,
                ..
            } => self.variant_projection(body, *inner, |case, payload| {
                (case == *read).then(|| payload.cloned()).flatten()
            }),
            ExprKind::Call { .. } => self.try_ctfe_builtin_fold(body, e),
            ExprKind::Unary {
                op: NirUnaryOp::Ref | NirUnaryOp::Deref,
                expr: inner,
            } => self.projected_lattice(body, *inner),
            // A cast that converts nothing denotes its operand; a converting
            // one is `try_fold`'s case.
            ExprKind::Cast { expr: inner, .. }
                if operand_type(body, *inner)
                    .is_some_and(|t| self.same_ref_shape(node.type_id, t)) =>
            {
                self.operand_to_lattice(body, *inner)
            }
            ExprKind::GlobalVarGet {
                module_source,
                name,
            } => self.global_lattice(module_source, name),
            // `block_lattice` reads the trailing statement, which is the block's
            // value only where no `break` produces one from further up.
            ExprKind::LabeledBlock { .. } => body
                .unbroken_block(e)
                .map_or(Lattice::Unevaluated, |block| {
                    self.block_lattice(body, block)
                }),
            ExprKind::If {
                condition,
                then_branch,
                else_branch,
            } => {
                let cond = self.operand_to_lattice(body, *condition);
                match cond {
                    Lattice::Const(Value::Bool(true)) => self.block_lattice(body, *then_branch),
                    Lattice::Const(Value::Bool(false)) => match else_branch {
                        Some(eb) => self.block_lattice(body, *eb),
                        None => Lattice::Unevaluated,
                    },
                    _ if !is_discardable_operand(body, *condition) => Lattice::NonConst,
                    _ => {
                        let then_lat =
                            arm_lattice_for_feasible_join(self.block_lattice(body, *then_branch));
                        let else_lat = match else_branch {
                            Some(eb) => {
                                arm_lattice_for_feasible_join(self.block_lattice(body, *eb))
                            }
                            None => Lattice::NonConst,
                        };
                        then_lat.join(else_lat)
                    }
                }
            }
            ExprKind::Match {
                expr: scrutinee,
                arms,
            } => match scrutinee.as_expr() {
                Some(e) => self.match_lattice(body, e, arms),
                None => Lattice::Unevaluated,
            },
            _ => Lattice::Unevaluated,
        }
    }

    /// Fold a `Binary` / `Unary` / `Cast` of constant operands to a value;
    /// `NonConst` (not `Unevaluated`) when the op would trap, so the node
    /// survives.
    ///
    /// A `&` reference is excluded: it denotes its referent rather than
    /// operating on it, and `eval_unary` would bury the referent's own constant
    /// as non-constant.
    pub fn try_fold(&self, body: &Body, e: ExprId) -> Lattice {
        self.try_fold_operand(body, Operand::Expr(e))
    }

    /// [`Self::try_fold`] over either tier. The rules live here and nowhere
    /// else: a promoted operand is the same computation as the skeleton node it
    /// replaced, so it must fold by the same ones.
    pub fn try_fold_operand(&self, body: &Body, operand: Operand) -> Lattice {
        match arith_view(body, operand) {
            Some(Arith::Binary { op, lhs, rhs }) => {
                let l = match self.operand_to_lattice(body, lhs) {
                    Lattice::Const(v) => v,
                    other => return other,
                };
                // The right operand does not run at run time either, so what it
                // would have done — a read past the end, guarded by the very
                // test that short-circuits — must not leave the test unknown.
                if let Some(decided) = short_circuit_result(&l, op) {
                    return Lattice::Const(Value::Bool(decided));
                }
                let r = match self.operand_to_lattice(body, rhs) {
                    Lattice::Const(v) => v,
                    other => return other,
                };
                option_to_lattice(eval_binary(l, op, r))
            }
            Some(Arith::Unary { op, operand }) => {
                let v = match self.operand_to_lattice(body, operand) {
                    Lattice::Const(v) => v,
                    other => return other,
                };
                option_to_lattice(eval_unary(op, v))
            }
            Some(Arith::Cast { operand, target }) => {
                let Some(target) = prim_of(target, self.type_table) else {
                    return Lattice::Unevaluated;
                };
                match self.operand_to_lattice(body, operand) {
                    Lattice::Const(v) => option_to_lattice(eval_cast(v, target)),
                    other => other,
                }
            }
            None => Lattice::Unevaluated,
        }
    }

    /// The lattice of a block: its single tail `Expr`, else `Unevaluated`.
    pub(super) fn block_lattice(&self, body: &Body, b: BlockId) -> Lattice {
        let Some((last, lets)) = body.blocks[b].stmts.split_last() else {
            return Lattice::Unevaluated;
        };
        // Leading `let`s are transparent exactly when the frame already knows
        // each one's value: a binding that folded to a constant computed
        // nothing observable, so the block is worth its tail. A statement the
        // frame cannot value leaves the block undecided rather than dropping
        // whatever it did.
        let bound_const = |stmt: &StmtId| match &body.stmts[*stmt].kind {
            StmtKind::Let { local_index, .. } => {
                matches!(self.frame.env.get(local_index), Some(Lattice::Const(_)))
            }
            _ => false,
        };
        if !lets.iter().all(bound_const) {
            return Lattice::Unevaluated;
        }
        match &body.stmts[*last].kind {
            StmtKind::Expr(e) => self.operand_to_lattice(body, *e),
            _ => Lattice::Unevaluated,
        }
    }

    /// The lattice of a `match`: the chosen arm under a constant scrutinee,
    /// else the join over the feasible arms.
    ///
    /// A guarded arm is undecided here. Deciding one means scoping the
    /// pattern's bindings, which only the rewrite path can do.
    fn match_lattice(&self, body: &Body, scrutinee: ExprId, arms: &[ArmData]) -> Lattice {
        if arms.is_empty() {
            return Lattice::Unevaluated;
        }
        match self.expr_to_lattice(body, scrutinee).as_const() {
            Some(value) => self.chosen_arm_lattice(body, &value, arms),
            None if is_discardable(body, scrutinee) => self.every_arm_lattice(body, arms),
            None => Lattice::NonConst,
        }
    }

    /// The join over the arms a constant scrutinee leaves feasible: the ones
    /// still undecided, up to and including the first that definitely matches.
    /// A later arm is unreachable once one matches, and an arm that cannot
    /// match contributes nothing — so neither is valued at all.
    ///
    /// `NonConst` when no arm is found to match: the implicit no-match trap is
    /// live, and folding to any arm's value would erase it.
    fn chosen_arm_lattice(&self, body: &Body, value: &Value, arms: &[ArmData]) -> Lattice {
        let mut acc = Lattice::Unevaluated;
        let mut undecided = false;
        for arm in arms {
            let pm = match (
                self.pattern_matches(body, value, arm.pattern, &mut PatBindings::new()),
                arm.guard,
            ) {
                (pm, None) | (pm @ PatternMatch::No, Some(_)) => pm,
                (PatternMatch::Yes | PatternMatch::Unknown, Some(guard))
                    if is_discardable_operand(body, guard) =>
                {
                    PatternMatch::Unknown
                }
                (PatternMatch::Yes | PatternMatch::Unknown, Some(_)) => return Lattice::NonConst,
            };
            match pm {
                PatternMatch::No => {}
                PatternMatch::Yes if !undecided => {
                    return self.operand_to_lattice(body, arm.body);
                }
                PatternMatch::Yes => return acc.join(self.feasible_arm(body, arm)),
                PatternMatch::Unknown => {
                    undecided = true;
                    acc = acc.join(self.feasible_arm(body, arm));
                }
            }
        }
        Lattice::NonConst
    }

    /// The join over every arm, for a scrutinee no arm can be decided against.
    /// Only sound where the arms cover it: otherwise the no-match trap decides
    /// the value instead.
    fn every_arm_lattice(&self, body: &Body, arms: &[ArmData]) -> Lattice {
        if !is_provably_exhaustive(body, arms.iter().map(|a| (a.guard, a.pattern)))
            || !arms
                .iter()
                .filter_map(|a| a.guard)
                .all(|g| is_discardable_operand(body, g))
        {
            return Lattice::NonConst;
        }
        let mut acc = Lattice::Unevaluated;
        for arm in arms {
            acc = acc.join(self.feasible_arm(body, arm));
        }
        acc
    }

    /// An arm's value as it reaches a join: reachable, so an unknown one is
    /// SCCP-Top rather than an absorbed infeasible edge.
    fn feasible_arm(&self, body: &Body, arm: &ArmData) -> Lattice {
        arm_lattice_for_feasible_join(self.operand_to_lattice(body, arm.body))
    }

    /// Evaluate `array_get_value(seq, i)` / `array_len(seq)` over a constant
    /// sequence, or the sequence `array_new(len)` allocates. A read's argument
    /// is a reference to the array, and a reference to a constant reads as that
    /// constant, so no separate deref step is needed.
    ///
    /// A write denotes nothing — the executor performs it as a statement — and
    /// nor does a hint, which it steps past.
    pub(super) fn try_ctfe_builtin_fold(&self, body: &Body, e: ExprId) -> Lattice {
        let ExprKind::Call {
            func_id,
            args,
            type_args,
            ..
        } = &body.exprs[e].kind
        else {
            return Lattice::Unevaluated;
        };
        let Some(builtin) = self.facts.builtin(func_id) else {
            return Lattice::Unevaluated;
        };
        let args = &args[..];
        match &builtin {
            CtfeBuiltin::SizeOf(instance_ty) => {
                let instance = instance_ty.as_ref().map(std::slice::from_ref);
                let &[ty] = builtin_type_args(type_args, instance) else {
                    unreachable!("`size_of` takes one type argument");
                };
                let width = self
                    .type_table
                    .primitive_head(ty)
                    .and_then(PrimitiveType::any_bits_width)
                    .expect("the elaborator admits only an `AnyBits` type argument");
                Lattice::Const(Value::Int {
                    value: width as u64,
                    prim: PrimitiveType::I32,
                })
            }
            CtfeBuiltin::ArrayLen => {
                let [arr] = args else {
                    unreachable!("`array_len` takes an array");
                };
                let Lattice::Const(v) = self.projected_lattice(body, arr.expr) else {
                    return Lattice::Unevaluated;
                };
                v.seq_len().map_or(Lattice::Unevaluated, |len| {
                    Lattice::Const(Value::Int {
                        value: len as u64,
                        prim: PrimitiveType::I32,
                    })
                })
            }
            CtfeBuiltin::ArrayGet => match args {
                [arr, index] => self.index_lattice(body, arr.expr, index.expr),
                _ => unreachable!("`array_get_value` takes an array and an index"),
            },
            CtfeBuiltin::ArrayNew => match args {
                [len] => self.allocation_lattice(body, e, len.expr),
                _ => unreachable!("`array_new` takes a length"),
            },
            CtfeBuiltin::ArrayClonePrefix => match args {
                [src, len] => self.clone_prefix_lattice(body, e, src.expr, len.expr),
                _ => unreachable!("`array_clone_prefix` takes an array and a length"),
            },
            CtfeBuiltin::Select => match args {
                [condition, if_true, if_false] => {
                    self.select_lattice(body, condition.expr, if_true.expr, if_false.expr)
                }
                _ => unreachable!("`select` takes a condition and two values"),
            },
            CtfeBuiltin::I32AsChar => match args {
                [value] => self.i32_as_char_lattice(body, value.expr),
                _ => unreachable!("`i32_as_char` takes one value"),
            },
            CtfeBuiltin::FloatIsNan => match args {
                [value] => match self.operand_lattice_folded(body, value.expr) {
                    Lattice::Const(value) => {
                        let (value, _) = value.as_float().expect("`is_nan` takes a float");
                        Lattice::Const(Value::Bool(value.is_nan()))
                    }
                    _ => Lattice::Unevaluated,
                },
                _ => unreachable!("`is_nan` takes one float"),
            },
            &CtfeBuiltin::Ieee754Comparison(op) => match args {
                [a, b] => match (
                    self.operand_lattice_folded(body, a.expr),
                    self.operand_lattice_folded(body, b.expr),
                ) {
                    (Lattice::Const(a), Lattice::Const(b)) => {
                        let (a, _) = a.as_float().expect("an IEEE comparison takes floats");
                        let (b, _) = b.as_float().expect("an IEEE comparison takes floats");
                        // Unordered, only `!=` holds.
                        let holds = a.partial_cmp(&b).map_or(op == NirBinaryOp::NotEq, |o| {
                            op.holds_for(o).expect("an IEEE builtin names a comparison")
                        });
                        Lattice::Const(Value::Bool(holds))
                    }
                    _ => Lattice::Unevaluated,
                },
                _ => unreachable!("an IEEE comparison takes two floats"),
            },
            CtfeBuiltin::HeapBase(address) => Lattice::Const(Value::Int {
                value: u64::from(address.cast_unsigned()),
                prim: PrimitiveType::I32,
            }),
            &CtfeBuiltin::BitCount(count) => match args {
                [value] => match self.operand_lattice_folded(body, value.expr) {
                    Lattice::Const(value) => {
                        let (value, prim) = value.as_int().expect("a bit count takes an integer");
                        Lattice::Const(Value::Int {
                            value: count.of(value, prim),
                            prim,
                        })
                    }
                    _ => Lattice::Unevaluated,
                },
                _ => unreachable!("a bit count takes one integer"),
            },
            CtfeBuiltin::IsMoved => match args {
                [place] => match self.operand_lattice_folded(body, place.expr) {
                    Lattice::Const(value) => {
                        Lattice::Const(Value::Bool(is_moved_marker(&value, self.type_table)))
                    }
                    _ => Lattice::Unevaluated,
                },
                _ => unreachable!("`is_moved` takes one place"),
            },
            CtfeBuiltin::ArraySet
            | CtfeBuiltin::ArrayCopy
            | CtfeBuiltin::ArrayRelease
            | CtfeBuiltin::RarityMarker => Lattice::Unevaluated,
        }
    }

    /// `i32_as_char` reinterprets unchecked, so a codepoint outside the
    /// scalar-value range stays as written rather than folding a value
    /// `char` cannot hold.
    fn i32_as_char_lattice(&self, body: &Body, value: Operand) -> Lattice {
        let Lattice::Const(value) = self.operand_lattice_folded(body, value) else {
            return Lattice::Unevaluated;
        };
        let Some((value, _)) = value.as_int() else {
            return Lattice::Unevaluated;
        };
        u32::try_from(value)
            .ok()
            .and_then(char::from_u32)
            .map_or(Lattice::Unevaluated, |c| Lattice::Const(Value::Char(c)))
    }

    /// The arm `select` picks. Both arms run at run time, so the one not taken
    /// has to compute rather than trap; a constant is exactly that.
    fn select_lattice(
        &self,
        body: &Body,
        condition: Operand,
        if_true: Operand,
        if_false: Operand,
    ) -> Lattice {
        let Lattice::Const(Value::Bool(condition)) = self.operand_lattice_folded(body, condition)
        else {
            return Lattice::Unevaluated;
        };
        let (Lattice::Const(if_true), Lattice::Const(if_false)) = (
            self.operand_lattice_folded(body, if_true),
            self.operand_lattice_folded(body, if_false),
        ) else {
            return Lattice::Unevaluated;
        };
        Lattice::Const(if condition { if_true } else { if_false })
    }

    /// The sequence `array_new(len)` allocates: `len` elements at the default
    /// `array.new_default` leaves. A negative or oversized length, or an
    /// element type with no compile-time default, is not a constant here — the
    /// call stays and traps or allocates at run time as written.
    fn allocation_lattice(&self, body: &Body, e: ExprId, len: Operand) -> Lattice {
        let Lattice::Const(len) = self.operand_to_lattice(body, len) else {
            return Lattice::Unevaluated;
        };
        let Some((len, PrimitiveType::I32)) = len.as_int() else {
            return Lattice::Unevaluated;
        };
        let array_type = body.exprs[e].type_id;
        let ResolvedType::BuiltinArray(element_type) = self.type_table.get(array_type) else {
            return Lattice::Unevaluated;
        };
        let (Ok(len), Some(default)) = (
            usize::try_from(len as i32),
            prim_of(*element_type, self.type_table).and_then(Value::default_of),
        ) else {
            return Lattice::Unevaluated;
        };
        if len > MAX_SEQ_ELEMENTS {
            return Lattice::Unevaluated;
        }
        Value::seq(array_type, vec![default; len]).map_or(Lattice::Unevaluated, Lattice::Const)
    }

    /// The sequence `array_clone_prefix(src, len)` returns: a fresh backing
    /// holding `src`'s first `len` elements. A length past what `src` holds
    /// traps at run time, so it is not a constant here.
    fn clone_prefix_lattice(&self, body: &Body, e: ExprId, src: Operand, len: Operand) -> Lattice {
        let (Lattice::Const(src), Lattice::Const(len)) = (
            self.projected_lattice(body, src),
            self.operand_lattice_folded(body, len),
        ) else {
            return Lattice::Unevaluated;
        };
        let (Some((len, PrimitiveType::I32)), Value::Seq { elements, .. }) = (len.as_int(), &src)
        else {
            return Lattice::Unevaluated;
        };
        let Ok(len) = usize::try_from(len as i32) else {
            return Lattice::Unevaluated;
        };
        let Some(prefix) = elements.get(..len) else {
            return Lattice::Unevaluated;
        };
        Value::seq(body.exprs[e].type_id, prefix.to_vec())
            .map_or(Lattice::Unevaluated, Lattice::Const)
    }

    /// An argument's value, folding the arithmetic it may still be spelled as:
    /// an argument reaches a call as written, and the structural projection
    /// alone reads only what already stands as a literal.
    pub(super) fn operand_lattice_folded(&self, body: &Body, op: Operand) -> Lattice {
        match op.as_expr() {
            Some(e) => self.reduce_to_lattice(body, e),
            None => self.operand_to_lattice(body, op),
        }
    }

    /// Whether `a` and `b` are the same array or reference structure, so a cast
    /// between them cannot convert a value. Identical ids are trivially so;
    /// otherwise both must be the same reference shape over element types that
    /// are — which is what makes duplicate-interned `Array<u8>` ids compare
    /// equal. A reference denotes its referent either way, so `&mut` and `&`
    /// over the same referent shape read alike.
    fn same_ref_shape(&self, a: TypeId, b: TypeId) -> bool {
        if a == b {
            return true;
        }
        match (self.type_table.get(a), self.type_table.get(b)) {
            (ResolvedType::BuiltinArray(x), ResolvedType::BuiltinArray(y)) => {
                self.same_ref_shape(*x, *y)
            }
            (
                ResolvedType::Ref(x) | ResolvedType::MutRef(x),
                ResolvedType::Ref(y) | ResolvedType::MutRef(y),
            ) => self.same_ref_shape(*x, *y),
            _ => false,
        }
    }

    /// Look up a `(module_source, name)` global in the installed
    /// [`GlobalEnv`]. Absent keys default to [`Lattice::Unevaluated`]
    /// — the engine simply has no information, same convention as
    /// un-bound locals.
    pub(super) fn global_lattice(&self, module_source: &ModuleSource, name: &str) -> Lattice {
        let key = (module_source.clone(), name.to_string());
        // The frame's own materialization wins: it is what the store two
        // statements up named, whereas the package-wide env speaks for the slot.
        if let Some(value) = self.frame.materialized.get(&key) {
            return Lattice::Const(value.clone());
        }
        let Some(globals) = self.facts.globals else {
            return Lattice::Unevaluated;
        };
        globals.get(&key).cloned().unwrap_or(Lattice::Unevaluated)
    }
}

/// The static type of an operand: the node's recorded type for a skeleton
/// expression, the pool's for a promoted value.
fn operand_type(body: &Body, op: Operand) -> Option<TypeId> {
    match op {
        Operand::Expr(e) => Some(body.exprs[e].type_id),
        Operand::Value(v) => body.values.type_of(v),
    }
}

/// `Some(v)` ↦ `Const(v)`, `None` ↦ `NonConst` — the boundary where a
/// numeric-evaluation helper returns, whose `None` means a runtime trap rather
/// than "not yet tried".
pub(super) fn option_to_lattice(opt: Option<Value>) -> Lattice {
    match opt {
        Some(v) => Lattice::Const(v),
        None => Lattice::NonConst,
    }
}

/// Promote an arm's `Unevaluated` to `NonConst` before joining it.
///
/// `join` absorbs an `Unevaluated` operand, which is the infeasible-edge rule
/// and holds only where that arm really is unreachable. A reachable arm whose
/// value is simply unknown is SCCP-Top, so it must reach the join as such.
pub(super) fn arm_lattice_for_feasible_join(lat: Lattice) -> Lattice {
    match lat {
        Lattice::Unevaluated => Lattice::NonConst,
        other => other,
    }
}

/// Whether the arms cover every scrutinee (a guardless catch-all exists).
///
/// Takes what it asks of an arm rather than the arm, so the rewrite path can
/// answer from the parts it already lifted out of the body.
pub(super) fn is_provably_exhaustive(
    body: &Body,
    arms: impl IntoIterator<Item = (Option<Operand>, PatId)>,
) -> bool {
    arms.into_iter()
        .any(|(guard, pattern)| guard.is_none() && body.pattern_is_catch_all(pattern))
}

/// What a short-circuit yields on its left operand alone: `false && _` and
/// `true || _`. `None` where the right operand still decides.
/// One arithmetic node, whichever tier holds it. The two tiers spell the same
/// computation differently, and every rule written against this shape is
/// written once for both.
enum Arith {
    Binary {
        op: NirBinaryOp,
        lhs: Operand,
        rhs: Operand,
    },
    Unary {
        op: NirUnaryOp,
        operand: Operand,
    },
    Cast {
        operand: Operand,
        /// The type cast *to*, which the skeleton carries on the node and the
        /// pool inside the kind.
        target: TypeId,
    },
}

/// `operand` as an [`Arith`], or `None` where it is not arithmetic. A reference
/// denotes its referent rather than operating on it, so it is not one; the pool
/// has no kind for it either.
fn arith_view(body: &Body, operand: Operand) -> Option<Arith> {
    match operand {
        Operand::Expr(e) => match &body.exprs[e].kind {
            ExprKind::Binary { left, op, right } => Some(Arith::Binary {
                op: *op,
                lhs: *left,
                rhs: *right,
            }),
            ExprKind::Unary { op, .. } if !op.is_pooled() => None,
            ExprKind::Unary { op, expr: inner } => Some(Arith::Unary {
                op: *op,
                operand: *inner,
            }),
            ExprKind::Cast { expr: inner, .. } => Some(Arith::Cast {
                operand: *inner,
                target: body.exprs[e].type_id,
            }),
            _ => None,
        },
        Operand::Value(v) => match body.values.kind(v) {
            ValueKind::Binary { op, lhs, rhs, .. } => Some(Arith::Binary {
                op: *op,
                lhs: Operand::Value(*lhs),
                rhs: Operand::Value(*rhs),
            }),
            ValueKind::Unary { op, operand, .. } => Some(Arith::Unary {
                op: *op,
                operand: Operand::Value(*operand),
            }),
            ValueKind::Cast { operand, target } => Some(Arith::Cast {
                operand: Operand::Value(*operand),
                target: *target,
            }),
            _ => None,
        },
    }
}

fn short_circuit_result(left: &Value, op: NirBinaryOp) -> Option<bool> {
    match (left.as_bool()?, op) {
        (false, NirBinaryOp::And) => Some(false),
        (true, NirBinaryOp::Or) => Some(true),
        _ => None,
    }
}
