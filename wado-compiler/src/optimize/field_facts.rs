//! What the whole package says of struct fields ([`FieldFacts`]): the fields no
//! assignment writes, which keep their construction value for life, and, per
//! function, the fields of its result that hold an argument it was passed or a
//! constant, which a caller reads without inlining it.
//!
//! Every write of a field is an `Assign` to a `FieldAccess` by the time the NIR
//! exists: lowering spells a write of a whole in-place aggregate field by field,
//! and a `&mut` to a field a write replaces is refused, or desugared to a
//! temporary that a field `Assign` writes back. An `Assign` to any other place
//! but a local or an element is taken to write every field of its type.

use cranelift_entity::EntityRef;

use super::arena_query::{binary_parts, operand_local};
use super::body_memo::BodyMemo;
use super::dae::callers_are_contract;
use crate::compiler_trace;
use crate::hashmap::{IndexMap, IndexSet};
use crate::nir::{FuncId, NirBinaryOp, NirFunction, NirParam, NirUnaryOp};
use crate::nir_arena::{Body, ExprId, ExprKind, NodeRef, Operand, PatKind, StmtKind};
use crate::nir_package::NirPackage;
use crate::nir_value_graph::ValueKind;
use crate::nir_value_graph::builder::{FieldFacts, ParamField, Passed, Returned, field_owner};
use crate::nir_visitor::reachable_exprs;
use crate::parallel::Executor;
use crate::tir::{ResolvedType, TypeId};
use crate::type_table::TypeTable;

/// What each function says of fields, kept across the runs of [`field_facts`]
/// while its body stands.
#[derive(Default)]
pub(super) struct BindingsMemo {
    writes: BodyMemo<Writes>,
    /// `None` for a dead function or one with no body.
    bindings: BodyMemo<Option<Bindings>>,
}

/// The facts [`field_facts`] starts from: the fields some assignment writes.
pub(super) fn field_writes(
    project: &NirPackage,
    type_table: &TypeTable,
    exec: &Executor,
    memo: &mut BindingsMemo,
) -> FieldFacts {
    let mut writes = Writes::default();
    for g in &project.globals {
        record_writes(g.init.slot_expr().body(), type_table, &mut writes);
    }
    let per_function = memo.writes.refresh(project, exec, |f| {
        let mut writes = Writes::default();
        if let Some(body) = &f.body {
            record_writes(body, type_table, &mut writes);
        }
        writes
    });
    for of_function in per_function {
        writes.written.extend(&of_function.written);
        writes.nulled.extend(&of_function.nulled);
    }
    FieldFacts::new(writes.written, writes.nulled)
}

/// The facts over every function body and global initializer of `project`.
pub(super) fn field_facts(
    project: &NirPackage,
    type_table: &TypeTable,
    exec: &Executor,
    memo: &mut BindingsMemo,
) -> FieldFacts {
    let mut facts = field_writes(project, type_table, exec, memo);
    let bindings = memo.bindings.refresh(project, exec, |f| {
        (!f.is_dead).then(|| {
            let body = f.body.as_ref()?;
            let params = f.params().iter().map(|p| p.local_index);
            Some(Bindings::of(body, params, &[]))
        })?
    });
    let functions = &project.functions;
    let returned = exec.map_indices(functions.len(), |i| {
        let f = functions[i].borrow();
        Some((
            f.id?,
            returned_fields(&f, bindings[i].as_ref()?, type_table, &facts)?,
        ))
    });
    for (id, fields) in returned.into_iter().flatten() {
        compiler_trace!(
            "field_facts",
            "{} returns {fields:?}",
            project.functions[id.index()].borrow().name
        );
        facts.set_returned_fields(id, fields);
    }
    for (id, passed) in passed_args(project, type_table, &facts, bindings, exec) {
        facts.set_passed(id, passed);
    }
    facts
}

/// How many fields past the first a [`ParamField`]'s path may reach.
const PARAM_FIELD_DEPTH: u32 = 2;

/// Per function every call of which is a direct one, what every call passes
/// it: the fields of its parameters each passes the same integer constant in,
/// and the bound each passes an integer parameter under.
fn passed_args(
    project: &NirPackage,
    type_table: &TypeTable,
    facts: &FieldFacts,
    bindings: &[Option<Bindings>],
    exec: &Executor,
) -> IndexMap<FuncId, Passed> {
    let mut candidates: IndexMap<FuncId, Option<Passed>> = IndexMap::default();
    for f in &project.functions {
        let f = f.borrow();
        if let Some(id) = f.id
            && !f.is_dead
            && callers_are_contract(project, &f)
        {
            candidates.insert(id, None);
        }
    }
    let functions = &project.functions;
    // What each call to a candidate passes, per body, in the order of the calls.
    let scan = |body: &Body, bindings: &Bindings| {
        let mut sites: Vec<(FuncId, Passed)> = Vec::new();
        body.for_each_reachable_node(|node| {
            let NodeRef::Expr(e) = node else {
                return;
            };
            let ExprKind::Call { func_id, args, .. } = &body.exprs[e].kind else {
                return;
            };
            if !candidates.contains_key(func_id) {
                return;
            }
            let callee = functions[func_id.index()].borrow();
            let fields = args
                .iter()
                .zip(callee.params())
                .flat_map(|(arg, param)| {
                    bindings
                        .const_fields(body, type_table, facts, arg.expr, PARAM_FIELD_DEPTH)
                        .into_iter()
                        .map(|(path, value, ty)| ParamField {
                            local: param.local_index,
                            path,
                            value,
                            ty,
                        })
                })
                .collect();
            let masks = args
                .iter()
                .zip(callee.params())
                .filter(|(_, param)| is_mask_type(param.type_id))
                .filter_map(|(arg, param)| {
                    let mask = bindings.mask(body, arg.expr, &mut IndexMap::default())?;
                    Some((param.local_index, mask))
                })
                .collect();
            sites.push((*func_id, Passed { fields, masks }));
        });
        sites
    };
    let per_function = exec.map_indices(functions.len(), |i| {
        let f = functions[i].borrow();
        match (&f.body, &bindings[i]) {
            (Some(body), Some(bindings)) => scan(body, bindings),
            _ => Vec::new(),
        }
    });
    let per_global: Vec<_> = project
        .globals
        .iter()
        .map(|g| {
            let body = g.init.slot_expr().body();
            scan(body, &Bindings::of(body, [], &[]))
        })
        .collect();
    for (id, site) in per_function.into_iter().chain(per_global).flatten() {
        let agreed = &mut candidates[&id];
        *agreed = Some(match agreed.take() {
            None => site,
            Some(prev) => prev.meet(&site),
        });
    }
    let mut out = IndexMap::default();
    for (id, agreed) in candidates {
        let Some(agreed) = agreed else { continue };
        let bindings = bindings[id.index()]
            .as_ref()
            .expect("a live function with a body has its bindings");
        let kept = Passed {
            fields: agreed
                .fields
                .into_iter()
                .filter(|p| bindings.fixed(p.local))
                .collect(),
            masks: agreed
                .masks
                .into_iter()
                .filter(|&(local, _)| bindings.fixed(local))
                .collect(),
        };
        if !kept.fields.is_empty() || !kept.masks.is_empty() {
            compiler_trace!(
                "field_facts",
                "{} is passed {kept:?}",
                project.functions[id.index()].borrow().name
            );
            out.insert(id, kept);
        }
    }
    out
}

/// The integer types a parameter bound by a mask may have: a mask read as a
/// signed value of one of them is never negative.
fn is_mask_type(ty: TypeId) -> bool {
    ty == TypeTable::I32 || ty == TypeTable::I64
}

impl Passed {
    /// What both `self` and `other` pass.
    fn meet(self, other: &Passed) -> Passed {
        Passed {
            fields: self
                .fields
                .into_iter()
                .filter(|p| other.fields.contains(p))
                .collect(),
            masks: self
                .masks
                .into_iter()
                .filter_map(|(local, mask)| {
                    let &(_, theirs) = other.masks.iter().find(|(l, _)| *l == local)?;
                    Some((local, mask.max(theirs)))
                })
                .collect(),
        }
    }
}

#[derive(Default, PartialEq, Debug)]
struct Writes {
    written: IndexSet<(TypeId, Option<u32>)>,
    nulled: IndexSet<(TypeId, u32)>,
}

/// Record every field an `Assign` in `body` writes, each keyed by its owner.
fn record_writes(body: &Body, type_table: &TypeTable, writes: &mut Writes) {
    for e in reachable_exprs(body) {
        let ExprKind::Assign { target, value } = body.exprs[e].kind else {
            continue;
        };
        let target_node = &body.exprs[target];
        match &target_node.kind {
            ExprKind::FieldAccess {
                expr, field_index, ..
            } => {
                let key = (
                    field_owner(type_table, operand_type(body, *expr)),
                    *field_index,
                );
                if is_move_out(body, value) {
                    writes.nulled.insert(key);
                } else {
                    writes.written.insert((key.0, Some(key.1)));
                }
            }
            // A local is rebound and an element replaced: no object changes.
            ExprKind::Local { .. } | ExprKind::Index { .. } => {}
            _ => {
                writes
                    .written
                    .insert((field_owner(type_table, target_node.type_id), None));
            }
        }
    }
}

/// Whether assigning `value` marks the local moved out of (`a = null` after
/// `let m = a`): the affine checker lets nothing read the local again, so no
/// read the facts answer sees the `null`. A `null` the source writes is its
/// `Option`'s `None` case ([`null_kind`]), so a bare [`ValueKind::Null`] is
/// only ever such a mark.
///
/// [`null_kind`]: crate::nir_value_graph::null_kind
fn is_move_out(body: &Body, value: Operand) -> bool {
    value
        .as_value()
        .is_some_and(|v| matches!(body.values.kind(v), ValueKind::Null))
}

fn operand_type(body: &Body, op: Operand) -> TypeId {
    match op {
        Operand::Expr(e) => body.exprs[e].type_id,
        Operand::Value(v) => body
            .values
            .type_of(v)
            .expect("a promoted operand has a recorded type"),
    }
}

/// The fields of `f`'s result that hold one of its arguments or a constant:
/// those every `return` builds a struct literal with, from the same
/// parameter no assignment changes or the same constant, and no assignment
/// anywhere writes. `None` where there are none.
fn returned_fields(
    f: &NirFunction,
    bindings: &Bindings,
    type_table: &TypeTable,
    facts: &FieldFacts,
) -> Option<Vec<(u32, Returned)>> {
    let body = f.body.as_ref()?;
    if f.is_async || body.falls_through(body.root()) {
        return None;
    }
    let owner = f.result();
    if !matches!(
        type_table.get_pruned(owner),
        Some(ResolvedType::Struct { .. })
    ) {
        return None;
    }
    let mut returns = Vec::new();
    body.for_each_reachable_node(|node| {
        if let NodeRef::Stmt(s) = node
            && let StmtKind::Return { value } = body.stmts[s].kind
        {
            returns.push(value);
        }
    });
    let mut common: Option<Vec<(u32, Returned)>> = None;
    for value in returns {
        let literal = bindings.literal(body, value?.as_expr()?)?;
        let ExprKind::StructLiteral { fields, .. } = &body.exprs[literal].kind else {
            unreachable!("`Bindings::literal` peels to a struct literal");
        };
        let held: Vec<(u32, Returned)> = fields
            .iter()
            .filter(|field| facts.is_immutable(type_table, owner, field.field_index))
            .filter_map(|field| {
                let held = match bindings.param_position(body, f.params(), field.value) {
                    Some(position) => Returned::Arg(position),
                    None => {
                        Returned::Const(bindings.field_constant(body, type_table, field.value)?)
                    }
                };
                Some((field.field_index, held))
            })
            .collect();
        common = Some(match common {
            None => held,
            Some(prev) => prev
                .into_iter()
                .filter(|pair| held.contains(pair))
                .collect(),
        });
    }
    common.filter(|fields| !fields.is_empty())
}

/// Each local's answer [`Bindings::local_mask`] reached, `None` while it is under
/// way.
pub(super) type MaskMemo = IndexMap<u32, Option<Option<i64>>>;

/// How often each local of a body is bound and assigned.
#[derive(PartialEq, Debug)]
pub(super) struct Bindings {
    /// The value of each local bound by exactly one `let`, which no pattern
    /// binds and no assignment changes.
    single: IndexMap<u32, Option<Operand>>,
    /// Locals an assignment changes.
    assigned: IndexSet<u32>,
    /// Every value each local is bound or assigned.
    writes: IndexMap<u32, Vec<Operand>>,
    /// Each parameter's mask over the value it entered with, which no write
    /// names, `None` where nothing bounds it.
    entry: IndexMap<u32, Option<i64>>,
    /// Locals a write gives no value to read: one a pattern binds or a `&mut`
    /// reaches.
    unknown: IndexSet<u32>,
}

impl Bindings {
    /// The census of `body`, whose parameters are `params`, each entering in
    /// `0..=mask` where `entry_masks` names one.
    pub(super) fn of(
        body: &Body,
        params: impl IntoIterator<Item = u32>,
        entry_masks: &[(u32, i64)],
    ) -> Self {
        let mut lets: IndexMap<u32, (u32, Option<Operand>)> = IndexMap::default();
        let mut pattern_bound = IndexSet::default();
        let mut assigned = IndexSet::default();
        let mut writes: IndexMap<u32, Vec<Operand>> = IndexMap::default();
        let mut unknown = IndexSet::default();
        body.for_each_reachable_node(|node| match node {
            NodeRef::Stmt(s) => {
                if let StmtKind::Let {
                    local_index, value, ..
                } = body.stmts[s].kind
                {
                    lets.entry(local_index).or_insert((0, value)).0 += 1;
                    // A `let` with no value is assigned before any read.
                    if let Some(value) = value {
                        writes.entry(local_index).or_default().push(value);
                    }
                }
            }
            NodeRef::Pat(p) => {
                if let PatKind::Binding { local_index, .. } = body.pats[p].kind {
                    pattern_bound.insert(local_index);
                }
            }
            NodeRef::Expr(e) => match body.exprs[e].kind {
                ExprKind::Assign { target, value } => {
                    if let ExprKind::Local { index, .. } = body.exprs[target].kind
                        && !is_move_out(body, value)
                    {
                        assigned.insert(index);
                        writes.entry(index).or_default().push(value);
                    }
                }
                ExprKind::Unary {
                    op: NirUnaryOp::MutRef,
                    expr: inner,
                } => {
                    if let Some(local) = operand_local(body, inner) {
                        unknown.insert(local);
                    }
                }
                _ => {}
            },
            NodeRef::Block(_) => {}
        });
        unknown.extend(pattern_bound);
        let mut bindings = Self {
            single: IndexMap::default(),
            assigned,
            writes,
            entry: params
                .into_iter()
                .map(|p| {
                    let mask = entry_masks.iter().find(|(l, _)| *l == p).map(|&(_, m)| m);
                    (p, mask)
                })
                .collect(),
            unknown,
        };
        bindings.single = lets
            .into_iter()
            .filter(|(local, (count, _))| *count == 1 && bindings.fixed(*local))
            .map(|(local, (_, value))| (local, value))
            .collect();
        bindings
    }

    /// Whether nothing but its binding writes `local`.
    fn fixed(&self, local: u32) -> bool {
        !self.assigned.contains(&local) && !self.unknown.contains(&local)
    }

    /// The largest non-negative value `op` may hold, where every value it may
    /// be is a constant or masked by one: through locals, every value each is
    /// bound or assigned. A cycle among them answers nothing.
    pub(super) fn mask(&self, body: &Body, op: Operand, seen: &mut MaskMemo) -> Option<i64> {
        let op = self.source(body, op);
        if let Some(c) = self.non_negative(body, op) {
            return Some(c);
        }
        if let Some((left, NirBinaryOp::BitAnd, right)) = binary_parts(body, op) {
            return self
                .non_negative(body, right)
                .or_else(|| self.non_negative(body, left));
        }
        self.local_mask(body, operand_local(body, op)?, seen)
    }

    /// [`Self::mask`] of every value `local` holds: what a parameter entered
    /// with, and each value bound or assigned.
    pub(super) fn local_mask(&self, body: &Body, local: u32, seen: &mut MaskMemo) -> Option<i64> {
        if self.unknown.contains(&local) {
            return None;
        }
        if let Some(&answer) = seen.get(&local) {
            return answer.flatten();
        }
        seen.insert(local, None);
        let writes = self.writes.get(&local).map_or(&[][..], Vec::as_slice);
        let start = match self.entry.get(&local) {
            Some(&entry) => entry,
            None if writes.is_empty() => None,
            None => Some(0),
        };
        let most = start.and_then(|start| {
            writes.iter().try_fold(start, |most, &value| {
                Some(most.max(self.mask(body, value, seen)?))
            })
        });
        seen.insert(local, Some(most));
        most
    }

    /// The constant `op` evaluates to, where it is a non-negative integer of at
    /// most 64 bits.
    fn non_negative(&self, body: &Body, op: Operand) -> Option<i64> {
        let (value, ty) = self.int(body, op)?;
        let value = match ty {
            TypeTable::I8 => i64::from(value as u8 as i8),
            TypeTable::I16 => i64::from(value as u16 as i16),
            TypeTable::I32 => i64::from(value as u32 as i32),
            TypeTable::I64 => value as i64,
            TypeTable::U8 | TypeTable::U16 | TypeTable::U32 | TypeTable::U64 => {
                i64::try_from(value).ok()?
            }
            _ => return None,
        };
        (value >= 0).then_some(value)
    }

    /// The expression whose value `op` evaluates to, through a reference, a
    /// block's one yielded value, and a local bound once.
    fn source(&self, body: &Body, op: Operand) -> Operand {
        let Some(expr) = op.as_expr() else {
            return op;
        };
        let inner = match &body.exprs[expr].kind {
            ExprKind::Unary {
                op: NirUnaryOp::Ref | NirUnaryOp::MutRef,
                expr: inner,
            } => Some(*inner),
            ExprKind::LabeledBlock { .. } => body.block_yield(expr),
            ExprKind::Local { index, .. } => self.single.get(index).copied().flatten(),
            _ => None,
        };
        inner.map_or(op, |inner| self.source(body, inner))
    }

    /// The struct literal `expr` evaluates to.
    fn literal(&self, body: &Body, expr: ExprId) -> Option<ExprId> {
        let source = self.source(body, Operand::Expr(expr)).as_expr()?;
        matches!(body.exprs[source].kind, ExprKind::StructLiteral { .. }).then_some(source)
    }

    /// The integer constant `op` evaluates to, with its type.
    fn int(&self, body: &Body, op: Operand) -> Option<(u64, TypeId)> {
        match body.values.kind(self.source(body, op).as_value()?) {
            ValueKind::Int(value, ty) => Some((*value, *ty)),
            _ => None,
        }
    }

    /// The constant a field built from `op` holds, one an operand may carry.
    /// [`Self::source`] looks through a reference, and a field built from one
    /// holds the reference, not the constant behind it.
    fn field_constant(
        &self,
        body: &Body,
        type_table: &TypeTable,
        op: Operand,
    ) -> Option<ValueKind> {
        if type_table.is_reference(operand_type(body, op)) {
            return None;
        }
        let kind = body.values.kind(self.source(body, op).as_value()?);
        kind.is_operand_constant().then(|| kind.clone())
    }

    /// The operand an immutable `field` of the object `op` evaluates to was
    /// built with: a struct literal's field, or the argument a call's result
    /// holds there.
    fn field_operand(
        &self,
        body: &Body,
        type_table: &TypeTable,
        facts: &FieldFacts,
        op: Operand,
        field: u32,
    ) -> Option<Operand> {
        let object = self.object(body, type_table, facts, op)?;
        held_fields(body, type_table, facts, object)
            .into_iter()
            .find_map(|(f, held)| match held {
                Held::Operand(op) if f == field => Some(op),
                Held::Operand(_) | Held::Const(_) => None,
            })
    }

    /// The struct literal or summarized call that built the object `op`
    /// evaluates to, through immutable fields of other such objects.
    fn object(
        &self,
        body: &Body,
        type_table: &TypeTable,
        facts: &FieldFacts,
        op: Operand,
    ) -> Option<ExprId> {
        let source = self.source(body, op).as_expr()?;
        match &body.exprs[source].kind {
            ExprKind::StructLiteral { .. } => Some(source),
            ExprKind::Call { func_id, .. } => {
                (!facts.returned_fields(*func_id).is_empty()).then_some(source)
            }
            ExprKind::FieldAccess {
                expr, field_index, ..
            } => {
                let held = self.field_operand(body, type_table, facts, *expr, *field_index)?;
                self.object(body, type_table, facts, held)
            }
            _ => None,
        }
    }

    /// Every `(path, value, type)` of the object `op` evaluates to whose field
    /// at `path` holds an integer constant for life, `path` at most `depth`
    /// fields beyond the first.
    fn const_fields(
        &self,
        body: &Body,
        type_table: &TypeTable,
        facts: &FieldFacts,
        op: Operand,
        depth: u32,
    ) -> Vec<(Vec<u32>, u64, TypeId)> {
        let Some(object) = self.object(body, type_table, facts, op) else {
            return Vec::new();
        };
        let owner = body.exprs[object].type_id;
        let mut out = Vec::new();
        for (field, held) in held_fields(body, type_table, facts, object) {
            let constant = match &held {
                Held::Const(kind) => Some(kind.clone()),
                Held::Operand(op) => self.field_constant(body, type_table, *op),
            };
            if let Some(constant) = constant {
                if let ValueKind::Int(value, ty) = constant
                    && facts.is_immutable(type_table, owner, field)
                {
                    out.push((vec![field], value, ty));
                }
            } else if depth > 0
                && let Held::Operand(held) = held
            {
                for (mut path, value, ty) in
                    self.const_fields(body, type_table, facts, held, depth - 1)
                {
                    path.insert(0, field);
                    out.push((path, value, ty));
                }
            }
        }
        out
    }

    /// The position of the parameter `op` holds the entry value of, through
    /// locals bound once to it.
    fn param_position(&self, body: &Body, params: &[NirParam], op: Operand) -> Option<usize> {
        let ExprKind::Local { index, .. } = body.exprs[op.as_expr()?].kind else {
            return None;
        };
        if let Some(position) = params.iter().position(|p| p.local_index == index) {
            return self.fixed(index).then_some(position);
        }
        self.param_position(body, params, (*self.single.get(&index)?)?)
    }
}

/// What a field of an object holds as built.
enum Held {
    Operand(Operand),
    Const(ValueKind),
}

/// The fields `object`, a struct literal or a summarized call, holds as built,
/// with what each holds.
fn held_fields(
    body: &Body,
    type_table: &TypeTable,
    facts: &FieldFacts,
    object: ExprId,
) -> Vec<(u32, Held)> {
    match &body.exprs[object].kind {
        ExprKind::StructLiteral { fields, .. } => {
            let ty = body.exprs[object].type_id;
            fields
                .iter()
                .filter(|f| facts.holds_built_or_null(type_table, ty, f.field_index))
                .map(|f| (f.field_index, Held::Operand(f.value)))
                .collect()
        }
        ExprKind::Call { func_id, args, .. } => facts
            .returned_fields(*func_id)
            .iter()
            .map(|(f, held)| match held {
                Returned::Arg(position) => (*f, Held::Operand(args[*position].expr)),
                Returned::Const(kind) => (*f, Held::Const(kind.clone())),
            })
            .collect(),
        _ => unreachable!("`object` returns a struct literal or a summarized call"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::nir_arena::{BlockNode, ExprNode};
    use crate::token::Span;

    #[test]
    fn an_orphaned_assignment_writes_no_field() {
        let mut body = Body::empty();
        let node = |kind| ExprNode {
            kind,
            type_id: TypeTable::UNIT,
            span: Span::default(),
        };
        let target = body.exprs.push(node(ExprKind::Dead));
        let value = Operand::Expr(target);
        body.exprs.push(node(ExprKind::Assign { target, value }));
        let root = body.blocks.push(BlockNode {
            stmts: Vec::new(),
            span: Span::default(),
        });
        body.set_root(root);
        let mut writes = Writes::default();
        record_writes(&body, &TypeTable::new(), &mut writes);
        assert!(writes.written.is_empty());
    }
}
