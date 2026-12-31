//! Plan Wado's value-copy semantics: [`analyze::collect_seed_types`] names the
//! types the fold wraps in `$value_copy$T(…)` and
//! [`synthesize::synthesize_helpers`] generates a helper apiece. A wrap is
//! emitted only where the ownership analyses cannot prove a move, share or fresh
//! value, so every copy is necessary and nothing elides them later.

pub mod analyze;
pub mod callgraph;
pub mod confine;
pub mod flow;
pub mod funcset;
pub mod last_use;
pub mod modref;
pub mod observed;
pub mod ownership;
pub mod place;
pub mod points_to;
pub mod reach;
pub mod retention;
mod stored_values;
pub mod synthesize;

use crate::compiler_host::{SpanEmitter, in_span};
use crate::compiler_item::CompilerItem;
use crate::defs::DefId;
use crate::flat_package::FlatPackage;
use crate::hashmap::{IndexMap, IndexSet};
use crate::intrinsic::Intrinsic;
use crate::module_source::ModuleSource;
use crate::parallel::Executor;
use crate::tir;
use crate::tir::{
    BuiltinDeclarations, ResolvedType, TemplateId, TirExpr, TirExprKind, TirFunction, TypeId,
    TypeParamId,
};
use crate::type_table::{TypeMemo, TypeTable};
use funcset::{FuncKeyMap, FuncKeySet};

/// The `T` of a `builtin::copy_value::<T>` call, which is the helper the fold
/// rewrites the marker into. The seed and the rewrite must name the same one.
pub fn copy_value_type_arg(func: &tir::FunctionRef, type_args: &[TypeId]) -> Option<TypeId> {
    func.is_intrinsic(Intrinsic::CopyValue)
        .then(|| type_args[0])
}

/// The `T` of a `copy_value::<T>` call the source wrote, or `None` for any other
/// expression.
fn copy_marker_type_arg(expr: &TirExpr) -> Option<TypeId> {
    let TirExprKind::Call {
        func, type_args, ..
    } = &expr.kind
    else {
        return None;
    };
    copy_value_type_arg(func, type_args)
}

/// Whether the builtin `intrinsic` copies its array's elements as values, so
/// WIR build calls the element type's `$value_copy$` helper with no call edge
/// to it.
pub fn copies_array_elements(intrinsic: Intrinsic) -> bool {
    matches!(
        intrinsic,
        Intrinsic::ArrayClone
            | Intrinsic::ArrayClonePrefix
            | Intrinsic::ArrayCopy
            | Intrinsic::ArrayFill
    )
}

/// The element type `T` of a builtin call [`copies_array_elements`] holds of,
/// or `None` for any other expression.
fn copied_element_type_arg(expr: &TirExpr) -> Option<TypeId> {
    let TirExprKind::Call {
        func, type_args, ..
    } = &expr.kind
    else {
        return None;
    };
    if !func.intrinsic().is_some_and(copies_array_elements) {
        return None;
    }
    type_args.first().copied()
}

/// Which helper copies a type, keyed by the structural mangle that is the
/// helper's identity — and the one place a type becomes that key. The table
/// interns one logical type under several `TypeId`s, so an id key answers for
/// one of them only.
#[derive(Debug)]
pub struct ValueCopyHelpers<T> {
    by_key: IndexMap<String, T>,
    /// Memo over the types synthesis walked. A miss is unobservable — `get`
    /// derives the key instead.
    key_of: IndexMap<TypeId, String>,
}

impl<T> Default for ValueCopyHelpers<T> {
    fn default() -> Self {
        Self {
            by_key: IndexMap::default(),
            key_of: IndexMap::default(),
        }
    }
}

impl<T> ValueCopyHelpers<T> {
    pub fn insert(&mut self, type_id: TypeId, key: String, helper: T) {
        self.by_key.entry(key.clone()).or_insert(helper);
        self.key_of.insert(type_id, key);
    }

    #[must_use]
    pub fn get(&self, type_id: TypeId, type_table: &TypeTable) -> Option<&T> {
        if let Some(key) = self.key_of.get(&type_id) {
            return self.by_key.get(key);
        }
        self.by_key
            .get(&type_table.mangle_type_arg_for_generic(type_id))
    }

    pub fn map<U>(&self, mut f: impl FnMut(&T) -> U) -> ValueCopyHelpers<U> {
        ValueCopyHelpers {
            by_key: self.by_key.iter().map(|(k, v)| (k.clone(), f(v))).collect(),
            key_of: self.key_of.clone(),
        }
    }
}

/// Which `$value_copy$` helper copies each type, plus the return conventions
/// telling the fold whether a call result is owned (a move) or shared.
pub struct ValueCopyPlan {
    pub helpers: ValueCopyHelpers<(ModuleSource, String)>,
    /// What each function does with the storage its caller hands it.
    pub flow: flow::Flow,
    /// What each call writes into its receiver, as fields of the receiver's
    /// type: a read of one field is undisturbed by a call that writes another.
    pub mod_ref: modref::ModRef,
    /// The fields a reference may observe from outside the body assigning them, so
    /// an assignment through a parameter or a reference writes in place.
    pub observed_fields: observed::ObservedFields,
    /// What a `fn` value of each shape can hold, for `reach::StorageReach`.
    pub closure_captures: reach::ClosureCaptures,
    /// The projection each accessor returns out of its receiver, so a name
    /// taken from one resolves to the storage it stands for.
    pub return_paths: place::ReturnPaths,
    pub returns_owned: FuncKeySet,
    /// The parameters the returned values that are not owned project, so a
    /// call is fresh when *those* arguments are: a `[1, 2, 3]` builder
    /// finalized by `.build()` is not defensively copied.
    pub returns_projection: FuncKeyMap<Vec<usize>>,
    /// What each builtin declared about storage: where its result comes from,
    /// and which arguments it keeps beyond the call.
    pub builtins: BuiltinDeclarations,
    /// Per-call retention: which argument positions a direct call may persist a
    /// reference to, and where a bounded one lands. A local whose `&`/`&mut` is
    /// passed at a *retained* position has a reference escape and cannot be
    /// moved; passed anywhere else the reference is transient. Position 0 is the
    /// receiver.
    pub retention: retention::CallRetention,
    /// Per-functor-type retention: what a call through a function value of that
    /// type may keep, joined over every expression that mints one. The answer an
    /// indirect call reads, where no callee name is available.
    pub functor_rows: retention::FunctorRows,
    /// Functions whose first parameter is `&mut self` — the only methods that
    /// can mutate the caller's receiver storage. The last-use move analysis
    /// treats such a call's receiver as a sibling mutation, so a by-value
    /// argument aliasing it keeps its copy.
    pub mut_receiver_methods: FuncKeySet,
    /// The instances of `List`'s `index_assign`: a call to one is `xs[i] = v`,
    /// an assignment to an element (WEP 2026-10-13).
    pub list_element_assigns: FuncKeySet,
    /// `String::capacity` and the instances of `List::capacity`, the reads that
    /// tell a right-sized copy from a share.
    pub capacity_reads: FuncKeySet,
    /// Per-parameter confinement: a still-live value into a confined parameter
    /// needs no defensive copy (caller-side replacement for `param_escapes`),
    /// and one the callee hands back is a projection of the argument.
    pub confined_params: confine::ConfinedParams,
    /// Per-callee, which parameters are `&mut` — the only siblings that can
    /// mutate a shared by-value argument during the call. A confined by-value
    /// argument keeps its copy only when it aliases such a sibling.
    pub mut_ref_params: FuncKeyMap<Vec<bool>>,
    /// Methods whose receiver is a reference (`&self` / `&mut self`), so the
    /// call does not consume it. Used by the read-only-share analysis.
    pub ref_receiver_methods: FuncKeySet,
    /// Functions whose result aliases their receiver's storage (a shared
    /// projection / element read). Because it admits shared projections it
    /// must not feed the move / owned decision.
    pub returns_receiver_alias: FuncKeySet,
    /// Return types for which every closure `$call` — the complete set of
    /// indirect-call targets after closure lowering — returns owned, so an
    /// indirect call yielding that type is fresh.
    pub indirect_owned_returns: IndexSet<TypeId>,
}

pub fn plan(
    flat: &mut FlatPackage,
    builtins: BuiltinDeclarations,
    confined_params: confine::ConfinedParams,
    functors: &[tir::ClosureFunctor],
    specialized: &callgraph::SpecializedCalls,
    profiler: &dyn SpanEmitter,
    exec: &Executor,
) -> ValueCopyPlan {
    // Again: closure lifting has added its environment structs since `plan`
    // registered the rest.
    register_type_templates(flat);
    let seed = in_span(profiler, "lower/value_copy/seed", || {
        analyze::collect_seed_types(flat)
    });
    let helpers = in_span(profiler, "lower/value_copy/synthesize", || {
        synthesize::synthesize_helpers(flat, seed)
    });
    // Built after synthesis so the value-copy helpers (always owned) are present
    // in `flat.functions`, and shared: every summary below is a monotone
    // backward fixpoint over the same edges.
    let call_graph = in_span(profiler, "lower/value_copy/callgraph", || {
        callgraph::CallGraph::build(flat, specialized)
    });
    let closure_captures = in_span(profiler, "lower/value_copy/closure_captures", || {
        reach::ClosureCaptures::collect(flat)
    });
    let retained = in_span(profiler, "lower/value_copy/retention", || {
        retention::compute_retention(flat, &call_graph, &builtins, &closure_captures, specialized)
    });
    let functions: Vec<_> = flat.functions.iter().map(|f| f.borrow()).collect();
    let functions: Vec<&tir::TirFunction> = functions.iter().map(|f| &**f).collect();
    let bindings = in_span(profiler, "lower/value_copy/bindings", || {
        ownership::Bindings::collect(&functions, &flat.type_table.borrow(), exec)
    });
    // Three passes, because the paths gate the conventions
    // ([`hands_out_payload`]) and the conventions place the paths: a seed pass
    // without the gate breaks the knot.
    let seed_conventions = in_span(profiler, "lower/value_copy/conventions", || {
        ownership::compute_return_conventions(
            flat,
            &bindings,
            &call_graph,
            &place::ReturnPaths::default(),
            &builtins,
            &retained.calls,
            &confined_params,
        )
    });
    let return_paths = in_span(profiler, "lower/value_copy/return_paths", || {
        place::compute_return_paths(
            flat,
            &call_graph,
            &flat.type_table.borrow(),
            &seed_conventions.returns_owned,
            &builtins,
        )
    });
    let mut conventions = in_span(profiler, "lower/value_copy/conventions", || {
        ownership::compute_return_conventions(
            flat,
            &bindings,
            &call_graph,
            &return_paths,
            &builtins,
            &retained.calls,
            &confined_params,
        )
    });
    let flow = in_span(profiler, "lower/value_copy/flow", || {
        flow::compute(
            flat,
            &tir::struct_fields(&flat.structs),
            functors,
            &|func| hands_out_payload(func, &return_paths),
            exec,
        )
    });
    conventions
        .returns_owned
        .retain(|module, name| flow.returns_owned(module, name));
    let list_index_assign = match flat
        .type_table
        .borrow()
        .compiler_items()
        .template(CompilerItem::ListIndexAssign)
    {
        Some(TemplateId::Declared { def, .. }) => Some(def),
        _ => None,
    };
    let mut mut_receiver_methods = FuncKeySet::default();
    let mut ref_receiver_methods = FuncKeySet::default();
    let mut list_element_assigns = FuncKeySet::default();
    let mut capacity_reads = FuncKeySet::default();
    let mut_ref_params = mut_ref_params(flat);
    let type_table = flat.type_table.borrow();
    for f in &flat.functions {
        let f = f.borrow();
        let receiver = f.params.first().map(|p| p.type_id);
        if receiver.is_some_and(|ty| type_table.is_spelled_mut_ref(ty)) {
            mut_receiver_methods.insert(f.module_source.clone(), f.name.clone());
        }
        if receiver.is_some_and(|ty| type_table.is_spelled_reference(ty)) {
            ref_receiver_methods.insert(f.module_source.clone(), f.name.clone());
        }
        if f.def_id.is_some() && f.def_id == list_index_assign {
            list_element_assigns.insert(f.module_source.clone(), f.name.clone());
        }
        if matches!(
            f.compiler_item,
            Some(CompilerItem::ListCapacity | CompilerItem::StringCapacity)
        ) {
            capacity_reads.insert(f.module_source.clone(), f.name.clone());
        }
    }
    drop(type_table);
    let returns_receiver_alias = in_span(profiler, "lower/value_copy/receiver_alias", || {
        ownership::compute_receiver_alias(
            flat,
            &bindings,
            &call_graph,
            &return_paths,
            &flat.type_table.borrow(),
            &builtins,
            &ownership::OwnedCalls::new(
                &conventions.returns_owned,
                &conventions.returns_projection,
                &builtins,
                &retained.calls,
            ),
            &confined_params,
        )
    });
    drop(bindings);
    drop(functions);
    let indirect_owned_returns =
        ownership::compute_indirect_owned_returns(flat, &conventions.returns_owned);
    let mod_ref = in_span(profiler, "lower/value_copy/mod_ref", || {
        modref::compute_mod_ref(
            flat,
            &call_graph,
            &return_paths,
            &conventions.returns_owned,
            &builtins,
        )
    });
    let observed_fields = in_span(profiler, "lower/value_copy/observed", || {
        observed::compute(
            flat,
            &retained.calls,
            &mod_ref,
            &ref_receiver_methods,
            &closure_captures,
        )
    });
    ValueCopyPlan {
        helpers,
        flow,
        mod_ref,
        observed_fields,
        closure_captures,
        return_paths,
        returns_owned: conventions.returns_owned,
        returns_projection: conventions.returns_projection,
        builtins,
        retention: retained.calls,
        functor_rows: retained.rows,
        mut_receiver_methods,
        list_element_assigns,
        capacity_reads,
        confined_params,
        mut_ref_params,
        ref_receiver_methods,
        returns_receiver_alias,
        indirect_owned_returns,
    }
}

/// Per function, which parameters are `&mut`: what a call to it may write.
pub fn mut_ref_params(flat: &FlatPackage) -> FuncKeyMap<Vec<bool>> {
    let type_table = flat.type_table.borrow();
    let mut rows = FuncKeyMap::default();
    for f in &flat.functions {
        let f = f.borrow();
        let row = f
            .params
            .iter()
            .map(|p| type_table.is_spelled_mut_ref(p.type_id))
            .collect();
        rows.insert(f.module_source.clone(), f.name.clone(), row);
    }
    rows
}

/// Publish every variant declaration's case templates, and every struct's
/// field types, to the type table, which answers for them from then on.
pub fn register_type_templates(flat: &FlatPackage) {
    let mut type_table = flat.type_table.borrow_mut();
    for variant in &flat.variants {
        let cases: Vec<(String, u32, TypeId)> = variant
            .cases
            .iter()
            .map(|c| (c.name.clone(), c.index, c.payload))
            .collect();
        type_table.register_variant_cases(variant.def, cases);
    }
    type_table.register_variant_payloads();
    for s in &flat.structs {
        let fields = s.fields.iter().map(|f| f.type_id).collect();
        type_table.register_struct_fields(s.def, s.type_args.clone(), fields);
    }
}

/// Whether `func` hands a returned variant's payload out uncopied instead of
/// defending it — see [`analyze::returned_value`].
///
/// Only where a caller can name what it got, because the callee's one copy is
/// shared by every call site and moving it out multiplies it. Naming it means a
/// [`place::ReturnPath`] that stays inside the receiver's own storage — one
/// leaving through a `&` field lands somewhere the caller cannot place.
#[must_use]
pub fn hands_out_payload(func: &TirFunction, return_paths: &place::ReturnPaths) -> bool {
    return_paths
        .get(&func.module_source, &func.name)
        .is_some_and(|path| !path.through_ref)
}

/// Whether a value of `type_id` copies on every read and so carries no
/// storage or reference.
pub fn is_scalar_type(type_id: TypeId, type_table: &TypeTable) -> bool {
    type_table.is_primitive_like(type_id)
        || matches!(
            type_table.get(type_id),
            ResolvedType::Enum { .. } | ResolvedType::Unit
        )
}

/// True when a value of `type_id` must be deep-copied on assignment
/// or parameter passing.
///
/// `analyze::should_wrap` and `synthesize::make_field_copy` MUST
/// agree: a `true` here means `synthesize::generate_copy_function`
/// emits a non-identity helper, and every caller routes through it.
pub fn needs_value_copy(type_id: TypeId, type_table: &TypeTable) -> bool {
    needs_copy_in_env(type_id, None, type_table, 0, &mut IndexMap::default())
}

/// The answers of one [`needs_value_copy`] walk with no frame to resolve in,
/// by type and depth: types share payloads, so without them a walk visits a
/// payload once per path to it, exponentially many in a chain of variants
/// that each hold the next twice. The depth limit makes the depth part of the
/// answer.
type CopyWalk = IndexMap<(TypeId, usize), bool>;

/// [`needs_value_copy`], remembered for each type over one borrow of the type
/// table: no mutation outlives the borrow, so no answer goes stale. A walk
/// asks it of every expression, and each answer walks the type's members.
pub struct CopyNeeds<'a> {
    pub type_table: &'a TypeTable,
    answers: TypeMemo<bool>,
}

impl<'a> CopyNeeds<'a> {
    pub fn new(type_table: &'a TypeTable) -> Self {
        Self {
            type_table,
            answers: TypeMemo::default(),
        }
    }

    pub fn of(&self, type_id: TypeId) -> bool {
        self.answers
            .get_or_compute(type_id, || needs_value_copy(type_id, self.type_table))
    }
}

/// The instantiation environment a template-term payload id resolves its
/// `TypeParam`s in. Each arg is in the parent frame's terms; frames borrow
/// per descent, so classification never interns substituted types.
struct EnvFrame<'a> {
    /// The declaration `args` instantiate.
    template: DefId,
    args: &'a [TypeId],
    parent: Option<&'a EnvFrame<'a>>,
}

impl EnvFrame<'_> {
    /// What this frame gives `param`, where `param` is its template's.
    fn arg(&self, param: TypeParamId) -> Option<TypeId> {
        assert_eq!(
            param.owner, self.template,
            "a member names its template's parameters"
        );
        self.args.get(param.index as usize).copied()
    }
}

/// Recursion is bounded by variant-payload chains only; past this depth
/// `true` (copy) is the safe answer.
const NEEDS_COPY_DEPTH_LIMIT: usize = 32;

/// Resolve `projection` to a concrete type without interning: what the trait
/// it names, at the arguments it names, binds there. `None` when a part stays
/// abstract or monomorphization asked no such question.
fn resolve_projection_in_env(
    projection: &ResolvedType,
    env: Option<&EnvFrame<'_>>,
    type_table: &TypeTable,
) -> Option<TypeId> {
    let ResolvedType::AssocTypeProjection {
        param_id,
        assoc_name,
        args,
        owning_trait,
        trait_args,
        ..
    } = projection
    else {
        unreachable!("only a projection is resolved as one");
    };
    let resolve_all = |types: &[TypeId]| -> Option<Vec<TypeId>> {
        (types.iter())
            .map(|&ty| resolve_param_in_env(ty, env, type_table))
            .collect()
    };
    let trait_args = Some(resolve_all(trait_args)?);
    let args = resolve_all(args)?;
    let answered = |base: TypeId| {
        type_table.answered_projection(
            base,
            *owning_trait,
            trait_args.clone(),
            assoc_name,
            args.clone(),
        )
    };
    let concrete = resolve_param_in_env(*param_id, env, type_table)?;
    let concrete = type_table.peel_spelled_refs(concrete);
    if let Some(resolved) = answered(concrete) {
        return Some(resolved);
    }
    let base = type_table.representation_head(concrete);
    (base != concrete).then(|| answered(base)).flatten()
}

fn resolve_param_in_env(
    type_id: TypeId,
    env: Option<&EnvFrame<'_>>,
    type_table: &TypeTable,
) -> Option<TypeId> {
    if let ResolvedType::TypeParam { id, .. } = type_table.get(type_id) {
        let frame = env?;
        let arg = frame.arg(*id)?;
        return resolve_param_in_env(arg, frame.parent, type_table);
    }
    (!type_table.contains_type_param(type_id)).then_some(type_id)
}

fn needs_copy_in_env(
    type_id: TypeId,
    env: Option<&EnvFrame<'_>>,
    type_table: &TypeTable,
    depth: usize,
    walk: &mut CopyWalk,
) -> bool {
    if env.is_some() {
        return needs_copy_walked(type_id, env, type_table, depth, walk);
    }
    let key = (type_id, depth);
    if let Some(&answer) = walk.get(&key) {
        return answer;
    }
    let answer = needs_copy_walked(type_id, env, type_table, depth, walk);
    walk.insert(key, answer);
    answer
}

fn needs_copy_walked(
    type_id: TypeId,
    env: Option<&EnvFrame<'_>>,
    type_table: &TypeTable,
    depth: usize,
    walk: &mut CopyWalk,
) -> bool {
    if depth > NEEDS_COPY_DEPTH_LIMIT {
        return true;
    }
    // An affine value is one object that moves from place to place, never
    // copied (WEP: Affine Types). Asked last: the shape answers most types
    // without the walk over their members.
    copy_shaped(type_id, env, type_table, depth, walk) && !type_table.holds_affine_resource(type_id)
}

/// Whether a value of `type_id`'s shape is copied on assignment, its
/// affinity aside.
fn copy_shaped(
    type_id: TypeId,
    env: Option<&EnvFrame<'_>>,
    type_table: &TypeTable,
    depth: usize,
    walk: &mut CopyWalk,
) -> bool {
    match type_table.get(type_id) {
        // Structs need a field-by-field deep copy. An instance is answered
        // without its declaration's fields, which would need a registry the
        // type table does not keep: a spurious copy costs, a missed one aliases.
        ResolvedType::Struct { .. } => true,
        // Empty tuples are unit-shaped; non-empty tuples need element-wise
        // deep copy.
        ResolvedType::Tuple(elems) => !elems.is_empty(),
        // A variant is reference-shaped at the WIR level, so copying it
        // shares the payload storage: it needs a deep copy exactly when
        // one of its payloads does.
        ResolvedType::Variant { def, type_args } => {
            let frame = EnvFrame {
                template: *def,
                args: type_args,
                parent: env,
            };
            let env = (!type_args.is_empty()).then_some(&frame);
            match type_table.variant_template_cases(*def) {
                Some(cases) => cases.iter().any(|(_, _, payload)| {
                    needs_copy_in_env(*payload, env, type_table, depth + 1, walk)
                }),
                None => env.is_some(),
            }
        }
        // An unresolvable projection gets `true`: a spurious copy is
        // safe, a missed one aliases.
        projection @ ResolvedType::AssocTypeProjection { .. } => {
            match resolve_projection_in_env(projection, env, type_table) {
                // Answered at concrete arguments, it names no parameter.
                Some(payload) => needs_copy_in_env(payload, None, type_table, depth + 1, walk),
                None => true,
            }
        }
        ResolvedType::AssocParam(_) => {
            unreachable!("a projection is read at its arguments, so no family parameter is left")
        }
        // A bare param with no frame is an unmonomorphized template
        // body — no copy decision applies.
        ResolvedType::TypeParam { id, .. } => env.is_some_and(|frame| {
            frame.arg(*id).is_some_and(|arg| {
                needs_copy_in_env(arg, frame.parent, type_table, depth + 1, walk)
            })
        }),
        // The raw GC array is a value type: assignment / parameter
        // passing / return deep-copies it, like every other value.
        // Its synthesized helper is `array_clone::<T>(&v)` (see
        // `synthesize::build_copy_body`), the same intrinsic that
        // deep-copies the `repr` field of `List<T>` / `String`. This
        // is the only thing that makes `Array<T>` value-semantic
        // rather than reference-semantic (WEP-2026-06-02).
        ResolvedType::BuiltinArray(_) => true,
        // `&T` / `&mut T` are reference types: assignment copies the
        // pointer, not the pointee. This is intentional — a struct
        // field of type `&mut T` is meant to share the referenced
        // value with the original, not duplicate it. Stdlib types
        // that need deep-copy semantics use `List<T>` / `String`
        // (which deep-copy via `array_clone` on their internal
        // `Array<T>`), not `&mut T`.
        ResolvedType::Ref(_) | ResolvedType::MutRef(_) => false,
        ResolvedType::Resource { .. } => false,
        _ => false,
    }
}
