//! One-field parameter SROA: a function taking `&S` / `&mut S` and
//! reading exactly one of `S`'s fields — canonically a cell, but equally an
//! options record whose other fields `param_specialize` already folded away — is
//! rewritten to take that field, collapsing the call site's `StructLiteral`
//! allocation to the field's value.
//!
//! Which field that is falls out of the same fixpoint that checks for escape:
//! every use of a candidate param must be a `FieldAccess`, or an argument to
//! another candidate position, and all of them must name the same field.
//!
//! The rewrite **mints a clone** and leaves the original standing. Signatures
//! are not this pass's alone to change: a `#[compiler_item]` marker has
//! peepholes synthesizing calls against it, and `wir_build` writes a forwarding
//! wrapper for each closure functor method after every NIR pass has run. Neither
//! call exists here to retarget, so reshaping in place breaks them — and the set
//! of passes that synthesize calls is not something this one can enumerate and
//! stay correct as more are added. Cloning sidesteps the question: calls this
//! pass can see move to the clone, calls it cannot keep finding the original,
//! and `dce` drops whichever of the two nothing reaches.

use crate::hashmap::{IndexMap, IndexSet};
use crate::module_source::ModuleSource;
use crate::nir::{FuncCell, FunctionRef, NirFunction, NirUnaryOp, StructDecls, StructFieldTypes};
use crate::nir_arena::{Body, ExprId, ExprKind, ExprNode, NodeRef, Operand, StmtId, StmtKind};
use crate::nir_package::{FieldForm, NirPackage, ParamShape, Reshape, SroaParamProjection};
use crate::parallel::Executor;
use crate::tir::{ResolvedType, TypeId};
use crate::token::Span;
use crate::type_table::TypeTable;

use cranelift_entity::EntityRef;

use super::arena_query::{
    is_local_operand, is_pure_operand, local_written_by, operand_local, place_root_local,
    rebound_locals,
};
use super::body_memo::BodyMemo;
use super::gate::{FunctionGate, GatedPass};
use super::until_quiet;
use crate::nir::FuncId;
use crate::nir_visitor::reachable_exprs;
use crate::optimize::dae::is_dae_sroa_eligible;

type FnKey = FuncId;

/// Per-candidate metadata captured during Phase 1.
#[derive(Clone)]
struct SroaInfo {
    /// The struct the parameter holds or references.
    struct_type: TypeId,
    struct_key: TypeId,
    /// Type of the field the callee reads — the new scalar parameter type.
    inner_type_id: TypeId,
    /// Name of the field the callee reads.
    field_name: String,
    /// Its declaration index, which is what the rewrites match on: a name can
    /// repeat between the wrapper and the field's own type (`b.value.value`).
    field_index: u32,
    /// How the callee holds the field — see [`param_field_form`].
    form: FieldForm,
    /// The type the scalarized parameter takes: `inner_type_id` in `form`.
    /// Interned by [`resolve_scalar_param_types`] once the fixpoint has settled
    /// which field this is.
    scalar_type_id: TypeId,
}

pub fn sroa_single_field_parameters(
    project: &mut NirPackage,
    gate: &mut FunctionGate,
    state: &mut SroaParamState,
) -> bool {
    // A clone's scalar parameter can be a one-field struct reference again, one
    // level down a nested chain. Peeling it now rather than next round keeps a
    // chain deeper than the round cap from holding the fixpoint open.
    until_quiet(|| scalarize_one_level(project, gate, state))
}

fn scalarize_one_level(
    project: &mut NirPackage,
    gate: &mut FunctionGate,
    state: &mut SroaParamState,
) -> bool {
    let mut candidates = collect_and_validate(project, gate, state);
    if candidates.is_empty() {
        return false;
    }
    resolve_scalar_param_types(project, &mut candidates);
    // Interprocedural and scans all functions, but reports the ones it touched
    // (the minted clones + callers whose call sites moved to one) so the gated
    // passes re-examine only those.
    let mut touched: IndexSet<usize> = IndexSet::default();
    let clones = mint_scalarized_clones(project, &candidates, &mut touched);
    if clones.is_empty() {
        return false;
    }
    // A clone reused rather than minted, with every call site already on it, is
    // a run that changed nothing and must not hold the fixpoint open.
    let rewrote_global =
        rewrite_call_sites(project, &candidates, &clones, gate.exec(), &mut touched);
    let changed = rewrote_global || !touched.is_empty();
    for idx in touched {
        gate.mark_changed(FuncId::new(idx));
    }
    changed
}

/// Intern each candidate's scalar parameter type, now that the fixpoint has
/// settled which field it is. Separate from [`collect_and_validate`], which
/// holds the type table shared while it walks every candidate body.
fn resolve_scalar_param_types(
    project: &NirPackage,
    candidates: &mut IndexMap<(FnKey, usize), SroaInfo>,
) {
    let mut type_table = project.type_table.borrow_mut();
    for info in candidates.values_mut() {
        info.scalar_type_id = info.form.of(&mut type_table, info.inner_type_id);
    }
}

/// Move `src`'s node content into `id`; `src` is left as a dead node.
fn become_expr(body: &mut Body, id: ExprId, src: ExprId) {
    if id == src {
        return;
    }
    body.exprs[id] = body.take_expr(src);
}

// -----------------------------------------------------------------------
// Phase 1 + 2
// -----------------------------------------------------------------------

/// What a candidate parameter is used for. A parameter qualifies exactly when
/// every use agrees on one field, so this is that agreement or its failure —
/// resolved to a fixpoint, since a use may be "whatever the position I forward
/// to resolves to".
#[derive(Clone, Copy, PartialEq, Eq)]
enum FieldUse {
    /// Nothing decided yet: unread, or only forwarded to positions that are
    /// themselves still unresolved.
    Unresolved,
    /// Every use so far reads this field.
    Field(u32),
    /// Escapes whole, is assigned through, or reads two different fields.
    Invalid,
}

impl FieldUse {
    fn meet(self, other: Self) -> Self {
        match (self, other) {
            (Self::Invalid, _) | (_, Self::Invalid) => Self::Invalid,
            (Self::Unresolved, x) | (x, Self::Unresolved) => x,
            (Self::Field(a), Self::Field(b)) if a == b => Self::Field(a),
            (Self::Field(_), Self::Field(_)) => Self::Invalid,
        }
    }
}

fn collect_and_validate(
    project: &NirPackage,
    gate: &mut FunctionGate,
    state: &mut SroaParamState,
) -> IndexMap<(FnKey, usize), SroaInfo> {
    let type_table = project.type_table.borrow();
    let types = &*type_table;
    let structs = StructDecls::new(&project.structs);
    let struct_fields = structs.field_types();
    let own = state.0.refresh(project, gate.exec(), |f| {
        f.body.as_ref().map(|body| OwnWrites::of(body, types))
    });
    let (reachable_writes, write_targets) = transitive_reachable_writes(project, own);

    let dirty = gate.dirty_funcs(GatedPass::SroaParam, project.functions.len());
    let functions = &project.functions;
    let reshapes = &project.reshapes;
    let per_function = gate.exec().map(&dirty, |fid| {
        let mut found: Vec<((FnKey, usize), SroaInfo)> = Vec::new();
        let func = functions[fid.index()].borrow();
        let Some(key) = func.id else { return found };
        if !is_eligible(&func) {
            return found;
        }
        let reshape = reshapes.get(&key);
        // A receiver is fair game like any parameter, a trait method's included:
        // the original function survives this pass for the calls it cannot
        // retarget — see `mint_scalarized_clones`.
        for (pi, param) in func.params.iter().enumerate() {
            // Taking the parameter's address needs no guard of its own: `&p`
            // reads `p` whole, which `param_field_use` rejects, and a boxed
            // parameter is read through its shadow local.
            //
            // A retained parameter keeps its identity, which a field snapshot
            // drops. A cell of a reference retains the referent its payload
            // names, which the rewrite passes on unchanged.
            if func.retains.iter().any(|s| s == &param.name)
                && types
                    .cell_payload(param.type_id)
                    .is_none_or(|payload| types.spelled_ref_pointee(payload).is_none())
            {
                continue;
            }
            let Some(mut info) = candidate_info_for(param.type_id, types, &structs) else {
                continue;
            };
            // A struct this position was already unwrapped from reaches itself
            // through its one field, and unwrapping it again would never end.
            if reshape.is_some_and(|r| {
                matches!(r.shape(pi), ParamShape::Narrowed(path)
                    if path.iter().any(|p| p.struct_key == info.struct_key))
            }) {
                continue;
            }
            info.form = func.body.as_ref().map_or(FieldForm::Value, |body| {
                param_field_form(body, param.local_index)
            });
            // A `&` of the field would make the call site pass
            // `&place.f`, and `sroa` mishandles that shape: it decomposes the
            // caller's struct, rewrites the argument, and leaves the reads the
            // inliner had already planted behind — dropping the binding while
            // they still name it. Left alone until that is fixed, so these call
            // sites keep the form they had.
            if info.form == FieldForm::Shared {
                continue;
            }
            let reach = WriteReach {
                writes: &reachable_writes[key.index()],
                targets: &write_targets,
                type_table: types,
                struct_fields: &struct_fields,
            };
            let object = types
                .heap_object_key(info.struct_type)
                .expect("a struct or a cell is a heap object");
            if param_snapshot_unsound(&func, pi, &[object], &reach) {
                continue;
            }
            found.push(((key, pi), info));
        }
        found
    });
    let mut candidates: IndexMap<(FnKey, usize), SroaInfo> =
        per_function.into_iter().flatten().collect();
    if candidates.is_empty() {
        return candidates;
    }

    // Phase 2: resolve each param to the one field it reads, dropping the ones
    // that escape or disagree — one fixpoint, since a param forwarded to another
    // candidate position takes its answer from there.
    // A function's positions sit together, as `per_function` collected them.
    let mut keys: Vec<FnKey> = candidates.keys().map(|&(key, _)| key).collect();
    keys.dedup();
    let forwards: IndexMap<FnKey, IndexMap<u32, Vec<(FnKey, usize)>>> = keys
        .iter()
        .copied()
        .zip(gate.exec().map(&keys, |key| {
            let func = functions[key.index()].borrow();
            whole_forwards(
                func.body
                    .as_ref()
                    .expect("is_eligible rejects a body-less function"),
            )
        }))
        .collect();
    let mut shared_by_type: IndexMap<TypeId, Vec<TypeId>> = IndexMap::default();
    loop {
        let entries: Vec<(&(FnKey, usize), &SroaInfo)> = candidates.iter().collect();
        let uses = gate.exec().map(&entries, |&(&(key, pi), info)| {
            let func = functions[key.index()].borrow();
            let local_index = func.params[pi].local_index;
            let body = func
                .body
                .as_ref()
                .expect("is_eligible rejects a body-less function");
            // Handed whole to a position taking its field as `&mut`, the param
            // becomes that argument as it stands, so it must hold the field the
            // same way: held by value it is a copy, and the callee's writes land
            // on the copy.
            let widens = info.form == FieldForm::Value
                && forwards[&key].get(&local_index).is_some_and(|positions| {
                    positions.iter().any(|position| {
                        candidates
                            .get(position)
                            .is_some_and(|target| target.form == FieldForm::Mutable)
                    })
                });
            (widens, param_field_use(body, local_index, &candidates))
        });
        let mut invalid: IndexSet<(FnKey, usize)> = IndexSet::default();
        let mut resolved: Vec<((FnKey, usize), u32)> = Vec::new();
        let mut widened: Vec<(FnKey, usize)> = Vec::new();
        for ((&k, info), (widens, field_use)) in entries.into_iter().zip(uses) {
            if widens {
                widened.push(k);
            }
            match field_use {
                FieldUse::Invalid => {
                    invalid.insert(k);
                }
                FieldUse::Field(fi) if fi != info.field_index => {
                    resolved.push((k, fi));
                }
                FieldUse::Field(_) | FieldUse::Unresolved => {}
            }
        }
        for (k, fi) in &resolved {
            let info = &mut candidates[k];
            let fields = structs
                .object_fields(info.struct_type, types)
                .expect("a candidate's struct is declared");
            let Some(&(field_name, field_type)) = fields.get(*fi as usize) else {
                invalid.insert(*k);
                continue;
            };
            info.field_index = *fi;
            field_name.clone_into(&mut info.field_name);
            info.inner_type_id = field_type;
        }
        for k in &widened {
            candidates[k].form = FieldForm::Mutable;
        }
        if invalid.is_empty() && resolved.is_empty() && widened.is_empty() {
            // Converged, so a param still holding no field never names one, and
            // a field the rewrite cannot make a parameter is out too. Both are
            // dropped inside the loop, not after it: a param that forwards to a
            // dropped position loses the answer it was taking from there, and
            // must be re-checked. `TreeMap::get(&self)` reads `self.root` and
            // hands `self` to `search_in_node(&self)`, which only ever forwards
            // to itself and so resolves to nothing — dropping it after the
            // fixpoint left `get` scalarized around a position that no longer
            // existed.
            // A field held by value is a snapshot, which a write into what it
            // shares stales: `f(&mut h.data, &h)` truncating the list `h.data`
            // names leaves a by-value `data` whose `used` the optimizer trusts.
            let before = candidates.len();
            candidates.retain(|&(key, pi), info| {
                info.field_index != u32::MAX
                    && is_sroa_eligible_inner_type(info.inner_type_id, &type_table)
                    && (info.form != FieldForm::Value || {
                        let shared =
                            shared_by_type.entry(info.inner_type_id).or_insert_with(|| {
                                let mut shared = IndexSet::default();
                                by_value_structs(
                                    info.inner_type_id,
                                    types,
                                    &struct_fields,
                                    &mut shared,
                                );
                                shared.into_iter().collect()
                            });
                        let reach = WriteReach {
                            writes: &reachable_writes[key.index()],
                            targets: &write_targets,
                            type_table: types,
                            struct_fields: &struct_fields,
                        };
                        !param_snapshot_unsound(
                            &functions[key.index()].borrow(),
                            pi,
                            shared,
                            &reach,
                        )
                    })
            });
            if candidates.len() == before {
                break;
            }
            continue;
        }
        for k in &invalid {
            candidates.swap_remove(k);
        }
    }

    candidates
}

/// A provisional candidate: the struct is known, the field is not. A one-field
/// struct resolves immediately; anything wider waits for the use fixpoint,
/// which is also what rejects a param that reads more than one.
fn candidate_info_for(
    param_type: TypeId,
    type_table: &TypeTable,
    structs: &StructDecls<'_>,
) -> Option<SroaInfo> {
    let struct_type = struct_behind_ref(param_type, type_table)?;
    let fields = structs.object_fields(struct_type, type_table)?;
    // Seed on field 0; a wider struct has this overwritten once its uses agree.
    let &(field_name, field_type) = fields.first()?;
    Some(SroaInfo {
        struct_type,
        struct_key: wrapper_key(struct_type, type_table),
        inner_type_id: field_type,
        field_name: field_name.to_string(),
        field_index: if fields.len() == 1 { 0 } else { u32::MAX },
        form: FieldForm::Value,
        scalar_type_id: field_type,
    })
}

/// A wrapper field that has no Wasm value cannot become a parameter: the call
/// site would pass a local codegen never declares.
///
/// What decides is the type the field ends at, not the shape around it. A
/// reference is transparent at the WIR level, so `&()` leaves nothing on the
/// stack just as `()` does, and a newtype stands for whatever it wraps.
fn is_sroa_eligible_inner_type(type_id: TypeId, type_table: &TypeTable) -> bool {
    let mut ty = type_table.representation_head(type_id);
    while let ResolvedType::Ref(inner) | ResolvedType::MutRef(inner) = type_table.get(ty) {
        ty = type_table.representation_head(*inner);
    }
    ty != TypeTable::UNIT && ty != TypeTable::NEVER
}

/// Whether `type_id` is an object with fields this pass unwraps: a struct, or a
/// cell, whose one field is `value`.
fn is_wrapper(type_id: TypeId, type_table: &TypeTable) -> bool {
    type_table.struct_parts(type_id).is_some() || type_table.cell_payload(type_id).is_some()
}

fn struct_key_of(type_id: TypeId, type_table: &TypeTable) -> Option<TypeId> {
    is_wrapper(type_id, type_table).then(|| wrapper_key(type_id, type_table))
}

/// The key one kind of wrapper is matched by: a cell's [`TypeTable::cell_key`],
/// so a `&mut T` argument at any layer matches the `&T` parameter it coerces
/// to.
fn wrapper_key(wrapper: TypeId, type_table: &TypeTable) -> TypeId {
    if type_table.cell_payload(wrapper).is_some() {
        return type_table.cell_key(wrapper);
    }
    wrapper
}

/// The struct a reference `type_id` points to.
fn referenced_struct(type_id: TypeId, type_table: &TypeTable) -> Option<TypeId> {
    match type_table.get(type_id) {
        ResolvedType::Ref(inner) | ResolvedType::MutRef(inner)
            if type_table.struct_parts(*inner).is_some() =>
        {
            Some(*inner)
        }
        _ => None,
    }
}

/// The wrapper `type_id` names, whether it is the wrapper or one reference to
/// a struct.
fn struct_behind_ref(type_id: TypeId, type_table: &TypeTable) -> Option<TypeId> {
    if is_wrapper(type_id, type_table) {
        return Some(type_id);
    }
    referenced_struct(type_id, type_table)
}

/// What [`param_snapshot_unsound`] weighs a candidate against: everything the
/// callee may write other than through the candidate itself.
struct WriteReach<'a> {
    writes: &'a ReachableWrites,
    targets: &'a WriteTargets,
    type_table: &'a TypeTable,
    struct_fields: &'a StructFieldTypes,
}

/// Reject a reference candidate whose call-time snapshot the callee could
/// invalidate through another access path: a write landing on a `stale` struct
/// that an aliasing global write or a sibling param can *reach* —
/// `f(&s.m, &mut s)`, or a `&mut` hidden in a by-value field. A cell counts,
/// `&x` of an address-taken local lowering to a read of the one cell.
fn param_snapshot_unsound(
    func: &NirFunction,
    pi: usize,
    stale: &[TypeId],
    reach: &WriteReach<'_>,
) -> bool {
    let type_table = reach.type_table;
    let param_type = func.params[pi].type_id;
    if referenced_struct(param_type, type_table).is_none()
        && type_table.cell_payload(param_type).is_none()
    {
        return false;
    }
    stale.iter().any(|&struct_key| {
        may_write_aliasing_location(
            reach.writes,
            struct_key,
            reach.targets,
            type_table,
            reach.struct_fields,
        ) || func.params.iter().enumerate().any(|(pj, other)| {
            pj != pi && {
                let mut visited = IndexSet::default();
                mut_reachable_contains(
                    other.type_id,
                    param_root_writable(other.type_id, type_table),
                    struct_key,
                    type_table,
                    reach.struct_fields,
                    &mut visited,
                )
            }
        })
    })
}

/// The structs a by-value `ty` holds without a reference between: what a
/// snapshot of it shares with the place it was read from. The optimizer takes a
/// by-value parameter's fields as no one else's to write, so a write landing on
/// any of these stales the snapshot as surely as one replacing it.
fn by_value_structs(
    ty: TypeId,
    type_table: &TypeTable,
    struct_fields: &StructFieldTypes,
    out: &mut IndexSet<TypeId>,
) {
    if let Some(contents) = struct_contents(ty, type_table, struct_fields) {
        if out.insert(ty) {
            for &held in contents {
                by_value_structs(held, type_table, struct_fields, out);
            }
        }
        return;
    }
    // An instance with no listed struct may hold its arguments by value; a
    // resource is a handle, holding none.
    if let Some((_, type_args)) = type_table.instance_parts(ty)
        && !matches!(type_table.get(ty), ResolvedType::Resource { .. })
    {
        if out.insert(ty) {
            for &arg in type_args {
                by_value_structs(arg, type_table, struct_fields, out);
            }
        }
    } else if let ResolvedType::Newtype { base_type, .. } = type_table.get(ty) {
        by_value_structs(*base_type, type_table, struct_fields, out);
    }
}

/// What a struct type holds by value, whichever spelling names it: its declared
/// fields, or for one the package declares no fields for (`List<T>`, a builtin
/// aggregate), its type arguments, which may still sit in it by value. `None`
/// for anything but a struct.
fn struct_contents<'a>(
    ty: TypeId,
    type_table: &'a TypeTable,
    struct_fields: &'a StructFieldTypes,
) -> Option<&'a [TypeId]> {
    let (_, type_args) = type_table.struct_parts(ty)?;
    Some(struct_fields.of_type(ty, type_table).unwrap_or(type_args))
}

/// Whether a parameter's *own* storage can be written through: the pointee of a
/// `&mut`, a cell's included. Everything else arrives as a copy or a read-only
/// handle — but its interior may still hand out a mutable reference, which
/// [`mut_reachable_contains`] picks up.
fn param_root_writable(param_type: TypeId, type_table: &TypeTable) -> bool {
    type_table.is_spelled_mut_ref(param_type)
}

/// Whether a write can land on a location reachable from `ty` whose heap
/// object key is `target`.
///
/// `writable` says the location being visited is one the callee can write. That
/// is a property of the location, not of the walk's depth: a `&mut` pointee and
/// a `&mut` cell are writable wherever they appear, a shared pointee never is,
/// and a component of a writable aggregate inherits it. So a by-value
/// `Holder { r: &mut i32 }` is a copy whose `r` still writes the caller's cell,
/// while a by-value `M` writes nothing.
fn mut_reachable_contains(
    ty: TypeId,
    writable: bool,
    target: TypeId,
    type_table: &TypeTable,
    struct_fields: &StructFieldTypes,
    visited: &mut IndexSet<(TypeId, bool)>,
) -> bool {
    if !visited.insert((ty, writable)) {
        return false;
    }
    if let Some(contents) = struct_contents(ty, type_table, struct_fields) {
        if writable && ty == target {
            return true;
        }
        return contents.iter().any(|&held| {
            mut_reachable_contains(held, writable, target, type_table, struct_fields, visited)
        });
    }
    if let Some(payload) = type_table.cell_payload(ty) {
        let cell_writable = type_table.is_spelled_mut_ref(ty);
        if cell_writable && type_table.cell_key(ty) == target {
            return true;
        }
        return mut_reachable_contains(
            payload,
            cell_writable,
            target,
            type_table,
            struct_fields,
            visited,
        );
    }
    if let Some((_, type_args)) = type_table.instance_parts(ty) {
        if writable && ty == target {
            return true;
        }
        return type_args.iter().any(|&t| {
            mut_reachable_contains(t, writable, target, type_table, struct_fields, visited)
        });
    }
    let (inner, inner_writable) = match type_table.get(ty) {
        ResolvedType::MutRef(inner) => (*inner, true),
        ResolvedType::Ref(inner) => (*inner, false),
        ResolvedType::BuiltinArray(inner)
        | ResolvedType::Newtype {
            base_type: inner, ..
        } => (*inner, writable),
        _ => return false,
    };
    mut_reachable_contains(
        inner,
        inner_writable,
        target,
        type_table,
        struct_fields,
        visited,
    )
}

/// What a function may write, as far as this pass can attribute it to a name.
#[derive(Clone)]
enum ReachableWrites {
    /// An unresolved indirect call: any global **and** any captured location.
    ///
    /// This is the pass's only account of closure captures. A `fn mut()` value
    /// carries them in a functor struct its *type* does not mention, so no
    /// type-directed query can see them, and invoking it is the only way to
    /// reach them. Every query over `Opaque` MUST therefore answer
    /// conservatively; narrowing it un-guards every capture.
    Opaque,
    Named(TargetSet),
}

impl ReachableWrites {
    fn absorb(&mut self, other: &ReachableWrites) -> bool {
        match (&mut *self, other) {
            (ReachableWrites::Opaque, _) => false,
            (slot, ReachableWrites::Opaque) => {
                *slot = ReachableWrites::Opaque;
                true
            }
            (ReachableWrites::Named(acc), ReachableWrites::Named(more)) => acc.absorb(more),
        }
    }
}

/// Every global a write can name, by position, with its declared type: `None`
/// for a name no global declares, which is why the names a body writes join the
/// declared ones.
struct WriteTargets(IndexMap<(ModuleSource, String), Option<TypeId>>);

/// A set of [`WriteTargets`] positions. A function's reachable writes are
/// unioned up the call graph to a fixpoint, so a union is one OR per word.
#[derive(Clone, Default)]
struct TargetSet(Vec<u64>);

impl TargetSet {
    fn insert(&mut self, target: usize) {
        let word = target / 64;
        if self.0.len() <= word {
            self.0.resize(word + 1, 0);
        }
        self.0[word] |= 1 << (target % 64);
    }

    /// Add `other`'s members, answering whether any was new.
    fn absorb(&mut self, other: &TargetSet) -> bool {
        if self.0.len() < other.0.len() {
            self.0.resize(other.0.len(), 0);
        }
        let mut grew = false;
        for (word, more) in self.0.iter_mut().zip(&other.0) {
            grew |= *more & !*word != 0;
            *word |= more;
        }
        grew
    }

    fn iter(&self) -> impl Iterator<Item = usize> + '_ {
        self.0.iter().enumerate().flat_map(|(w, &word)| {
            (0..64)
                .filter(move |bit| word & (1 << bit) != 0)
                .map(move |bit| w * 64 + bit)
        })
    }
}

/// What one body writes itself, before its callees' writes join in.
#[derive(Debug, PartialEq)]
struct OwnWrites {
    globals: IndexSet<(ModuleSource, String)>,
    indirect: bool,
    /// The callees whose writes reach what runs after their call. A call typed
    /// `!` never hands control back, so what it writes reaches no snapshot read.
    callees: Vec<usize>,
}

impl OwnWrites {
    fn of(body: &Body, type_table: &TypeTable) -> Self {
        let mut own = Self {
            globals: IndexSet::default(),
            indirect: false,
            callees: Vec::new(),
        };
        for e in reachable_exprs(body) {
            let node = &body.exprs[e];
            match &node.kind {
                ExprKind::GlobalVarSet {
                    module_source,
                    name,
                    ..
                } => {
                    own.globals.insert((module_source.clone(), name.clone()));
                }
                ExprKind::Assign { target, .. } => {
                    if let Some(g) = global_place_root(body, *target) {
                        own.globals.insert(g);
                    }
                }
                ExprKind::Call { func_id, .. } if !type_table.is_never(node.type_id) => {
                    own.callees.push(func_id.index());
                }
                ExprKind::IndirectCall { .. } => own.indirect = true,
                _ => {}
            }
        }
        own
    }
}

/// The body scans [`transitive_reachable_writes`] reads, kept across rounds.
#[derive(Default)]
pub struct SroaParamState(BodyMemo<Option<OwnWrites>>);

/// The global a write-target place is rooted at, seeing through projections, so
/// an in-place `G.field = …` counts as a write to `G`, not only a `GlobalVarSet`.
fn global_place_root(body: &Body, target: ExprId) -> Option<(ModuleSource, String)> {
    match &body.exprs[target].kind {
        ExprKind::GlobalVarGet {
            module_source,
            name,
        } => Some((module_source.clone(), name.clone())),
        ExprKind::FieldAccess { expr: inner, .. }
        | ExprKind::Index { expr: inner, .. }
        | ExprKind::VariantPayload { expr: inner, .. }
        | ExprKind::Cast { expr: inner, .. }
        | ExprKind::Unary {
            op: NirUnaryOp::Deref,
            expr: inner,
        } => inner.as_expr().and_then(|e| global_place_root(body, e)),
        _ => None,
    }
}

/// Per-function write summary (indexed by function position): a caller inherits
/// everything its callees may write, so an indirect call anywhere below it makes
/// it [`Opaque`](ReachableWrites::Opaque). A monotone worklist over the reverse
/// call graph.
fn transitive_reachable_writes(
    project: &NirPackage,
    own: &[Option<OwnWrites>],
) -> (Vec<ReachableWrites>, WriteTargets) {
    let mut targets = WriteTargets(
        project
            .globals
            .iter()
            .map(|g| ((g.module_source.clone(), g.name.clone()), Some(g.ty)))
            .collect(),
    );
    let declared = targets.0.len();
    let n = own.len();
    let mut writes: Vec<ReachableWrites> = Vec::with_capacity(n);
    let mut callers: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (i, own) in own.iter().enumerate() {
        let mut direct = TargetSet::default();
        let Some(own) = own else {
            // Another task may write any global.
            if project
                .builtin_declarations
                .may_suspend(&*project.functions[i].borrow())
            {
                (0..declared).for_each(|t| direct.insert(t));
            }
            writes.push(ReachableWrites::Named(direct));
            continue;
        };
        for &c in &own.callees {
            assert!(c < n, "function {i} calls {c}, which is not in the store");
            callers[c].push(i);
        }
        if own.indirect {
            writes.push(ReachableWrites::Opaque);
            continue;
        }
        for g in &own.globals {
            let entry = targets.0.entry(g.clone());
            direct.insert(entry.index());
            entry.or_insert(None);
        }
        writes.push(ReachableWrites::Named(direct));
    }
    let mut queued = vec![true; n];
    let mut work: Vec<usize> = (0..n).collect();
    while let Some(c) = work.pop() {
        queued[c] = false;
        let callee_set = writes[c].clone();
        for &caller in &callers[c] {
            if writes[caller].absorb(&callee_set) && !queued[caller] {
                queued[caller] = true;
                work.push(caller);
            }
        }
    }
    (writes, targets)
}

/// Whether `writes` can land on a location aliasing a `&target` pointee, and so
/// stale a call-time snapshot of that reference param.
/// [`Opaque`](ReachableWrites::Opaque) answers `true` unconditionally.
fn may_write_aliasing_location(
    writes: &ReachableWrites,
    target: TypeId,
    targets: &WriteTargets,
    type_table: &TypeTable,
    struct_fields: &StructFieldTypes,
) -> bool {
    match writes {
        ReachableWrites::Opaque => true,
        ReachableWrites::Named(set) => set.iter().any(|t| match targets.0[t] {
            Some(ty) => {
                let mut visited = IndexSet::default();
                mut_reachable_contains(ty, true, target, type_table, struct_fields, &mut visited)
            }
            None => true,
        }),
    }
}

// -----------------------------------------------------------------------
// Phase 2 — use checker (arena)
// -----------------------------------------------------------------------

impl FieldForm {
    fn of(self, type_table: &mut TypeTable, inner: TypeId) -> TypeId {
        match self {
            Self::Value => inner,
            Self::Shared => type_table.make_ref(inner),
            Self::Mutable => type_table.make_mut_ref(inner),
        }
    }

    fn ref_op(self) -> Option<NirUnaryOp> {
        match self {
            Self::Value => None,
            Self::Shared => Some(NirUnaryOp::Ref),
            Self::Mutable => Some(NirUnaryOp::MutRef),
        }
    }
}

/// The form in which the body holds param `idx`'s field — the scalar
/// parameter's type, so `niri` reads the same signature codegen lowers.
///
/// Only a reference to the field *itself* counts, `&p.f` and not `&p.f.g`, and
/// it must agree exactly with what [`ref_of_scalarized`] absorbs: a form
/// claiming a reference the rewrite cannot find types the parameter as a
/// reference the body still reads as a value. Hence the reachable tree, which
/// [`param_field_use`] and [`rewrite_param_reads`] walk too — a reference only one
/// of the three sees is that disagreement.
fn param_field_form(body: &Body, idx: u32) -> FieldForm {
    let names = param_and_aliases(body, idx);
    let mut form = FieldForm::Value;
    for e in reachable_exprs(body) {
        let node = &body.exprs[e];
        let ExprKind::Unary { op, expr: inner } = &node.kind else {
            continue;
        };
        let refs_field = inner.as_expr().is_some_and(|e| {
            matches!(&body.exprs[e].kind, ExprKind::FieldAccess { expr: recv, .. }
                if names.iter().any(|&n| is_local_operand(body, *recv, n)))
        });
        if !refs_field {
            continue;
        }
        match op {
            NirUnaryOp::MutRef => return FieldForm::Mutable,
            NirUnaryOp::Ref => form = FieldForm::Shared,
            _ => {}
        }
    }
    form
}

/// The one field every use of param `local_index` reads, or why there isn't one.
fn param_field_use(
    body: &Body,
    idx: u32,
    candidates: &IndexMap<(FnKey, usize), SroaInfo>,
) -> FieldUse {
    let aliases = param_aliases(body, idx);
    let alias_lets: IndexSet<StmtId> = aliases.iter().map(|&(_, s)| s).collect();
    let interior = interior_bindings(body);
    let root = NodeRef::Block(body.root());
    let scope = UseScope {
        candidates,
        alias_lets: &alias_lets,
        interior: &interior,
    };
    // An alias handed on whole would need the callee's position rewritten
    // through it, which the call-site rewrite does not do, so it forwards to
    // no candidate.
    let alias_scope = UseScope {
        candidates: &IndexMap::default(),
        alias_lets: &alias_lets,
        interior: &interior,
    };
    aliases
        .iter()
        .fold(check_node(body, root, idx, &scope), |use_, &(alias, _)| {
            use_.meet(check_node(body, root, alias, &alias_scope))
        })
}

/// The locals that name what param `idx` holds, transitively: each bound once,
/// by an immutable `let` of `idx` or of another such local, and written
/// nowhere, not even through a field. LICM leaves one where it hoisted a read
/// of the param, and the clone a level down reads its field through it, so
/// seeing through it peels a nested chain in one run rather than one level per
/// optimizer round.
fn param_aliases(body: &Body, idx: u32) -> Vec<(u32, StmtId)> {
    let rebound = rebound_locals(body);
    let mut written: IndexSet<u32> = IndexSet::default();
    let mut lets: Vec<(u32, Operand, StmtId)> = Vec::new();
    body.for_each_reachable_node(|node| {
        written.extend(local_written_by(body, node));
        if let NodeRef::Stmt(s) = node
            && let StmtKind::Let {
                local_index,
                is_mut: false,
                value: Some(value),
                ..
            } = body.stmts[s].kind
        {
            lets.push((local_index, value, s));
        }
    });
    let mut aliases: Vec<(u32, StmtId)> = Vec::new();
    let mut named = vec![idx];
    while let Some(of) = named.pop() {
        for &(local, value, s) in &lets {
            if is_local_operand(body, value, of)
                && !rebound.contains(&local)
                && !written.contains(&local)
                && !aliases.iter().any(|&(a, _)| a == local)
            {
                aliases.push((local, s));
                named.push(local);
            }
        }
    }
    aliases
}

/// The param and the [aliases](param_aliases) naming what it holds.
fn param_and_aliases(body: &Body, idx: u32) -> Vec<u32> {
    std::iter::once(idx)
        .chain(param_aliases(body, idx).into_iter().map(|(a, _)| a))
        .collect()
}

/// What a use check walks: the candidates a whole param may be forwarded to,
/// and the `let`s binding an alias, whose read of the param is the alias's
/// uses, checked on their own.
struct UseScope<'a> {
    candidates: &'a IndexMap<(FnKey, usize), SroaInfo>,
    alias_lets: &'a IndexSet<StmtId>,
    interior: &'a IndexMap<u32, u32>,
}

impl UseScope<'_> {
    /// The local a write to `place` lands in: its root, or the local whose
    /// field the root holds where an [`Body::interior_binding`] binds it.
    fn written_root(&self, body: &Body, place: ExprId) -> Option<u32> {
        let mut root = place_root_local(body, place)?;
        while let Some(&holder) = self.interior.get(&root) {
            root = holder;
        }
        Some(root)
    }
}

/// Each [`Body::interior_binding`] in `body`, by the local it binds.
fn interior_bindings(body: &Body) -> IndexMap<u32, u32> {
    let mut interior = IndexMap::default();
    body.for_each_reachable_node(|node| {
        if let NodeRef::Stmt(s) = node
            && let Some((local, root)) = body.interior_binding(s)
        {
            interior.insert(local, root);
        }
    });
    interior
}

fn check_node(body: &Body, node: NodeRef, idx: u32, scope: &UseScope<'_>) -> FieldUse {
    match node {
        NodeRef::Expr(id) => return check_expr(body, id, idx, scope),
        NodeRef::Stmt(s) if scope.alias_lets.contains(&s) => return FieldUse::Unresolved,
        NodeRef::Stmt(_) | NodeRef::Block(_) | NodeRef::Pat(_) => {}
    }
    let mut use_ = FieldUse::Unresolved;
    body.for_each_child(node, |c| {
        use_ = use_.meet(check_node(body, c, idx, scope));
    });
    use_
}

fn check_expr(body: &Body, id: ExprId, idx: u32, scope: &UseScope<'_>) -> FieldUse {
    match &body.exprs[id].kind {
        // Bare local read reaching here (not consumed by a `&` parent)
        // is an unwrapped use → invalid.
        ExprKind::Local { index, .. } if *index == idx => FieldUse::Invalid,
        ExprKind::FieldAccess {
            expr: inner,
            field_index,
            ..
        } => {
            let (inner, field_index) = (*inner, *field_index);
            if is_local_operand(body, inner, idx) {
                return FieldUse::Field(field_index);
            }
            check_operand(body, inner, idx, scope)
        }
        ExprKind::Call { func_id, args, .. } => {
            let key = *func_id;
            let args: Vec<Operand> = args.iter().map(|a| a.expr).collect();
            args.iter()
                .enumerate()
                .fold(FieldUse::Unresolved, |acc, (i, &a)| {
                    acc.meet(check_call_arg(body, key, i, &args, a, idx, scope))
                })
        }
        ExprKind::Assign { target, value } => {
            let (target, value) = (*target, *value);
            if scope.written_root(body, target) == Some(idx) {
                return FieldUse::Invalid;
            }
            check_expr(body, target, idx, scope).meet(check_operand(body, value, idx, scope))
        }
        _ => {
            let mut use_ = FieldUse::Unresolved;
            body.for_each_child(NodeRef::Expr(id), |c| {
                use_ = use_.meet(check_node(body, c, idx, scope));
            });
            // `for_each_child` has no node to hand back for a promoted operand,
            // yet a read of the parameter inside one is still a use.
            body.for_each_operand(NodeRef::Expr(id), |op| {
                if op.as_expr().is_none() {
                    use_ = use_.meet(check_operand(body, op, idx, scope));
                }
            });
            use_
        }
    }
}

fn check_call_arg(
    body: &Body,
    callee: FnKey,
    pos: usize,
    args: &[Operand],
    arg: Operand,
    idx: u32,
    scope: &UseScope<'_>,
) -> FieldUse {
    let candidates = scope.candidates;
    if is_local_operand(body, arg, idx) {
        if forwarding_traps_call(body, callee, pos, args, candidates) {
            return FieldUse::Invalid;
        }
        // Passed on whole: this use reads whatever the callee's position reads,
        // which the fixpoint may not have settled yet.
        return match candidates.get(&(callee, pos)) {
            Some(info) if info.field_index != u32::MAX => FieldUse::Field(info.field_index),
            Some(_) => FieldUse::Unresolved,
            None => FieldUse::Invalid,
        };
    }
    // A promoted constant that is not the candidate local cannot reference it.
    let Some(arg) = arg.as_expr() else {
        return FieldUse::Unresolved;
    };
    check_expr(body, arg, idx, scope)
}

/// The call positions each local is handed to whole.
fn whole_forwards(body: &Body) -> IndexMap<u32, Vec<(FnKey, usize)>> {
    let mut forwards: IndexMap<u32, Vec<(FnKey, usize)>> = IndexMap::default();
    for e in reachable_exprs(body) {
        let ExprKind::Call { func_id, args, .. } = &body.exprs[e].kind else {
            continue;
        };
        for (pos, arg) in args.iter().enumerate() {
            if let Some(local) = operand_local(body, arg.expr) {
                forwards.entry(local).or_default().push((*func_id, pos));
            }
        }
    }
    forwards
}

/// Whether scalarizing this parameter would strand the call: a sibling position
/// needs a projection, and an impure argument after it blocks the reorder
/// [`plan_call_site`] would need. The call could then go nowhere — the clone
/// takes the wrapper this argument no longer holds, the original the field.
fn forwarding_traps_call(
    body: &Body,
    callee: FnKey,
    pos: usize,
    args: &[Operand],
    candidates: &IndexMap<(FnKey, usize), SroaInfo>,
) -> bool {
    let Some(first) = (0..args.len()).find(|p| *p != pos && candidates.contains_key(&(callee, *p)))
    else {
        return false;
    };
    !args[first + 1..]
        .iter()
        .all(|&op| is_pure_operand(body, op))
}

/// [`check_expr`] for an operand. Reaching the candidate local here means it was
/// read whole without a `&` parent consuming it — the same unwrapped use
/// the `Local` arm rejects, in the promoted form. Any other promoted value
/// cannot reference it, so it constrains nothing.
fn check_operand(body: &Body, op: Operand, idx: u32, scope: &UseScope<'_>) -> FieldUse {
    if is_local_operand(body, op, idx) {
        return FieldUse::Invalid;
    }
    op.as_expr()
        .map_or(FieldUse::Unresolved, |e| check_expr(body, e, idx, scope))
}

// -----------------------------------------------------------------------
// Phase 3a: callee body rewrite (arena)
// -----------------------------------------------------------------------

/// Mint one scalarized clone per function with a candidate parameter, leaving
/// the original untouched. Returns the original → clone map the call-site
/// rewrite retargets through.
fn mint_scalarized_clones(
    project: &mut NirPackage,
    candidates: &IndexMap<(FnKey, usize), SroaInfo>,
    touched: &mut IndexSet<usize>,
) -> IndexMap<FnKey, FnKey> {
    use cranelift_entity::EntityRef as _;

    let mut by_fn: IndexMap<FnKey, Vec<usize>> = IndexMap::default();
    for (key, pi) in candidates.keys() {
        by_fn.entry(*key).or_default().push(*pi);
    }

    let mut clones: IndexMap<FnKey, FnKey> = IndexMap::default();
    let mut next_id = project.next_func_id().index();
    for (key, positions) in &by_fn {
        let mut clone = project.functions[key.index()].borrow().clone();
        let origin = (clone.module_source.clone(), clone.name.clone());
        let mut reshape = project
            .reshapes
            .get(key)
            .cloned()
            .unwrap_or_else(|| Reshape::root(&clone));
        for pi in positions {
            let info = &candidates[&(*key, *pi)];
            let projection = SroaParamProjection {
                struct_key: info.struct_key,
                field_index: info.field_index,
                field_name: info.field_name.clone(),
                form: info.form,
            };
            let shape = reshape.shape_mut(*pi);
            match shape {
                ParamShape::Kept => *shape = ParamShape::Narrowed(vec![projection]),
                ParamShape::Narrowed(path) => path.push(projection),
                ParamShape::Dropped => unreachable!("a dropped parameter is no candidate"),
            }
        }
        let (name, method_name) = reshape.names();
        clone.name.clone_from(&name);
        if let (Some(info), Some(method)) = (&mut clone.method_info, method_name) {
            info.method_name = method;
        }
        // The name spells the clone's signature against its root, and this
        // pass runs once per fixpoint iteration and reaches one shape by more
        // than one route, so the clone this run wants may already stand under
        // it. A function `dae` or `drve` reshapes since is renamed for its new
        // shape, so whatever stands under the name takes what the name says.
        let func_key =
            FunctionRef::from_resolved(&clone, clone.module_source.clone()).function_id();
        if let Some(&existing) = project.func_index.get(&func_key) {
            // The scalar type where this run scalarizes, the source's elsewhere.
            let wanted: Vec<TypeId> = clone
                .params
                .iter()
                .enumerate()
                .map(|(pi, from)| {
                    candidates
                        .get(&(*key, pi))
                        .map_or(from.type_id, |info| info.scalar_type_id)
                })
                .collect();
            assert!(
                project.answers_calls(existing, &wanted, clone.return_type),
                "[NIR] sroa_param: {name} stands with another signature"
            );
            clones.insert(*key, existing);
            continue;
        }
        let id = FuncId::new(next_id);
        next_id += 1;
        clone.id = Some(id);
        clone.make_internal();

        let mut affected: Vec<Scalarized> = Vec::new();
        for pi in positions {
            let info = &candidates[&(*key, *pi)];
            let local_index = clone.params[*pi].local_index;
            affected.push(Scalarized {
                local: local_index,
                scalar_type_id: info.scalar_type_id,
                field_index: info.field_index,
                name: clone.params[*pi].name.clone(),
                ref_op: info.form.ref_op(),
            });
            clone.params[*pi].type_id = info.scalar_type_id;
            if let Some(local) = clone.locals.get_mut(local_index as usize) {
                local.type_id = info.scalar_type_id;
            }
        }
        if let Some(body) = clone.body.as_mut() {
            let aliased: Vec<Scalarized> = affected
                .iter()
                .flat_map(|s| {
                    param_aliases(body, s.local)
                        .into_iter()
                        .map(|(alias, _)| Scalarized {
                            local: alias,
                            name: clone.locals[alias as usize].name.clone(),
                            ..s.clone()
                        })
                })
                .collect();
            for s in &aliased {
                clone.locals[s.local as usize].type_id = s.scalar_type_id;
            }
            affected.extend(aliased);
            let retyped: Vec<(u32, TypeId)> = affected
                .iter()
                .map(|s| (s.local, s.scalar_type_id))
                .collect();
            body.retype_locals(&retyped);
            let root = body.root();
            rewrite_param_reads(body, NodeRef::Block(root), &affected);
        }

        project.func_index.insert(func_key, id);
        project.sroa_param_clones.insert(id);
        project.reshapes.insert(id, reshape);
        project.copy_function_strings(&origin, (clone.module_source.clone(), name));
        clones.insert(*key, id);
        // Pushed now, so a later source in this run reaching the same clone
        // finds it standing.
        assert_eq!(
            id.index(),
            project.functions.len(),
            "a FuncId is its position"
        );
        touched.insert(id.index());
        project.functions.push(FuncCell::new(clone));
    }
    clones
}

/// A parameter this clone scalarized, or an [alias](param_aliases) of one: the
/// local it occupies and its new type, the field it now stands for, and
/// whether it holds that field by reference.
#[derive(Clone)]
struct Scalarized {
    local: u32,
    scalar_type_id: TypeId,
    field_index: u32,
    name: String,
    /// The reference the param's type already carries, if any.
    ref_op: Option<NirUnaryOp>,
}

/// The affected param a `&`/`&mut` of a scalarized field access refers to, when
/// the param already holds that field by reference.
///
/// `&mut self.repr` on a `repr: &mut Array<u8>` param is `&mut (&mut …)`. The
/// extra reference is not just noise: it makes the local address-taken, which
/// stops `copy_prop` folding it back into the call and leaves a temporary per
/// call site where the field read used to sit inline.
fn ref_of_scalarized<'a>(
    body: &Body,
    id: ExprId,
    affected: &'a [Scalarized],
) -> Option<&'a Scalarized> {
    let ExprKind::Unary {
        op: op @ (NirUnaryOp::Ref | NirUnaryOp::MutRef),
        expr: inner,
    } = &body.exprs[id].kind
    else {
        return None;
    };
    let ExprKind::FieldAccess {
        expr: recv,
        field_index,
        ..
    } = &body.exprs[inner.as_expr()?].kind
    else {
        return None;
    };
    let (op, recv, field_index) = (*op, *recv, *field_index);
    affected.iter().find(|s| {
        s.ref_op == Some(op)
            && s.field_index == field_index
            && is_local_operand(body, recv, s.local)
    })
}

/// Pre-order: replace the SROA'd param's `FieldAccess` with the bare scalar
/// `Local`, keyed on the field index so `b.value.value` keeps its inner read.
///
/// A read of the whole param stands, retyped to the field it now holds: it
/// forwards to another scalarized position, and the multi-value split projects
/// `x.repr` off a stale wrapper type, emitting a field the field does not carry.
fn rewrite_param_reads(body: &mut Body, node: NodeRef, affected: &[Scalarized]) {
    if let NodeRef::Expr(id) = node {
        // `&mut self.f` where the param is already `&mut F`: the whole reference
        // becomes the param, not just its operand.
        if let Some(s) = ref_of_scalarized(body, id, affected) {
            body.exprs[id].kind = ExprKind::Local {
                index: s.local,
                name: s.name.clone(),
            };
            return;
        }
        // The SROA'd field access, and the param it reads. The receiver is
        // matched as an *operand*: a promoted value that extracts back to the
        // local reads it just as a skeleton `Local` does, and skipping that form
        // leaves a `f.buf` behind on a param whose type is now the field's.
        let read = if let ExprKind::FieldAccess {
            expr: inner,
            field_index,
            ..
        } = &body.exprs[id].kind
        {
            let (inner, field_index) = (*inner, *field_index);
            affected
                .iter()
                .find(|s| s.field_index == field_index && is_local_operand(body, inner, s.local))
        } else {
            None
        };
        if let Some(s) = read {
            // The node keeps its (field-scalar) type_id / span; its kind becomes
            // the read of the scalarized param.
            body.exprs[id].kind = ExprKind::Local {
                index: s.local,
                name: s.name.clone(),
            };
            return;
        }
        if let ExprKind::Local { index, .. } = &body.exprs[id].kind
            && let Some(s) = affected.iter().find(|s| s.local == *index)
        {
            body.exprs[id].type_id = s.scalar_type_id;
            return;
        }
    }
    let mut kids = Vec::new();
    body.for_each_child(node, |c| kids.push(c));
    for c in kids {
        rewrite_param_reads(body, c, affected);
    }
}

// -----------------------------------------------------------------------
// Phase 3b: call-site rewrite (arena)
// -----------------------------------------------------------------------

/// Retarget every call at a scalarized position to the clone. Callers land in
/// `touched`; the return reports the globals, which have no slot there.
fn rewrite_call_sites(
    project: &mut NirPackage,
    candidates: &IndexMap<(FnKey, usize), SroaInfo>,
    clones: &IndexMap<FnKey, FnKey>,
    exec: &Executor,
    touched: &mut IndexSet<usize>,
) -> bool {
    let mut sroa_positions: IndexMap<FnKey, (FnKey, IndexMap<usize, SroaInfo>)> =
        IndexMap::default();
    for ((key, pi), info) in candidates {
        let Some(clone) = clones.get(key) else {
            continue;
        };
        sroa_positions
            .entry(*key)
            .or_insert_with(|| (*clone, IndexMap::default()))
            .1
            .insert(*pi, info.clone());
    }

    let type_table_rc = project.type_table.clone();
    let rewritten = {
        let type_table = type_table_rc.borrow();
        let type_table: &TypeTable = &type_table;
        let functions = &project.functions;
        let reshapes = &project.reshapes;
        exec.indices_where(functions.len(), |i| {
            let mut func = functions[i].borrow_mut();
            let Some(key) = func.id else { return false };
            // Only a call to a candidate is rewritten. Asked before the body is
            // borrowed mutably, so a function holding none is not written.
            if !func.calls_any(|id| sroa_positions.contains_key(id)) {
                return false;
            }
            // Inside a clone the scalarized params already hold the field, so an
            // onward call at another candidate position passes them straight
            // through. Read from the package, not from this run's `clones`: a clone
            // minted on an earlier fixpoint iteration is still a clone, and losing
            // that fact projects the wrapper's field onto it a second time.
            let scalar_param_struct: IndexMap<u32, TypeId> = reshapes
                .get(&key)
                .map(|reshape| {
                    func.params
                        .iter()
                        .enumerate()
                        .filter_map(|(position, param)| match reshape.shape(position) {
                            ParamShape::Narrowed(path) => {
                                let held = path.last().expect("a narrowing projects a field");
                                Some((param.local_index, held.struct_key))
                            }
                            ParamShape::Kept => None,
                            ParamShape::Dropped => unreachable!("a dropped parameter is gone"),
                        })
                        .collect()
                })
                .unwrap_or_default();
            func.body.as_mut().is_some_and(|body| {
                let root = body.root();
                rewrite_calls_node(
                    body,
                    NodeRef::Block(root),
                    &sroa_positions,
                    &scalar_param_struct,
                    type_table,
                )
            })
        })
    };
    touched.extend(rewritten);
    let empty = IndexMap::default();
    let mut rewrote_global = false;
    for global in &mut project.globals {
        let body = global.init.slot_expr_mut().body_mut();
        let root = body.root();
        let type_table = type_table_rc.borrow();
        rewrote_global |= rewrite_calls_node(
            body,
            NodeRef::Block(root),
            &sroa_positions,
            &empty,
            &type_table,
        );
    }
    rewrote_global
}

/// Post-order: rewrite children first, then the call at this node.
fn rewrite_calls_node(
    body: &mut Body,
    node: NodeRef,
    sroa_positions: &IndexMap<FnKey, (FnKey, IndexMap<usize, SroaInfo>)>,
    scalar_param_struct: &IndexMap<u32, TypeId>,
    type_table: &TypeTable,
) -> bool {
    let mut kids = Vec::new();
    body.for_each_child(node, |c| kids.push(c));
    let mut changed = false;
    for c in kids {
        changed |= rewrite_calls_node(body, c, sroa_positions, scalar_param_struct, type_table);
    }
    if let NodeRef::Expr(id) = node {
        changed |= rewrite_call_expr(body, id, sroa_positions, scalar_param_struct, type_table);
    }
    changed
}

fn rewrite_call_expr(
    body: &mut Body,
    id: ExprId,
    sroa_positions: &IndexMap<FnKey, (FnKey, IndexMap<usize, SroaInfo>)>,
    scalar_param_struct: &IndexMap<u32, TypeId>,
    type_table: &TypeTable,
) -> bool {
    let ExprKind::Call { func_id, args, .. } = &body.exprs[id].kind else {
        return false;
    };
    let Some((clone, positions)) = sroa_positions.get(func_id).cloned() else {
        return false;
    };
    let span = body.exprs[id].span;
    let arg_ops: Vec<Operand> = args.iter().map(|a| a.expr).collect();
    // One verdict for the whole call, taken before anything is mutated. Deciding
    // per argument instead lets the parts disagree: a position that must forward
    // would be left on the original, which no longer takes its type.
    let plan = plan_call_site(body, &arg_ops, &positions, scalar_param_struct, type_table);
    if plan.iter().any(|(_, p)| *p == ArgPlan::Blocked) {
        assert!(
            !plan.iter().any(|(_, p)| *p == ArgPlan::Forwarded),
            "[NIR] sroa_param: a call this rewrite declines still forwards a \
             scalarized parameter, which the original cannot receive"
        );
        return false;
    }
    let mut rewritten: Vec<(usize, Operand)> = Vec::with_capacity(positions.len());
    for (pi, info) in &positions {
        let op = scalarized_arg(&arg_ops, *pi);
        rewritten.push((
            *pi,
            rewrite_arg_operand(body, op, info, scalar_param_struct, type_table, span),
        ));
    }
    let ExprKind::Call { func_id, args, .. } = &mut body.exprs[id].kind else {
        unreachable!("matched a Call above")
    };
    for (pi, op) in rewritten {
        args[pi].expr = op;
    }
    // Scalarizing position 0 replaces a method's receiver with a plain scalar,
    // so the call stops being one.
    if positions.contains_key(&0) {
        args.demote_receiver();
    }
    // The original keeps its shape for whatever this pass cannot see.
    *func_id = clone;
    true
}

/// What the rewrite does with one scalarized argument.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ArgPlan {
    /// Already the field: a caller parameter this pass scalarized from the same
    /// struct, handed over untouched. The call has to retarget, the original no
    /// longer taking the type this argument holds.
    Forwarded,
    /// A literal of the wrapper, which gives way to the field's initializer
    /// where it stood, moving no read.
    Unwrapped,
    /// Project `place.f` at the call site.
    Projected,
    /// Neither applies, so the call keeps the original.
    Blocked,
}

/// One verdict per scalarized position, decided together so the parts cannot
/// disagree over whether the call retargets.
///
/// A projection reads `place.f` where the callee read it after every argument,
/// so it moves ahead of the arguments to its right and an effect among those
/// could change what the callee would have seen —
/// `consume(&mut c, bump_val(&mut c))` is the shape. Forwarding resequences
/// nothing, having no read to move.
fn plan_call_site(
    body: &Body,
    args: &[Operand],
    positions: &IndexMap<usize, SroaInfo>,
    scalar_param_struct: &IndexMap<u32, TypeId>,
    type_table: &TypeTable,
) -> Vec<(usize, ArgPlan)> {
    let mut plan: Vec<(usize, ArgPlan)> = positions
        .iter()
        .map(|(pi, info)| {
            let op = scalarized_arg(args, *pi);
            (
                *pi,
                classify_arg(body, op, info, scalar_param_struct, type_table),
            )
        })
        .collect();
    let first_projection = plan
        .iter()
        .filter(|(_, p)| *p == ArgPlan::Projected)
        .map(|(pi, _)| *pi)
        .min();
    if let Some(first) = first_projection
        && !args
            .iter()
            .skip(first + 1)
            .all(|&op| is_pure_operand(body, op))
    {
        for (_, p) in &mut plan {
            if *p == ArgPlan::Projected {
                *p = ArgPlan::Blocked;
            }
        }
    }
    plan
}

/// Which plan an argument at a scalarized position admits.
///
/// A clone's own scalarized parameter is the reason to ask. Unwrapping chains:
/// `Formatter::write(&mut self)` reading only `self.buf` becomes
/// `write$sroa[self.buf](buf: &mut String)`, and a later round scalarizes that `String`
/// in turn. A caller already holding the inner `String` must not have
/// `Formatter`'s `buf` projected onto it a second time.
fn classify_arg(
    body: &Body,
    op: Operand,
    info: &SroaInfo,
    scalar_param_struct: &IndexMap<u32, TypeId>,
    type_table: &TypeTable,
) -> ArgPlan {
    // Matched as an operand, since the promoted form of that local reads it
    // just as the skeleton one does.
    if scalarized_from(body, op, scalar_param_struct) == Some(info.struct_key) {
        return ArgPlan::Forwarded;
    }
    if let Some(arg) = op.as_expr()
        && literal_field(body, peel_one_ref(body, arg), info, type_table).is_some()
    {
        return ArgPlan::Unwrapped;
    }
    // A promoted operand has no node to inspect, so take the value graph's type
    // for it and require the same proof as any other argument.
    let arg_ty = match op.as_expr() {
        Some(arg) => Some(body.exprs[peel_one_ref(body, arg)].type_id),
        None => op.as_value().and_then(|v| body.values.type_of(v)),
    };
    match arg_ty {
        Some(ty) if denotes_struct(ty, info.struct_key, type_table) => ArgPlan::Projected,
        _ => ArgPlan::Blocked,
    }
}

/// The struct a caller's own scalarized parameter came from, when `op` reads one.
fn scalarized_from(
    body: &Body,
    op: Operand,
    scalar_param_struct: &IndexMap<u32, TypeId>,
) -> Option<TypeId> {
    scalar_param_struct
        .iter()
        .find(|(local, _)| is_local_operand(body, op, **local))
        .map(|(_, key)| *key)
}

/// The single auto-ref wrapper [`rewrite_arg`] peels, so validation and rewrite
/// look at the same node.
fn peel_one_ref(body: &Body, arg: ExprId) -> ExprId {
    match &body.exprs[arg].kind {
        ExprKind::Unary {
            op: NirUnaryOp::Ref | NirUnaryOp::MutRef,
            expr: inner,
        } => inner.as_expr().unwrap_or(arg),
        _ => arg,
    }
}

/// Whether `ty` names the wrapper, directly or behind a reference.
fn denotes_struct(ty: TypeId, key: TypeId, type_table: &TypeTable) -> bool {
    struct_behind_ref(ty, type_table).map(|s| wrapper_key(s, type_table)) == Some(key)
}

/// The argument operand at a scalarized parameter position. The position exists
/// because the callee declares a parameter there, so a call reaching the rewrite
/// supplies one.
fn scalarized_arg(args: &[Operand], arg_idx: usize) -> Operand {
    *args.get(arg_idx).unwrap_or_else(|| {
        panic!("sroa_param: call has no argument at scalarized position {arg_idx}")
    })
}

/// Rewrite the argument at a scalarized parameter position, returning the
/// operand the call should carry from now on.
///
/// A skeleton argument is rewritten in place and handed back unchanged. A
/// promoted constant has no node to rewrite, so it takes the same field
/// projection [`rewrite_arg`]'s general case builds — `(<value>).f` over the
/// operand itself, moving to the call site the read the callee used to perform.
/// Leaving it alone is not an option: the callee's signature already names the
/// inner scalar.
fn rewrite_arg_operand(
    body: &mut Body,
    op: Operand,
    info: &SroaInfo,
    scalar_param_struct: &IndexMap<u32, TypeId>,
    type_table: &TypeTable,
    span: Span,
) -> Operand {
    // The promoted form of Case 2: the local already holds the field, so the
    // call carries it unchanged.
    if scalarized_from(body, op, scalar_param_struct) == Some(info.struct_key) {
        return op;
    }
    let Some(arg) = op.as_expr() else {
        return Operand::Expr(project_field(body, op, info, span));
    };
    rewrite_arg(body, arg, info, scalar_param_struct, type_table);
    op
}

fn rewrite_arg(
    body: &mut Body,
    arg: ExprId,
    info: &SroaInfo,
    scalar_param_struct: &IndexMap<u32, TypeId>,
    type_table: &TypeTable,
) {
    // Peel auto-ref wrappers (`&x`, `&mut x`).
    if let ExprKind::Unary {
        op: NirUnaryOp::Ref | NirUnaryOp::MutRef,
        expr: inner,
    } = &body.exprs[arg].kind
    {
        let inner = *inner;
        if let Some(inner_e) = inner.as_expr() {
            become_expr(body, arg, inner_e);
        }
    }

    if let Some(fe) = literal_field(body, arg, info, type_table) {
        let field = match info.form.ref_op() {
            None => fe,
            // The initializer is a value; the parameter takes the field under
            // the reference `project_field` would add.
            Some(op) => {
                let span = body.exprs[arg].span;
                body.exprs.push(ExprNode {
                    kind: ExprKind::Unary {
                        op,
                        expr: fe.into(),
                    },
                    type_id: info.scalar_type_id,
                    span,
                })
            }
        };
        become_expr(body, arg, field);
        return;
    }

    // Case 2: a local whose own param was SROA'd from the same struct.
    if scalarized_from(body, Operand::Expr(arg), scalar_param_struct) == Some(info.struct_key) {
        body.exprs[arg].type_id = info.scalar_type_id;
        return;
    }

    // Case 3: general — hand over the projection. The `&mut` peeled above was
    // the whole struct's; the one `project_field` adds is the field's.
    let moved = body.take_expr(arg);
    let orig = body.exprs.push(moved);
    let span = body.exprs[arg].span;
    let projected = project_field(body, orig.into(), info, span);
    become_expr(body, arg, projected);
}

/// Case 1 of [`rewrite_arg`]: `arg` is a literal of the wrapper, which unwraps
/// to the initializer of the field the callee reads, evaluated where the
/// literal was. Only a skeleton field is lifted in place; a promoted constant
/// field falls through to Case 3's `FieldAccess` (`(Wrapper{V}).f`, folded
/// later) since it has no node to become.
///
/// The other fields are dropped with the literal, so each must be something
/// whose evaluation nothing observes — a constant, or a local read. That is
/// the ordinary case for a record built to carry options at a call.
fn literal_field(
    body: &Body,
    arg: ExprId,
    info: &SroaInfo,
    type_table: &TypeTable,
) -> Option<ExprId> {
    let ExprKind::StructLiteral {
        struct_type,
        fields,
        ..
    } = &body.exprs[arg].kind
    else {
        return None;
    };
    if struct_key_of(*struct_type, type_table) != Some(info.struct_key)
        || !fields
            .iter()
            .all(|f| f.field_index == info.field_index || discardable_field(body, f.value))
    {
        return None;
    }
    fields
        .iter()
        .find(|f| f.field_index == info.field_index)?
        .value
        .as_expr()
}

/// The field a call site hands over in place of the wrapper: `source.f`, under
/// a fresh `&` / `&mut` when the scalar parameter takes it by reference.
fn project_field(body: &mut Body, source: Operand, info: &SroaInfo, span: Span) -> ExprId {
    let field = body.exprs.push(ExprNode {
        kind: ExprKind::FieldAccess {
            expr: source,
            field_index: info.field_index,
            field_name: info.field_name.clone(),
        },
        type_id: info.inner_type_id,
        span,
    });
    let Some(op) = info.form.ref_op() else {
        return field;
    };
    body.exprs.push(ExprNode {
        kind: ExprKind::Unary {
            op,
            expr: field.into(),
        },
        type_id: info.scalar_type_id,
        span,
    })
}

/// Whether dropping this field initializer with its literal is unobservable.
fn discardable_field(body: &Body, value: Operand) -> bool {
    value.as_expr().is_none_or(|e| {
        matches!(
            &body.exprs[e].kind,
            ExprKind::Local { .. } | ExprKind::PackedArray(_) | ExprKind::GlobalVarGet { .. }
        )
    })
}

// -----------------------------------------------------------------------
// Pinning
// -----------------------------------------------------------------------

/// Pinning rules, shared with DAE via [`super::dae::is_dae_sroa_eligible`].
/// `relax_closure_call = false` keeps closure `$call` functors pinned, their
/// function-table wrapper having snapshotted the signature, and one pin is added
/// here: a `$value_copy$T` helper is never a rewrite target. A concrete
/// trait-impl method is eligible, every post-mono call site being resolved.
fn is_eligible(func: &NirFunction) -> bool {
    is_dae_sroa_eligible(func, false) && !func.is_value_copy()
}
