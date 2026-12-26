//! Effect handler dispatch synthesis (WEP 2026-04-11 phase 4). For every effect
//! with a user-written `impl E for T`, emit a `$Dispatch_<E>` struct (a chain
//! through `outer`, one closure field per op), an `$effect_<E>` global, and an
//! `$effect_dispatch__<E>__<op>` wrapper per op; then route every call site
//! through the wrappers and desugar `WithHandler` into install/restore blocks.

use std::cell::RefCell;
use std::rc::Rc;

use crate::ast::{RestClause, Visibility};
use crate::call_args::CallArgs;
use crate::canonical::RESOURCE_DROP;
use crate::compiler_item::CompilerItem;
use crate::component_model::cm_payload_function_key;
use crate::defs::DefId;
use crate::flat_package::FlatPackage;
use crate::hashmap::{IndexMap, IndexSet};
use crate::module_source::ModuleSource;
use crate::name::{
    DeclaredHead, FqTypeName, LocalMethodName, MethodName, Receiver, cm_wrap_async_func_name,
    dispatch_field_name, dispatch_global_name, dispatch_lending_name, dispatch_struct_name,
    dispatch_wrapper_name, effect_default_impl_name, effect_namespace, mangle_generic_name,
    minted_name,
};
use crate::package::Package;
use crate::synthesis::common::{
    alloc_local, alloc_named_local, assign, expr_stmt, let_mut_stmt, local_ref, mut_ref_expr,
    option_none, option_some, panic_call, ref_expr, synth_span, unreachable_call,
};
use crate::synthesis::list_view::lending_function;
use crate::tir::{
    CallArg, CaptureSource, EffectRef, ExitScope, FunctionKind, FunctionRef, GlobalInit,
    GlobalRole, InlineHint, LetStorage, MonomorphInfo, ResolvedType, StructDef, TemplateId,
    TirBlock, TirCapture, TirEffectOp, TirExpr, TirExprKind, TirField, TirFunction, TirGlobal,
    TirLocal, TirMatchArm, TirModule, TirParam, TirPattern, TirStmt, TirStmtKind, TirStruct,
    TirStructField, TypeId, field_access, positional_substitution,
};
use crate::tir_visitor::TirRefVisitor;
use crate::type_table::TypeTable;
use crate::world_registry::GuestCallback;
use crate::{Span, tir, token};

/// An effect or resource **declaration**. `EffectMeta` carries its *template*
/// operation list, shared across every instantiation. Call-site dispatch needs
/// [`InstantiationKey`] instead, since a generic resource like `Stream<T>`
/// instantiates once per type argument.
type EffectKey = DeclaredHead;

/// A per-monomorphisation dispatch instantiation: a declaration and its type
/// arguments. Each distinct argument tuple gets its own dispatch struct /
/// global / wrapper triple, with the declaration's operation types substituted.
/// A non-generic effect has empty `type_args` and so keeps one set per
/// declaration.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct InstantiationKey {
    pub effect: DeclaredHead,
    pub type_args: Vec<TypeId>,
}

impl InstantiationKey {
    /// A non-generic declaration's one instantiation.
    fn monomorphic(effect: DeclaredHead) -> Self {
        Self {
            effect,
            type_args: Vec::new(),
        }
    }
}

/// Metadata for a single effect or resource, indexed by `EffectKey`.
#[derive(Debug, Clone)]
struct EffectMeta {
    /// The operation declarations (in source order) — copied so later
    /// passes don't have to walk the module tree again. `TirResource`
    /// reuses `Vec<TirEffectOp>` so this field is identical for both
    /// kinds.
    operations: Vec<TirEffectOp>,
    /// `true` when this entry comes from a `pub resource R { ... }`
    /// declaration rather than a `pub effect E { ... }`. Resources are
    /// not effects in Wado's effect system: their dispatch wrapper must
    /// declare `effects: vec![]` to match the `cm_binding` adapter and to
    /// avoid teaching downstream effect-tracking phases (DCE, codegen
    /// `used_wasi_*`) that "Fields" is a side effect of the wrapper.
    is_resource: bool,
}

/// Walk every TIR module and build an `EffectKey -> EffectMeta` index
/// covering both `effect` and `resource` declarations. Resources participate
/// in the dispatch protocol identically to effects — same operation list,
/// same wrapper synthesis, same call-site rewriting against
/// `$cm_binding__*` adapters — so they share a single index. The
/// `is_resource` flag distinguishes the kinds where it matters (currently
/// only the wrapper's declared `effects` list).
fn build_effect_index(project: &Package) -> IndexMap<EffectKey, EffectMeta> {
    let mut out: IndexMap<EffectKey, EffectMeta> = IndexMap::default();
    for module in project.tir_modules.values() {
        for effect in &module.effects {
            out.insert(
                effect.head.clone(),
                EffectMeta {
                    operations: effect.operations.clone(),
                    is_resource: false,
                },
            );
        }
        for resource in &module.resources {
            out.insert(
                resource.head.clone(),
                EffectMeta {
                    operations: resource.operations.clone(),
                    is_resource: true,
                },
            );
        }
    }
    out
}

/// Identify which instantiations need dispatch infrastructure: each one an impl
/// block names, `impl Stream<u8>` and `impl Stream<i32>` apart, and each one a
/// `with` installs. A block leaving a slot to its own parameter
/// (`impl<T> Stream<T> for Ctx<T>`) names none: the installs supply its
/// instantiations.
fn identify_active_effects(
    project: &Package,
    impl_index: &IndexMap<HandlerImplKey, HandlerImplInfo>,
) -> IndexSet<InstantiationKey> {
    let mut active: IndexSet<InstantiationKey> = impl_index
        .values()
        .filter(|info| !info.names_open_instantiation)
        .map(|info| info.instantiation.clone())
        .collect();
    for module in project.tir_modules.values() {
        let mut collector = InstalledInstantiationCollector {
            type_table: &module.type_table.borrow(),
            installed: &mut active,
        };
        for func_rc in &module.functions {
            if let Some(body) = &func_rc.borrow().body {
                collector.visit_block(body);
            }
        }
    }
    active
}

struct InstalledInstantiationCollector<'a> {
    type_table: &'a TypeTable,
    installed: &'a mut IndexSet<InstantiationKey>,
}

impl TirRefVisitor for InstalledInstantiationCollector<'_> {
    fn visit_expr(&mut self, expr: &TirExpr) {
        if let TirExprKind::WithHandler { bindings, .. } = &expr.kind {
            for binding in bindings {
                assert!(
                    !binding
                        .trait_type_args
                        .iter()
                        .any(|&arg| self.type_table.contains_type_param(arg)),
                    "the elaborator rejects installing an effect at an argument \
                     monomorphization has yet to fill"
                );
                self.installed.insert(InstantiationKey {
                    effect: binding.effect.clone(),
                    type_args: binding.trait_type_args.clone(),
                });
            }
        }
        self.walk_expr(expr);
    }
}

/// Effects whose call sites nothing else in the pipeline would lower.
///
/// [`identify_active_effects`] keys on handler impls and `cm_binding` lowers
/// only `#[cm]`-tagged operations, so an effect called with no `impl` anywhere
/// falls through both. `#[ambient(E)]` reaches one: a body performs `E` with
/// no caller declaring it, so nothing need install a handler.
/// The ordinary dispatch triple lowers the call to its wrapper, whose
/// no-handler branch traps like any uninstalled handler.
fn identify_uncovered_effects(
    project: &Package,
    effect_index: &IndexMap<EffectKey, EffectMeta>,
    active: &IndexSet<InstantiationKey>,
) -> IndexSet<InstantiationKey> {
    // Per-operation: an interface mixing a `#[cm]` operation with a plain one
    // still leaves the plain one unlowered, and the infrastructure covers the
    // whole interface either way.
    let uncovered: IndexMap<&EffectKey, &EffectMeta> = effect_index
        .iter()
        .filter(|(_, meta)| meta.operations.iter().any(|op| op.cm_name.is_none()))
        .collect();
    if uncovered.is_empty() {
        return IndexSet::default();
    }

    let mut collector = UncoveredEffectCallCollector {
        uncovered: &uncovered,
        called: IndexSet::default(),
    };
    for module in project.tir_modules.values() {
        for func_rc in &module.functions {
            if let Some(body) = &func_rc.borrow().body {
                collector.visit_block(body);
            }
        }
    }
    collector
        .called
        .into_iter()
        .filter(|key| !active.contains(key))
        .collect()
}

/// Records which instantiations of uncovered effects are actually called, so a
/// declared but never-performed effect costs no dispatch infrastructure.
struct UncoveredEffectCallCollector<'a> {
    uncovered: &'a IndexMap<&'a EffectKey, &'a EffectMeta>,
    called: IndexSet<InstantiationKey>,
}

impl UncoveredEffectCallCollector<'_> {
    /// The instantiation whose operation `func` names, of an uncovered effect:
    /// an interface's lives in the interface's namespace, and a resource's is a
    /// method of the resource that `cm_binding` would not lower.
    fn called_instantiation(&self, func: &FunctionRef) -> Option<InstantiationKey> {
        if let Some(effect) = func.module_source.effect_interface() {
            return self
                .uncovered
                .contains_key(effect)
                .then(|| InstantiationKey::monomorphic(effect.clone()));
        }
        let method_info = func.method_info.as_ref()?;
        let resource = declaring_resource(method_info)?;
        let (effect, _) = self.uncovered.iter().find(|(effect, meta)| {
            effect.def() == resource
                && meta
                    .operations
                    .iter()
                    .any(|op| op.cm_name.is_none() && op.name == method_info.method_name)
        })?;
        Some(InstantiationKey {
            effect: (*effect).clone(),
            type_args: static_call_type_args(func),
        })
    }
}

/// The resource instantiation a static operation call names, which it carries
/// only as its monomorphization's impl type args.
fn static_call_type_args(func: &FunctionRef) -> Vec<TypeId> {
    func.monomorph_info
        .as_ref()
        .map(|info| info.impl_type_args.clone())
        .unwrap_or_default()
}

impl TirRefVisitor for UncoveredEffectCallCollector<'_> {
    fn visit_expr(&mut self, expr: &TirExpr) {
        if let TirExprKind::Call { func, .. } = &expr.kind
            && let Some(key) = self.called_instantiation(func)
        {
            self.called.insert(key);
        }
        self.walk_expr(expr);
    }
}

/// All the bookkeeping needed to emit / refer to one effect's dispatch
/// infrastructure. Built once per active effect by
/// `synthesize_dispatch_infrastructure`, then consumed by the lowering and
/// call-site-rewriting passes.
#[derive(Debug, Clone)]
pub struct DispatchPlan {
    /// `TypeId` of the synthesised `$Dispatch_<E>` struct.
    pub struct_type_id: TypeId,
    /// `TypeId` of `Option<&$Dispatch_<E>>` — the global's runtime type
    /// and the type of `outer` / dispatch wrapper-saved values.
    pub nullable_ref_type_id: TypeId,
    /// `TypeId` of `&$Dispatch_<E>` — handed to `Option::Some` when
    /// installing a fresh dispatch record.
    pub inner_ref_type_id: TypeId,
    /// Name of the synthesised `$effect_<E>` mutable global.
    pub global_name: String,
    /// Operation name → dispatch wrapper function name
    /// (`$effect_dispatch__<E>__<op>`).
    pub wrapper_names: IndexMap<String, String>,
    /// Operation name → dispatch struct field name (`op_<op>`).
    pub field_names: IndexMap<String, String>,
    /// Operation name → field type (`fn(<op_params>) -> <op_ret>`).
    pub field_types: IndexMap<String, TypeId>,
    /// Operation name → 0-based field index in `$Dispatch_<E>`. The
    /// `outer` field always sits at index 0; ops start at 1.
    pub field_indices: IndexMap<String, u32>,
    /// Cached operation declarations (cloned from `EffectMeta`) so the
    /// wrapper / closure synth doesn't have to walk back to the index.
    pub operations: Vec<TirEffectOp>,
    /// Module the effect is declared in — where an operation's default
    /// implementation lives.
    pub decl_module: ModuleSource,
    /// Operations answered by the consumer's implementation across the CM
    /// boundary. A handler that leaves one out keeps the wrapper's routing
    /// rather than falling to a local default, which would shadow the real
    /// implementation on the other side.
    pub open_boundary_ops: IndexSet<DefId>,
}

/// The label dispatch infrastructure is named after: `Stream` declared in
/// `./io.wado` is `./io.wado/Stream`, and `./io.wado/Stream<u8>` with `[u8]`.
fn instantiation_label(
    effect: &DeclaredHead,
    type_args: &[TypeId],
    type_table: &TypeTable,
) -> String {
    let base = effect_namespace(effect.module(), effect.mangled());
    instance_name(&base, type_args, type_table)
}

/// `base` instantiated at `type_args`: `Stream` with `[u8]` is `Stream<u8>`.
fn instance_name(base: &str, type_args: &[TypeId], type_table: &TypeTable) -> String {
    if type_args.is_empty() {
        return base.to_string();
    }
    let arg_strings: Vec<String> = type_args
        .iter()
        .map(|tid| type_table.mangle_type_name(*tid))
        .collect();
    mangle_generic_name(base, &arg_strings)
}

/// The type an `impl E for T` method returns for one operation: the resolved
/// `T` for an async operation, which reads `AsyncCall<T>` at its call site.
/// Every other dispatch boundary stays at the call-site type.
fn impl_method_return_type(op: &TirEffectOp, type_table: &TypeTable) -> TypeId {
    if op.is_async {
        type_table.as_async_call(op.return_type).unwrap_or_else(|| {
            panic!(
                "async effect op `{}` must declare an `AsyncCall<T>` return",
                op.name
            )
        })
    } else {
        op.return_type
    }
}

/// Substitute the resource declaration's type parameters with the concrete
/// `type_args` from an `impl <Resource><Args> for <T>` block, producing the
/// per-instantiation operation signatures the dispatch struct / global /
/// wrappers are synthesised against.
fn substitute_operations(
    template: &[TirEffectOp],
    resource: DefId,
    type_args: &[TypeId],
    type_table: &mut TypeTable,
) -> Vec<TirEffectOp> {
    if type_args.is_empty() {
        return template.to_vec();
    }
    let subst = positional_substitution(resource, type_args);
    template
        .iter()
        .map(|op| {
            let new_params: Vec<TirParam> = op
                .params
                .iter()
                .map(|p| TirParam {
                    type_id: type_table.substitute_type_params(p.type_id, &subst),
                    ..p.clone()
                })
                .collect();
            TirEffectOp {
                def: op.def,
                name: op.name.clone(),
                params: new_params,
                return_type: type_table.substitute_type_params(op.return_type, &subst),
                span: op.span,
                cm_name: op.cm_name.clone(),
                is_async: op.is_async,
                has_default: op.has_default,
            }
        })
        .collect()
}

/// Synthesise the `$Dispatch_<E>` struct — `outer: Option<&$Dispatch_<E>>`
/// plus one `fn(<op_params>) -> <op_ret>` field per operation — into the entry
/// module, where all dispatch infrastructure lives. The recursive `outer` field
/// needs two phases: `make_struct` interns a forward-declared id first, then the
/// field types (which reference it) are computed in the same borrow scope.
fn synthesize_dispatch_struct(
    project: &mut Package,
    entry_source: &ModuleSource,
    key: &InstantiationKey,
    meta: &EffectMeta,
) -> DispatchPlan {
    let InstantiationKey {
        effect, type_args, ..
    } = key;

    let entry_module = project
        .tir_modules
        .get_mut(entry_source)
        .expect("entry module must exist");
    let tt_rc = entry_module.type_table.clone();

    // Build all the type IDs in a single borrow scope. The recursive
    // `outer` field type is computed off the freshly-interned struct
    // type id.
    let label;
    let struct_name;
    let global_name;
    let struct_type_id;
    let struct_head;
    let inner_ref_type_id;
    let nullable_ref_type_id;
    let mut op_field_types: Vec<TypeId> = Vec::with_capacity(meta.operations.len());
    {
        let mut tt = tt_rc.borrow_mut();
        label = instantiation_label(effect, type_args, &tt);
        struct_name = dispatch_struct_name(&label);
        global_name = dispatch_global_name(&label);
        // The dispatch struct is minted here, under a name this pass assigns:
        // it declares nothing, so its head is the shape, as a closure
        // environment's is.
        struct_head =
            StructDef::Anon(tt.intern_synthetic_struct(entry_source.clone(), struct_name.clone()));
        struct_type_id = tt.make_struct(struct_head);
        inner_ref_type_id = tt.make_ref(struct_type_id);
        nullable_ref_type_id = tt.make_option(inner_ref_type_id);
        // A `fn mut`, since a handler whose method takes `&mut self` writes
        // what its closure holds; a `fn` closure fits one as well.
        for op in &meta.operations {
            let param_types: Vec<TypeId> = op.params.iter().map(|p| p.type_id).collect();
            let op_func_type = tt.make_function_with_mut(true, param_types, op.return_type, vec![]);
            op_field_types.push(op_func_type);
        }
    }

    // Build the field decls: outer at index 0, then ops in source order.
    let outer_field_type = nullable_ref_type_id;
    let mut fields: Vec<TirField> = Vec::with_capacity(meta.operations.len() + 1);
    fields.push(TirField::plain(
        "outer".to_string(),
        Visibility::Private,
        outer_field_type,
        0,
        synth_span(),
    ));

    let mut wrapper_names: IndexMap<String, String> = IndexMap::default();
    let mut field_names: IndexMap<String, String> = IndexMap::default();
    let mut field_types: IndexMap<String, TypeId> = IndexMap::default();
    let mut field_indices: IndexMap<String, u32> = IndexMap::default();

    for (i, op) in meta.operations.iter().enumerate() {
        let field_name = dispatch_field_name(&op.name);
        let field_type = op_field_types[i];
        let field_index = (i + 1) as u32;
        fields.push(TirField::plain(
            field_name.clone(),
            Visibility::Private,
            field_type,
            field_index,
            synth_span(),
        ));
        wrapper_names.insert(op.name.clone(), dispatch_wrapper_name(&label, &op.name));
        field_names.insert(op.name.clone(), field_name);
        field_types.insert(op.name.clone(), field_type);
        field_indices.insert(op.name.clone(), field_index);
    }

    entry_module.add_struct(TirStruct {
        def: struct_head,
        type_args: Vec::new(),
        name: struct_name,
        module_source: entry_source.clone(),
        visibility: Visibility::Private,
        type_params: vec![],
        monomorph_info: None,
        fields,
        span: synth_span(),
        wire_name_policy: None,
        doc: None,
    });

    DispatchPlan {
        struct_type_id,
        nullable_ref_type_id,
        inner_ref_type_id,
        global_name,
        wrapper_names,
        field_names,
        field_types,
        field_indices,
        operations: meta.operations.clone(),
        decl_module: effect.module().clone(),
        // Filled by `synthesize_dispatch_wrappers`, which is where the
        // open-and-registered test already runs.
        open_boundary_ops: IndexSet::default(),
    }
}

/// Synthesise the `$effect_<E>` mutable global for one effect.
///
/// The slot stores `Option<&$Dispatch_<E>>` and starts at `null`
/// (meaning: no handler installed). `is_nullable: true` makes the Wasm
/// validator accept the `ref.null` initializer for the `(mut (ref null
/// $Dispatch))` slot, and keeps codegen from narrowing `global.get` reads
/// with `ref.as_non_null` — a `None` read has to round-trip to express
/// "no handler installed" at runtime.
fn synthesize_dispatch_global(
    project: &mut Package,
    entry_source: &ModuleSource,
    plan: &DispatchPlan,
) {
    let span = synth_span();
    // `null` is this global's value, not a placeholder: the dispatch record
    // is installed by a `with` handler and read back as `None` until then.
    let initializer = TirExpr::new(TirExprKind::Null, plan.nullable_ref_type_id, span);
    let global = TirGlobal {
        name: plan.global_name.clone(),
        ty: plan.nullable_ref_type_id,
        init: GlobalInit::Direct(initializer),
        param: None,
        wado_mutable: true,
        visibility: Visibility::Private,
        module_source: entry_source.clone(),
        span,
        role: GlobalRole::HandlerSlot,
    };
    let entry_module = project
        .tir_modules
        .get_mut(entry_source)
        .expect("entry module must exist");
    entry_module.globals.push(global);
}

/// Synthesise the `$effect_dispatch__<E>__<op>` wrapper functions, each with
/// the operation's own signature so call-site rewriting is a name swap. A
/// wrapper installs `d.outer` for the duration of the closure call — that is
/// what lets a handler method delegate to the outer chain without recursing —
/// then restores. With no handler installed it falls back to the CM adapter.
fn synthesize_dispatch_wrappers(
    project: &mut Package,
    entry_source: &ModuleSource,
    key: &InstantiationKey,
    meta: &EffectMeta,
    plan: &mut DispatchPlan,
    open_effects: &IndexSet<DeclaredHead>,
) {
    let InstantiationKey {
        effect, type_args, ..
    } = key;
    let is_resource = meta.is_resource;
    // Route to the CM import only when the effect is open AND actually
    // registered as one: a non-lib build registers no guest imports, so its
    // wrappers keep trapping rather than emit an unresolvable import call.
    let is_open = open_effects.contains(effect);
    let declared_at = project.tir_modules[entry_source]
        .type_table
        .borrow()
        .defs()
        .ast_id(effect.def());
    let registry = &project.cm_interface_registry;
    let open_and_registered: Vec<bool> = plan
        .operations
        .iter()
        .map(|op| {
            is_open
                && registry
                    .operation_key(declared_at, op.cm_name.as_deref(), &op.name)
                    .is_some_and(|key| registry.get_function(&key).is_some())
        })
        .collect();
    plan.open_boundary_ops = plan
        .operations
        .iter()
        .zip(&open_and_registered)
        .filter(|(_, is_open_import)| **is_open_import)
        .map(|(op, _)| op.def)
        .collect();
    // A dependency's guest effect no provider satisfies: the dependency's import
    // is wired to this wrapper, so the handler answers calls from inside it.
    let mut guest_callbacks: Vec<Option<GuestCallback>> = plan
        .operations
        .iter()
        .map(|op| {
            let key = registry.operation_key(declared_at, op.cm_name.as_deref(), &op.name)?;
            let interface = &(registry.get_function(&key)?.interface())
                .expect("an effect operation is an interface's")
                .path;
            (registry.is_dependency_guest_import(interface)
                && !project.provided_import_fqs.contains(interface))
            .then(|| GuestCallback {
                interface_fq: interface.clone(),
                function_key: key,
                wrapper: plan.wrapper_names[&op.name].clone(),
            })
        })
        .collect();
    let entry_module = project
        .tir_modules
        .get_mut(entry_source)
        .expect("entry module must exist");
    let type_table = entry_module.type_table.clone();
    for ((op, &is_open_import), guest_callback) in plan
        .operations
        .iter()
        .zip(&open_and_registered)
        .zip(&mut guest_callbacks)
    {
        let wrapper = build_dispatch_wrapper_function(
            entry_source,
            effect,
            type_args,
            op,
            plan,
            is_resource,
            is_open_import,
            guest_callback.is_some(),
            &type_table,
        );
        // The binding lifts a `list<T>` as the `List<T>` it crosses as.
        if let Some(callback) = guest_callback
            && let Some(lending) = lending_function(
                &wrapper,
                dispatch_lending_name(&callback.wrapper),
                &mut type_table.borrow_mut(),
                &project.trait_env,
            )
        {
            callback.wrapper.clone_from(&lending.name);
            entry_module.add_function(lending);
        }
        entry_module.add_function(wrapper);
    }
    project
        .guest_callbacks
        .extend(guest_callbacks.into_iter().flatten());
}

fn build_dispatch_wrapper_function(
    entry_source: &ModuleSource,
    effect: &DeclaredHead,
    type_args: &[TypeId],
    op: &TirEffectOp,
    plan: &DispatchPlan,
    is_resource: bool,
    is_open_boundary_effect: bool,
    answers_guest_import: bool,
    type_table: &std::rc::Rc<std::cell::RefCell<TypeTable>>,
) -> TirFunction {
    let effect_module = effect.module();
    let base_name = effect.name();
    let span = synth_span();
    let op_name = &op.name;
    let wrapper_name = plan
        .wrapper_names
        .get(op_name)
        .expect("wrapper name registered")
        .clone();
    let return_type = op.return_type;
    let global_name = plan.global_name.clone();
    let nullable_ref_type_id = plan.nullable_ref_type_id;
    let inner_ref_type_id = plan.inner_ref_type_id;

    // Allocate locals: params, then $saved, $d (if-let binding), $result.
    let mut params: Vec<TirParam> = Vec::with_capacity(op.params.len());
    let mut locals: Vec<TirLocal> = Vec::new();
    let mut next_local: u32 = 0;
    for p in &op.params {
        let local_index = alloc_named_local(
            &mut next_local,
            &mut locals,
            Some(p.name.clone()),
            p.type_id,
            false,
        );
        params.push(TirParam {
            name: p.name.clone(),
            type_id: p.type_id,
            local_index,
            is_mut: false,
            span,
        });
    }
    let saved_local = alloc_local(&mut next_local, &mut locals, nullable_ref_type_id);
    let d_local = alloc_local(&mut next_local, &mut locals, inner_ref_type_id);
    let result_local = if return_type == TypeTable::UNIT {
        None
    } else {
        Some(alloc_local(&mut next_local, &mut locals, return_type))
    };

    // Each branch forwards the parameters once.
    let arg_exprs: Vec<TirExpr> = params
        .iter()
        .map(|p| {
            TirExpr::new(
                TirExprKind::Local {
                    index: p.local_index,
                    name: p.name.clone(),
                },
                p.type_id,
                span,
            )
            .moved()
        })
        .collect();

    let mut stmts: Vec<TirStmt> = Vec::new();

    // let $saved = global.get $effect_<E>;
    let global_get_expr = TirExpr::new(
        TirExprKind::GlobalVarGet {
            module_source: entry_source.clone(),
            name: global_name.clone(),
        },
        nullable_ref_type_id,
        span,
    );
    stmts.push(TirStmt::new(
        TirStmtKind::Let {
            name: "$saved".to_string(),
            local_index: saved_local,
            is_mut: false,
            type_id: nullable_ref_type_id,
            value: Some(global_get_expr),
            storage: LetStorage::Aliased,
        },
        span,
    ));

    // Then-branch: handler installed.
    let mut then_stmts: Vec<TirStmt> = Vec::new();
    let d_local_expr = || {
        TirExpr::new(
            TirExprKind::Local {
                index: d_local,
                name: "$d".to_string(),
            },
            inner_ref_type_id,
            span,
        )
    };

    // global.set $effect_<E> = d.outer;
    let d_field = |index, name, field_type| {
        field_access(
            d_local_expr(),
            index,
            name,
            field_type,
            span,
            &type_table.borrow(),
        )
    };
    let outer_field_access = d_field(0, "outer".to_string(), nullable_ref_type_id);
    then_stmts.push(TirStmt::new(
        TirStmtKind::Expr(TirExpr::new(
            TirExprKind::GlobalVarSet {
                module_source: entry_source.clone(),
                name: global_name.clone(),
                value: Box::new(outer_field_access),
            },
            TypeTable::UNIT,
            span,
        )),
        span,
    ));

    // let $result = (d.op_<op>)(args);
    let op_field_index = *plan.field_indices.get(op_name).expect("op field index");
    let op_field_name = plan
        .field_names
        .get(op_name)
        .expect("op field name")
        .clone();
    let op_field_type = *plan.field_types.get(op_name).expect("op field type");
    let closure_field_access = d_field(op_field_index, op_field_name, op_field_type);
    let indirect_call = TirExpr::new(
        TirExprKind::IndirectCall {
            callee: Box::new(closure_field_access),
            args: arg_exprs.clone(),
        },
        return_type,
        span,
    );

    if let Some(rl) = result_local {
        then_stmts.push(TirStmt::new(
            TirStmtKind::Let {
                name: "$result".to_string(),
                local_index: rl,
                is_mut: false,
                type_id: return_type,
                value: Some(indirect_call),
                storage: LetStorage::Planned,
            },
            span,
        ));
    } else {
        then_stmts.push(TirStmt::new(TirStmtKind::Expr(indirect_call), span));
    }

    // global.set $effect_<E> = $saved;
    let saved_expr = TirExpr::new(
        TirExprKind::Local {
            index: saved_local,
            name: "$saved".to_string(),
        },
        nullable_ref_type_id,
        span,
    );
    then_stmts.push(TirStmt::new(
        TirStmtKind::Expr(TirExpr::new(
            TirExprKind::GlobalVarSet {
                module_source: entry_source.clone(),
                name: global_name,
                value: Box::new(saved_expr),
            },
            TypeTable::UNIT,
            span,
        )),
        span,
    ));

    // return $result;  /  return;
    if let Some(rl) = result_local {
        let result_expr = TirExpr::new(
            TirExprKind::Local {
                index: rl,
                name: "$result".to_string(),
            },
            return_type,
            span,
        )
        .moved();
        then_stmts.push(TirStmt::new(
            TirStmtKind::Return {
                value: Some(result_expr),
            },
            span,
        ));
    } else {
        then_stmts.push(TirStmt::new(TirStmtKind::Return { value: None }, span));
    }

    let then_block = TirBlock::new(then_stmts, span);

    // Else-branch: fallback. Synthesised before `cm_binding::generate_adapters`
    // runs, so it emits the same pre-adapter shape user code would — an
    // effect-like `Call` for effects, a `cm_name`-tagged one for resources —
    // and cm_binding rewrites both uniformly.
    let mut else_stmts: Vec<TirStmt> = Vec::new();
    if op.cm_name.is_none() && !is_open_boundary_effect && op.has_default {
        // The declaration gave the operation a body: that is what "no handler
        // installed" does, where nothing else answers for the operation. Being
        // open at the CM boundary is a property of the world rather than of the
        // declaration, so this ordering is what keeps a local default from
        // shadowing the consumer's implementation.
        assert!(
            type_args.is_empty(),
            "a default implementation is one monomorphic function, so only a \
             non-generic declaration can carry one: `{base_name}::{op_name}`"
        );
        let default_call = TirExpr::new(
            TirExprKind::Call {
                func: Box::new(FunctionRef {
                    module_source: effect_module.clone(),
                    name: effect_default_impl_name(base_name, op_name),
                    template: None,
                    monomorph_info: None,
                    method_info: None,
                }),
                type_args: vec![],
                args: CallArgs::free(
                    arg_exprs
                        .iter()
                        .cloned()
                        .map(|e| CallArg::new(e, false))
                        .collect(),
                ),
            },
            return_type,
            span,
        );
        if return_type == TypeTable::UNIT {
            else_stmts.push(TirStmt::new(TirStmtKind::Expr(default_call), span));
            else_stmts.push(TirStmt::new(TirStmtKind::Return { value: None }, span));
        } else {
            else_stmts.push(TirStmt::new(
                TirStmtKind::Return {
                    value: Some(default_call),
                },
                span,
            ));
        }
    } else if is_resource
        && let Some(cm_name) = op.cm_name.as_deref().or_else(|| {
            // The release of a resource no host implements binds no import, but
            // `cm_binding` ends it with the guest value it holds.
            (op_name == "drop"
                && type_table
                    .borrow()
                    .is_droppable_hostless_resource(effect.def()))
            .then_some(RESOURCE_DROP)
        })
    {
        let placeholder_call = build_resource_fallback_call(
            cm_name,
            effect,
            type_args,
            op,
            &arg_exprs,
            &type_table.borrow(),
            return_type,
            span,
        );
        else_stmts.push(TirStmt::new(
            TirStmtKind::Return {
                value: Some(placeholder_call),
            },
            span,
        ));
    } else if (op.cm_name.is_some() && !answers_guest_import) || is_open_boundary_effect {
        // A cm-tagged (WASI) op or an open guest effect: emit the effect Call
        // form so cm_binding lowers it to the CM import. The no-handler case of
        // an open effect is "call the consumer's implementation", not a trap.
        // A dependency's guest effect the program leaves closed has no import
        // to fall back to: the dependency's own import is wired here.
        let effect_call = TirExpr::new(
            TirExprKind::Call {
                func: Box::new(FunctionRef {
                    module_source: ModuleSource::effect(effect),
                    name: op_name.clone(),
                    template: Some(TemplateId::Operation { def: op.def }),
                    monomorph_info: None,
                    method_info: None,
                }),
                type_args: vec![],
                args: CallArgs::free(
                    arg_exprs
                        .iter()
                        .cloned()
                        .map(|e| CallArg::new(e, false))
                        .collect(),
                ),
            },
            return_type,
            span,
        );
        else_stmts.push(TirStmt::new(
            TirStmtKind::Return {
                value: Some(effect_call),
            },
            span,
        ));
    } else {
        // Nothing answers with no handler installed: an operation of a user
        // interface without a default, of a resource no host implements, or
        // of a dependency's guest effect no export leaves open. It traps.
        let string_type_id = {
            let tt = type_table.borrow();
            let def = tt.require_compiler_item_def(CompilerItem::String);
            tt.find_struct_type(StructDef::Decl(def))
                .unwrap_or_else(|| {
                    panic!(
                        "core:prelude/string.wado String type missing from \
                         the package type table at effect-dispatch synthesis"
                    )
                })
        };
        let message = TirExpr::new(
            TirExprKind::StringLiteral(format!(
                "no handler installed for `{}::{op_name}`",
                instance_name(base_name, type_args, &type_table.borrow())
            )),
            string_type_id,
            span,
        );
        else_stmts.push(TirStmt::new(
            TirStmtKind::Expr(panic_call(message, span)),
            span,
        ));
    }
    let else_block = TirBlock::new(else_stmts, span);

    // if let Some(d) = $saved { ... } else { fallback }.
    let saved_pattern_scrutinee = TirExpr::new(
        TirExprKind::Local {
            index: saved_local,
            name: "$saved".to_string(),
        },
        nullable_ref_type_id,
        span,
    );
    let (some_case_name, some_case_index) = {
        let tt = type_table.borrow();
        let (_, _, name, index) = tt.compiler_variant_case(CompilerItem::OptionSome);
        (name.to_string(), index)
    };
    let pattern = TirPattern::Variant {
        enum_type: nullable_ref_type_id,
        variant_name: some_case_name,
        case_index: some_case_index,
        bindings: vec![TirPattern::Binding {
            name: "$d".to_string(),
            local_index: d_local,
            type_id: inner_ref_type_id,
        }],
        payload_type: inner_ref_type_id,
        span,
    };
    // Emit canonical TIR `Match` rather than `IfLet`: WEP 2026-05-11
    // Phase 10 Step 3 migrates synthesis sites off `TirStmtKind::IfLet`
    // so Step 4 can drop the variant once every producer is gone.
    let then_span = then_block.span;
    let else_span = else_block.span;
    let match_expr = TirExpr::new(
        TirExprKind::Match {
            expr: Box::new(saved_pattern_scrutinee),
            arms: vec![
                TirMatchArm {
                    pattern,
                    guard: None,
                    body: TirExpr::new(TirExprKind::Block(then_block), TypeTable::UNIT, then_span),
                    span: then_span,
                    consumes: true,
                },
                TirMatchArm {
                    pattern: TirPattern::Wildcard,
                    guard: None,
                    body: TirExpr::new(TirExprKind::Block(else_block), TypeTable::UNIT, else_span),
                    span: else_span,
                    consumes: false,
                },
            ],
        },
        TypeTable::UNIT,
        span,
    );
    stmts.push(TirStmt::new(TirStmtKind::Expr(match_expr), span));

    let body = TirBlock::new(stmts, span);

    TirFunction {
        module_source: entry_source.clone(),
        name: wrapper_name,
        def_id: None,
        visibility: Visibility::Private,
        is_export: false,
        is_async: false,
        type_params: Vec::new(),
        impl_type_params: Vec::new(),
        effect_params: Vec::new(),
        impl_effect_params: Vec::new(),
        impl_origin: None,
        monomorph_info: None,
        method_info: None,
        params,
        return_type,
        task_return_type: None,
        // A wrapper declares no effects, so calling one — which now happens at
        // every effect / resource call site — propagates nothing to the caller.
        // The wrapper is what satisfies the effect: its `if let Some(d)` branch
        // dispatches into the installed handler, its `else` branch emits the
        // placeholder cm_binding rewrites. `$cm_binding__*` adapters likewise.
        effects: vec![],
        immediates: vec![],
        declared: None,
        body: Some(body),
        span,
        local_count: next_local,
        locals,
        address_taken_locals: IndexSet::default(),
        is_cm_binding: false,
        is_dispatch_wrapper: true,
        is_cm_export: false,
        inline_hint: InlineHint::Auto,
        compiler_item: None,
        optimizer_callee: None,
        export_name: None,
        allocator_tag: None,
        kind: FunctionKind::Regular,

        return_abi: tir::ReturnAbi::default(),
    }
}

/// Build the wrapper-fallback placeholder for a resource operation: the same
/// pre-cm_binding shape user code emits — a method call for instance ops, `Call`
/// for static ones — with `method_info` carrying the original `cm_name`, which
/// is what lets `rewrite_cm_resource_methods` route it afterwards.
fn build_resource_fallback_call(
    cm_name: &str,
    resource: &DeclaredHead,
    type_args: &[TypeId],
    op: &TirEffectOp,
    arg_exprs: &[TirExpr],
    type_table: &TypeTable,
    return_type: TypeId,
    span: Span,
) -> TirExpr {
    let is_instance = op.params.first().is_some_and(TirParam::is_self);

    // The receiver is the resource type (`Stream<u8>`): the dispatch label
    // names the infrastructure, not the type.
    let type_name = instance_name(resource.name(), type_args, type_table);
    let receiver = FqTypeName::shape(resource.module(), &type_name);
    let mangled_method_name = MethodName::format_local(&receiver, None, &op.name);

    // `struct_name()` derives this exact spelling from the receiver.
    let mut method_info = LocalMethodName::new(receiver, None, op.name.clone());
    method_info.cm_name = Some(cm_name.to_string());

    // Carry the instantiation's type args as `monomorph_info.impl_type_args`,
    // which WIR-build reads to pick the payload-parameterised canonical import
    // (`future-new:s32` vs the default) — the fallback must be indistinguishable
    // from a hand-written `Future::<i32>::new()`. `method_type_args` stays empty:
    // an operation cannot itself be generic, only the resource type can.
    let monomorph_info = if type_args.is_empty() {
        None
    } else {
        Some(tir::MonomorphInfo {
            generic_name: resource.name().to_string(),
            impl_type_args: type_args.to_vec(),
            method_type_args: vec![],
            is_blanket: false,
        })
    };

    let func_ref = FunctionRef {
        module_source: resource.module().clone(),
        name: mangled_method_name,
        template: None,
        monomorph_info,
        method_info: Some(method_info),
    };

    if is_instance {
        // Instance method: arg_exprs[0] is the `self` receiver Local
        // (the wrapper's first param), arg_exprs[1..] are the rest.
        let mut iter = arg_exprs.iter().cloned();
        let receiver = iter.next().expect("instance op has receiver param");
        let rest: Vec<CallArg> = iter.map(|e| CallArg::new(e, false)).collect();
        TirExpr::new(
            TirExprKind::method_call(receiver, func_ref, vec![], rest),
            return_type,
            span,
        )
    } else {
        let args: Vec<CallArg> = arg_exprs
            .iter()
            .cloned()
            .map(|e| CallArg::new(e, false))
            .collect();
        TirExpr::new(
            TirExprKind::Call {
                func: Box::new(func_ref),
                type_args: vec![],
                args: CallArgs::free(args),
            },
            return_type,
            span,
        )
    }
}

/// Read-only references the dispatch lowering walker needs at every
/// node: the per-effect [`DispatchPlan`] map, the impl-block index,
/// the shared `TypeTable` (for type queries during closure synthesis),
/// and the entry module source (for `Call`/`GlobalVarGet`/`GlobalVarSet`
/// on synthesized infrastructure).
///
/// Held by reference throughout the walk so `desugar_with_handler` can
/// look up plans without competing with the mutable borrow `LowerCtx`
/// (the local-allocation state) requires for `alloc_local`.
struct DispatchEnv<'a> {
    plans: &'a IndexMap<InstantiationKey, DispatchPlan>,
    impl_index: &'a IndexMap<HandlerImplKey, HandlerImplInfo>,
    type_table: std::rc::Rc<std::cell::RefCell<TypeTable>>,
    entry_source: ModuleSource,
}

/// Mutable context threaded through the dispatch-aware lowering walker, holding
/// the local table the desugarer allocates `$h_<E>` / `$save_<E>` / `$d_<E>`
/// from. Descending into a `Closure` body pushes a fresh scope so a nested
/// `WithHandler` lands in the closure's local-index space.
struct LowerCtx {
    /// Stack of local-allocation scopes — one entry per active function
    /// or closure body. Top of stack is the innermost scope.
    scopes: Vec<LocalScope>,
    /// Serial that names each `with` body's label, unique in the function.
    with_serial: u32,
}

/// One frame on `LowerCtx.scopes`: a function's local table, or a closure
/// body's, whose parameters are numbered ahead of it. A local allocated here is
/// recorded in the table, which drop elaboration then numbers its own after.
struct LocalScope {
    first: u32,
    locals: Vec<TirLocal>,
}

impl LocalScope {
    fn enter(first: u32, locals: &mut Vec<TirLocal>) -> Self {
        Self {
            first,
            locals: std::mem::take(locals),
        }
    }

    fn next_local(&self) -> u32 {
        self.first + self.locals.len() as u32
    }
}

impl LowerCtx {
    fn alloc_local(&mut self, ty: TypeId) -> u32 {
        let scope = self.scopes.last_mut().expect("at least one scope");
        let idx = scope.next_local();
        scope.locals.push(TirLocal::synth(idx, ty, false));
        idx
    }

    fn fresh_with_label(&mut self) -> String {
        let serial = self.with_serial;
        self.with_serial += 1;
        minted_name("with", serial)
    }
}

/// Walk every TIR function body / impl method body and replace each
/// `TirExprKind::WithHandler` with the desugared dispatch-protocol
/// block (save → build closures + dispatch struct → install global →
/// body → restore global). See [`desugar_with_handler`] for the shape
/// of the produced block.
fn lower_with_handler_dispatch_in_modules(
    project: &mut Package,
    plans: &IndexMap<InstantiationKey, DispatchPlan>,
    impl_index: &IndexMap<HandlerImplKey, HandlerImplInfo>,
) {
    let entry_source = project.entry_module_source.clone();
    for module in project.tir_modules.values_mut() {
        let env = DispatchEnv {
            plans,
            impl_index,
            type_table: module.type_table.clone(),
            entry_source: entry_source.clone(),
        };
        for func_rc in &module.functions {
            let mut func = func_rc.borrow_mut();
            lower_with_handler_dispatch_in_func(&mut func, &env);
        }
    }
}

fn lower_with_handler_dispatch_in_func(func: &mut TirFunction, env: &DispatchEnv) {
    if let Some(body) = &mut func.body {
        assert_eq!(func.local_count as usize, func.locals.len());
        let mut ctx = LowerCtx {
            scopes: vec![LocalScope::enter(0, &mut func.locals)],
            with_serial: 0,
        };
        lower_dispatch_in_block(body, env, &mut ctx);
        let scope = ctx.scopes.pop().expect("function scope");
        func.local_count = scope.next_local();
        func.locals = scope.locals;
    }
}

fn lower_dispatch_in_block(block: &mut TirBlock, env: &DispatchEnv, ctx: &mut LowerCtx) {
    for stmt in &mut block.stmts {
        lower_dispatch_in_stmt(stmt, env, ctx);
    }
}

fn lower_dispatch_in_stmt(stmt: &mut TirStmt, env: &DispatchEnv, ctx: &mut LowerCtx) {
    match &mut stmt.kind {
        TirStmtKind::Expr(value)
        | TirStmtKind::Yield { value }
        | TirStmtKind::TaskReturn { value } => {
            lower_dispatch_in_expr(value, env, ctx);
        }
        TirStmtKind::Let { value, .. }
        | TirStmtKind::Return { value }
        | TirStmtKind::Break { value, .. } => {
            if let Some(v) = value {
                lower_dispatch_in_expr(v, env, ctx);
            }
        }
        TirStmtKind::Continue => {}
        TirStmtKind::Loop { body } | TirStmtKind::LabeledBlock { block: body, .. } => {
            lower_dispatch_in_block(body, env, ctx);
        }
        TirStmtKind::If {
            condition,
            then_block,
            else_block,
        } => {
            lower_dispatch_in_expr(condition, env, ctx);
            lower_dispatch_in_block(then_block, env, ctx);
            if let Some(eb) = else_block {
                lower_dispatch_in_block(eb, env, ctx);
            }
        }
        TirStmtKind::LetDestructure { value, .. } => {
            lower_dispatch_in_expr(value, env, ctx);
        }
        TirStmtKind::VariadicForOf { iterable, body, .. } => {
            lower_dispatch_in_expr(iterable, env, ctx);
            lower_dispatch_in_block(body, env, ctx);
        }
    }
}

fn lower_dispatch_in_expr(expr: &mut TirExpr, env: &DispatchEnv, ctx: &mut LowerCtx) {
    // `WithHandler` requires custom recursion: its handler-binding
    // expressions and body must be desugared before this node so any
    // inner `WithHandler` becomes a plain `Block` first; the outer
    // `desugar_with_handler` then consumes the (now inner-free)
    // bindings + body. Other expression kinds delegate to the generic
    // children walk.
    if let TirExprKind::WithHandler { bindings, body, .. } = &mut expr.kind {
        for binding in bindings {
            lower_dispatch_in_expr(&mut binding.handler, env, ctx);
        }
        lower_dispatch_in_block(body, env, ctx);
        desugar_with_handler(expr, env, ctx);
        return;
    }
    walk_dispatch_children(expr, env, ctx);
}

fn walk_dispatch_children(expr: &mut TirExpr, env: &DispatchEnv, ctx: &mut LowerCtx) {
    match &mut expr.kind {
        TirExprKind::Block(block) | TirExprKind::LabeledBlock { block, .. } => {
            lower_dispatch_in_block(block, env, ctx);
        }
        TirExprKind::If {
            condition,
            then_branch,
            else_branch,
        } => {
            lower_dispatch_in_expr(condition, env, ctx);
            lower_dispatch_in_block(then_branch, env, ctx);
            if let Some(eb) = else_branch {
                lower_dispatch_in_block(eb, env, ctx);
            }
        }
        TirExprKind::Match { expr, arms } => {
            lower_dispatch_in_expr(expr, env, ctx);
            for arm in arms {
                if let Some(g) = &mut arm.guard {
                    lower_dispatch_in_expr(g, env, ctx);
                }
                lower_dispatch_in_expr(&mut arm.body, env, ctx);
            }
        }
        TirExprKind::Call { args, .. } => {
            for arg in args {
                lower_dispatch_in_expr(&mut arg.expr, env, ctx);
            }
        }
        TirExprKind::IndirectCall { callee, args } => {
            lower_dispatch_in_expr(callee, env, ctx);
            for arg in args {
                lower_dispatch_in_expr(arg, env, ctx);
            }
        }
        TirExprKind::CmRawCall { args, .. } => {
            for arg in args {
                lower_dispatch_in_expr(arg, env, ctx);
            }
        }
        TirExprKind::Binary { left, right, .. } => {
            lower_dispatch_in_expr(left, env, ctx);
            lower_dispatch_in_expr(right, env, ctx);
        }
        TirExprKind::ListViewOf { .. } => {
            unreachable!("synthesis::list_view expands every conversion before dispatch")
        }
        TirExprKind::Unary { expr, .. }
        | TirExprKind::Widen { value: expr }
        | TirExprKind::Convert { expr, .. }
        | TirExprKind::Reinterpret { expr }
        | TirExprKind::Move { expr }
        | TirExprKind::FieldAccess { expr, .. }
        | TirExprKind::TupleSpread { expr }
        | TirExprKind::TupleZip { expr }
        | TirExprKind::TupleLen { expr }
        | TirExprKind::TypePackExpansion {
            call_expr: expr, ..
        }
        | TirExprKind::VariantTag { expr }
        | TirExprKind::VariantTest { expr, .. }
        | TirExprKind::VariantPayload { expr, .. } => {
            lower_dispatch_in_expr(expr, env, ctx);
        }
        TirExprKind::VariadicTupleComprehension {
            iterable,
            destructure,
            body,
            ..
        } => {
            lower_dispatch_in_expr(iterable, env, ctx);
            for stmt in destructure {
                lower_dispatch_in_stmt(stmt, env, ctx);
            }
            lower_dispatch_in_expr(body, env, ctx);
        }
        TirExprKind::Assign { target, value } => {
            lower_dispatch_in_expr(target, env, ctx);
            lower_dispatch_in_expr(value, env, ctx);
        }
        TirExprKind::GlobalVarSet { value, .. } => {
            lower_dispatch_in_expr(value, env, ctx);
        }
        TirExprKind::Index { expr, index } => {
            lower_dispatch_in_expr(expr, env, ctx);
            lower_dispatch_in_expr(index, env, ctx);
        }
        TirExprKind::StructLiteral { fields, .. } => {
            for field in fields {
                lower_dispatch_in_expr(&mut field.value, env, ctx);
            }
        }
        TirExprKind::TupleLiteral { elements } | TirExprKind::ArrayLiteral { elements } => {
            for elem in elements {
                lower_dispatch_in_expr(elem, env, ctx);
            }
        }
        TirExprKind::Closure {
            params,
            body,
            body_locals,
            ..
        } => {
            let scope = LocalScope::enter(params.len() as u32, body_locals);
            assert!(
                local_index_bound(body) <= scope.next_local(),
                "a closure's locals must list every local its body reads"
            );
            ctx.scopes.push(scope);
            lower_dispatch_in_expr(body, env, ctx);
            *body_locals = ctx.scopes.pop().expect("closure scope").locals;
        }
        TirExprKind::VariantConstruct { payload, .. } => {
            if let Some(p) = payload {
                lower_dispatch_in_expr(p, env, ctx);
            }
        }
        TirExprKind::WithHandler { .. } => {
            unreachable!(
                "WithHandler is recursed and desugared inside \
                 lower_dispatch_in_expr; walk_dispatch_children should \
                 never see it"
            );
        }
        TirExprKind::IntLiteral { .. }
        | TirExprKind::FloatLiteral { .. }
        | TirExprKind::BoolLiteral(_)
        | TirExprKind::CharLiteral(_)
        | TirExprKind::StringLiteral(_)
        | TirExprKind::BytesLiteral(_)
        | TirExprKind::Null
        | TirExprKind::Unit
        | TirExprKind::Local { .. }
        | TirExprKind::FuncRef { .. }
        | TirExprKind::GlobalVarGet { .. }
        | TirExprKind::Capture { .. }
        | TirExprKind::EnumConstruct { .. } => {}
    }
}

/// One past the largest local index `expr` reads or binds. Nested closures are
/// not descended into: their locals are a different frame.
fn local_index_bound(expr: &TirExpr) -> u32 {
    let mut visitor = LocalIndexBound(0);
    visitor.visit_expr(expr);
    visitor.0
}

struct LocalIndexBound(u32);

impl LocalIndexBound {
    fn note(&mut self, idx: u32) {
        self.0 = self.0.max(idx + 1);
    }

    fn walk_pattern(&mut self, pattern: &TirPattern) {
        match pattern {
            TirPattern::Binding { local_index, .. } | TirPattern::Narrow { local_index, .. } => {
                self.note(*local_index);
            }
            TirPattern::Tuple(items, _) | TirPattern::Or(items) => {
                for p in items {
                    self.walk_pattern(p);
                }
            }
            TirPattern::Variant { bindings, .. } => {
                for p in bindings {
                    self.walk_pattern(p);
                }
            }
            TirPattern::Struct { fields, .. } => {
                for f in fields {
                    self.walk_pattern(&f.pattern);
                }
            }
            TirPattern::Wildcard
            | TirPattern::Literal(_)
            | TirPattern::Enum { .. }
            | TirPattern::ConstantValue { .. }
            | TirPattern::Range { .. }
            | TirPattern::PerInstance { .. } => {}
        }
    }
}

impl TirRefVisitor for LocalIndexBound {
    fn visit_expr(&mut self, expr: &TirExpr) {
        match &expr.kind {
            TirExprKind::Local { index, .. } => self.note(*index),
            TirExprKind::Closure { .. } => return, // separate scope
            TirExprKind::Match {
                expr: scrutinee,
                arms,
            } => {
                self.visit_expr(scrutinee);
                for arm in arms {
                    self.walk_pattern(&arm.pattern);
                    if let Some(guard) = &arm.guard {
                        self.visit_expr(guard);
                    }
                    self.visit_expr(&arm.body);
                }
                return;
            }
            _ => {}
        }
        self.walk_expr(expr);
    }

    fn visit_stmt(&mut self, stmt: &TirStmt) {
        match &stmt.kind {
            TirStmtKind::Let { local_index, .. } => self.note(*local_index),
            TirStmtKind::LetDestructure { pattern, .. } => {
                self.walk_pattern(pattern);
            }
            TirStmtKind::VariadicForOf { binding_local, .. } => self.note(*binding_local),
            _ => {}
        }
        self.walk_stmt(stmt);
    }
}

/// Replace a `WithHandler { bindings, body }` in place with the dispatch
/// protocol: bind every handler, none of which its bindings answer, then per
/// binding, in source order, save the global, build a `$Dispatch_<E>` whose
/// `outer` is the saved value and whose op fields forward to the handler's
/// methods, and install it — then restore in reverse order after the body. A
/// binding with no matching plan panics: annotate and this pass are out of sync.
fn desugar_with_handler(expr: &mut TirExpr, env: &DispatchEnv, ctx: &mut LowerCtx) {
    let span = expr.span;
    let result_type = expr.type_id;

    let TirExprKind::WithHandler {
        bindings, mut body, ..
    } = std::mem::replace(&mut expr.kind, TirExprKind::Unit)
    else {
        return;
    };

    let mut handlers: Vec<TirStmt> = Vec::new();
    let mut install: Vec<TirStmt> = Vec::new();
    let mut restore: Vec<TirStmt> = Vec::new();
    // bundle_group id -> (h_local, h_name). Bindings expanded from one
    // bundled `with &mut h do` clause share a single `$h_<bundle>` local
    // so the handler expression is evaluated exactly once and mutations
    // through any installed effect are observed by every other effect's
    // dispatch closure (closures all capture the same local).
    let mut bundle_locals: IndexMap<u32, (u32, String)> = IndexMap::default();

    for binding in bindings {
        let effect = &binding.effect;
        let interface_name = effect.name();
        let trait_type_args = binding.trait_type_args.clone();
        let key = InstantiationKey {
            effect: effect.clone(),
            type_args: trait_type_args.clone(),
        };
        let plan = env.plans.get(&key).unwrap_or_else(|| {
            panic!(
                "effect-dispatch synthesis: no DispatchPlan for \
                 instantiation `{interface_name}<{trait_type_args:?}>` in module \
                 {} — `identify_active_effects` and \
                 `synthesize_dispatch_infrastructure` are out of sync",
                effect.module()
            )
        });
        let handler_type = handler_reference_type(binding.handler.type_id, &env.type_table);
        let impl_info = binding
            .impl_def
            .and_then(|block| env.impl_index.get(&block))
            .unwrap_or_else(|| {
                panic!(
                    "effect-dispatch synthesis: the `with {interface_name} => h do` \
                     binding names no indexed `impl` block — the elaborator \
                     diagnoses a handler no block answers"
                )
            });

        // Names both the dispatch struct (must agree with
        // `synthesize_dispatch_struct`) and the synthesised locals
        // (`$h_<label>` etc.), so nested `with` blocks installing two
        // instantiations of one resource stay apart in dumps.
        let label = instantiation_label(effect, &trait_type_args, &env.type_table.borrow());

        // 1. let $h_<E> = handler_expr;
        //
        // Bundled bindings share one `$h_<bundle>` local: the first
        // binding in the group emits the `Let`, subsequent bindings
        // reuse the local without re-evaluating the handler expression.
        // Explicit `Effect => handler` bindings always get their own
        // per-effect local, which is what users writing the explicit
        // form expect — distinct expressions installed independently.
        let (h_local, h_name) = if let Some(group_id) = binding.bundle_group {
            if let Some((existing_local, existing_name)) = bundle_locals.get(&group_id) {
                (*existing_local, existing_name.clone())
            } else {
                let bound = bind_handler(
                    binding.handler.clone(),
                    handler_type,
                    [
                        minted_name("h_bundle", group_id),
                        minted_name("hv_bundle", group_id),
                    ],
                    ctx,
                    &mut handlers,
                );
                bundle_locals.insert(group_id, bound.clone());
                bound
            }
        } else {
            bind_handler(
                binding.handler.clone(),
                handler_type,
                [minted_name("h", &label), minted_name("hv", &label)],
                ctx,
                &mut handlers,
            )
        };

        // 2. let $save_<E> = global.get $effect_<E>;
        let save_local = ctx.alloc_local(plan.nullable_ref_type_id);
        let save_name = minted_name("save", &label);
        let global_get = TirExpr::new(
            TirExprKind::GlobalVarGet {
                module_source: env.entry_source.clone(),
                name: plan.global_name.clone(),
            },
            plan.nullable_ref_type_id,
            span,
        );
        install.push(TirStmt::new(
            TirStmtKind::Let {
                name: save_name.clone(),
                local_index: save_local,
                is_mut: false,
                type_id: plan.nullable_ref_type_id,
                value: Some(global_get),
                storage: LetStorage::Aliased,
            },
            span,
        ));

        // 3. let $d_<E> = $Dispatch_<E> { outer: $save_<E>, op_n: ..., ... };
        let mut struct_fields: Vec<TirStructField> = Vec::new();
        struct_fields.push(TirStructField {
            name: "outer".to_string(),
            value: TirExpr::new(
                TirExprKind::Local {
                    index: save_local,
                    name: save_name.clone(),
                },
                plan.nullable_ref_type_id,
                span,
            ),
            field_index: 0,
        });
        for op in &plan.operations {
            // An op the impl defines calls into the handler; the rest are the
            // block's rest clause, defaulting to a trap.
            let closure_expr = if impl_info.methods.contains_key(&op.name) {
                build_handler_op_closure(
                    op,
                    impl_info,
                    handler_type,
                    h_local,
                    &h_name,
                    &env.entry_source,
                    &env.type_table,
                )
            } else if impl_info.rest == Some(RestClause::Forward) {
                build_forward_closure(op, plan, &env.entry_source, &env.type_table)
            } else if impl_info.rest.is_none()
                && op.has_default
                && !plan.open_boundary_ops.contains(&op.def)
            {
                // No rest clause, and the interface said what the operation
                // does unhandled. `..trap` above wins over that — a mock means
                // it — and a boundary-open operation keeps the wrapper's
                // routing to the consumer's implementation.
                build_default_closure(op, plan, interface_name, &env.type_table)
            } else {
                build_trap_closure(op, &env.type_table)
            };
            let field_index = *plan.field_indices.get(&op.name).unwrap();
            let field_name = plan.field_names.get(&op.name).unwrap().clone();
            struct_fields.push(TirStructField {
                name: field_name,
                value: closure_expr,
                field_index,
            });
        }
        let d_local = ctx.alloc_local(plan.struct_type_id);
        let d_name = minted_name("d", &label);
        let struct_lit = TirExpr::new(
            TirExprKind::StructLiteral {
                struct_type: plan.struct_type_id,
                struct_name: dispatch_struct_name(&label),
                fields: struct_fields,
            },
            plan.struct_type_id,
            span,
        );
        install.push(TirStmt::new(
            TirStmtKind::Let {
                name: d_name.clone(),
                local_index: d_local,
                is_mut: false,
                type_id: plan.struct_type_id,
                value: Some(struct_lit),
                storage: LetStorage::Taken,
            },
            span,
        ));

        // 4. global.set $effect_<E> = Some(&$d_<E>);
        let d_local_expr = TirExpr::new(
            TirExprKind::Local {
                index: d_local,
                name: d_name,
            },
            plan.struct_type_id,
            span,
        );
        let d_ref = ref_expr(d_local_expr, plan.inner_ref_type_id, span);
        let some_d_ref = {
            let tt = env.type_table.borrow();
            option_some(d_ref, plan.nullable_ref_type_id, tt.compiler_items())
        };
        let set_global = |value: TirExpr| {
            TirStmt::new(
                TirStmtKind::Expr(TirExpr::new(
                    TirExprKind::GlobalVarSet {
                        module_source: env.entry_source.clone(),
                        name: plan.global_name.clone(),
                        value: Box::new(value),
                    },
                    TypeTable::UNIT,
                    span,
                )),
                span,
            )
        };
        install.push(set_global(some_d_ref));

        // Queue restore (will be applied in reverse install order).
        let saved_expr = TirExpr::new(
            TirExprKind::Local {
                index: save_local,
                name: save_name,
            },
            plan.nullable_ref_type_id,
            span,
        );
        restore.push(set_global(saved_expr));
    }

    // The body runs in a labeled block, and every jump out of the `with` leaves
    // that block by `break`, recording in a slot where it was going. The
    // restore runs after the block, then the recorded jump. Drop elaboration
    // runs on this shape, so the body's locals drop under the handler and
    // everything outside the `with`, a handler held by value included, drops
    // after the restore, on every path out.
    let label = ctx.fresh_with_label();
    let mut redirector = ExitRedirector::new(&label, &env.type_table, ctx);
    redirector.visit_block(&mut body);
    let exits = redirector.exits;

    let is_never = env.type_table.borrow().is_never(result_type);
    let result_slot = (result_type != TypeTable::UNIT && !is_never)
        .then(|| ExitSlot::new(result_type, "with_result", &env.type_table, ctx));

    let mut stmts = handlers;
    stmts.extend(install);
    for slot in result_slot
        .iter()
        .chain(exits.iter().map(|exit| &exit.slot))
    {
        stmts.push(slot.declare(&env.type_table));
    }
    let body_span = body.span;
    let body_expr = TirExpr::new(TirExprKind::Block(body), result_type, body_span);
    let run_body = match &result_slot {
        Some(slot) => slot.fill(body_expr, &env.type_table),
        None => TirStmt::new(TirStmtKind::Expr(body_expr), body_span),
    };
    stmts.push(TirStmt::new(
        TirStmtKind::LabeledBlock {
            label,
            block: TirBlock::new(vec![run_body], body_span),
        },
        body_span,
    ));
    stmts.extend(restore.into_iter().rev());
    for exit in exits {
        stmts.push(TirStmt::new(
            TirStmtKind::If {
                condition: exit.slot.is_filled(),
                then_block: TirBlock::new(vec![exit.jump], body_span),
                else_block: None,
            },
            body_span,
        ));
    }
    match result_slot {
        Some(slot) => stmts.push(TirStmt::new(TirStmtKind::Expr(slot.take()), body_span)),
        None if is_never => stmts.push(TirStmt::new(
            TirStmtKind::Expr(unreachable_call(result_type, span)),
            span,
        )),
        None => {}
    }

    expr.kind = TirExprKind::Block(TirBlock::new(stmts, span));
    expr.type_id = result_type;
}

/// A local of type `Option<T>` that holds a value across the restore: a
/// jump's value, or the body's.
struct ExitSlot {
    local: u32,
    name: String,
    option_type: TypeId,
    payload_type: TypeId,
    some_index: u32,
    some_name: String,
}

impl ExitSlot {
    fn new(
        payload_type: TypeId,
        what: &str,
        type_table: &Rc<RefCell<TypeTable>>,
        ctx: &mut LowerCtx,
    ) -> Self {
        let option_type = type_table.borrow_mut().make_option(payload_type);
        let (some_name, some_index) = {
            let tt = type_table.borrow();
            let (_, _, name, index) = tt
                .compiler_items()
                .require_variant_case(CompilerItem::OptionSome);
            (name.to_string(), index)
        };
        let local = ctx.alloc_local(option_type);
        Self {
            local,
            name: minted_name(what, local),
            option_type,
            payload_type,
            some_index,
            some_name,
        }
    }

    fn place(&self) -> TirExpr {
        local_ref(self.local, &self.name, self.option_type)
    }

    fn declare(&self, type_table: &Rc<RefCell<TypeTable>>) -> TirStmt {
        let none = option_none(self.option_type, type_table.borrow().compiler_items());
        let_mut_stmt(&self.name, self.local, self.option_type, none)
    }

    fn fill(&self, value: TirExpr, type_table: &Rc<RefCell<TypeTable>>) -> TirStmt {
        let some = option_some(
            value,
            self.option_type,
            type_table.borrow().compiler_items(),
        );
        expr_stmt(assign(self.place(), some))
    }

    fn is_filled(&self) -> TirExpr {
        TirExpr::new(
            TirExprKind::VariantTest {
                expr: Box::new(self.place()),
                case_index: self.some_index,
                case_name: self.some_name.clone(),
            },
            TypeTable::BOOL,
            synth_span(),
        )
    }

    fn take(&self) -> TirExpr {
        TirExpr::new(
            TirExprKind::VariantPayload {
                expr: Box::new(self.place()),
                case_index: self.some_index,
                payload_type: self.payload_type,
            },
            self.payload_type,
            synth_span(),
        )
        .moved()
    }
}

/// A jump out of a `with` body, taken after the restore once its slot is
/// filled.
struct Exit {
    slot: ExitSlot,
    jump: TirStmt,
}

/// Turn every jump that leaves the `with` body into a `break` out of the
/// body's labeled block: any `Return`, and a `Break`/`Continue` whose target is
/// not open inside the body. The jump's value is computed where the jump was,
/// under the do-block's handler (`return Counter::next()`), and parked in a
/// slot. `Closure` bodies are skipped.
struct ExitRedirector<'a, 'b> {
    /// The label of the body's block, which each redirected jump breaks.
    label: &'a str,
    type_table: &'a Rc<RefCell<TypeTable>>,
    /// What the walk entered inside the `with` body.
    scope: ExitScope,
    ctx: &'b mut LowerCtx,
    /// The redirected jumps, in the order the walk met them.
    exits: Vec<Exit>,
}

impl<'a, 'b> ExitRedirector<'a, 'b> {
    fn new(label: &'a str, type_table: &'a Rc<RefCell<TypeTable>>, ctx: &'b mut LowerCtx) -> Self {
        Self {
            label,
            type_table,
            scope: ExitScope::default(),
            ctx,
            exits: Vec::new(),
        }
    }

    fn visit_block(&mut self, block: &mut TirBlock) {
        let mut i = 0;
        while i < block.stmts.len() {
            // Nested exits inside an `If`/`Match`/`LabeledBlock`/loop body are
            // redirected first, then the stmt itself if it is one.
            self.visit_stmt(&mut block.stmts[i]);
            if !self.scope.exits(&block.stmts[i].kind) {
                i += 1;
                continue;
            }
            let span = block.stmts[i].span;
            let mut jump = block.stmts.remove(i);
            let carried = match &mut jump.kind {
                TirStmtKind::Return { value } | TirStmtKind::Break { value, .. } => value.as_mut(),
                _ => None,
            };
            let payload_type = carried.as_ref().map_or(TypeTable::UNIT, |v| v.type_id);
            let slot = ExitSlot::new(payload_type, "exit", self.type_table, self.ctx);
            let parked = match carried {
                Some(value) => std::mem::replace(value, slot.take()),
                None => TirExpr::new(TirExprKind::Unit, TypeTable::UNIT, span),
            };
            let fill = TirStmt {
                source: jump.source,
                ..slot.fill(parked, self.type_table)
            };
            let leave = TirStmt::new(
                TirStmtKind::Break {
                    label: Some(self.label.to_string()),
                    value: None,
                },
                span,
            );
            block.stmts.splice(i..i, [fill, leave]);
            i += 2;
            self.exits.push(Exit { slot, jump });
        }
    }

    fn visit_stmt(&mut self, stmt: &mut TirStmt) {
        match &mut stmt.kind {
            TirStmtKind::Expr(value)
            | TirStmtKind::LetDestructure { value, .. }
            // A `yield` and a `task return` deliver the result but stay in the
            // body.
            | TirStmtKind::Yield { value }
            | TirStmtKind::TaskReturn { value } => self.visit_expr(value),
            TirStmtKind::Let { value, .. }
            | TirStmtKind::Return { value }
            | TirStmtKind::Break { value, .. } => {
                if let Some(v) = value {
                    self.visit_expr(v);
                }
            }
            TirStmtKind::Continue => {}
            TirStmtKind::Loop { body } => {
                self.scope.enter_loop();
                self.visit_block(body);
                self.scope.leave_loop();
            }
            TirStmtKind::VariadicForOf { iterable, body, .. } => {
                self.visit_expr(iterable);
                self.scope.enter_loop();
                self.visit_block(body);
                self.scope.leave_loop();
            }
            TirStmtKind::LabeledBlock { label, block } => {
                self.scope.enter_label(label);
                self.visit_block(block);
                self.scope.leave_label();
            }
            TirStmtKind::If {
                condition,
                then_block,
                else_block,
            } => {
                self.visit_expr(condition);
                self.visit_block(then_block);
                if let Some(eb) = else_block {
                    self.visit_block(eb);
                }
            }
        }
    }

    fn visit_expr(&mut self, expr: &mut TirExpr) {
        match &mut expr.kind {
            TirExprKind::Block(block) => self.visit_block(block),
            TirExprKind::LabeledBlock { label, block, .. } => {
                self.scope.enter_label(label);
                self.visit_block(block);
                self.scope.leave_label();
            }
            TirExprKind::If {
                condition,
                then_branch,
                else_branch,
            } => {
                self.visit_expr(condition);
                self.visit_block(then_branch);
                if let Some(eb) = else_branch {
                    self.visit_block(eb);
                }
            }
            TirExprKind::Match { expr: scrut, arms } => {
                self.visit_expr(scrut);
                for arm in arms {
                    if let Some(g) = &mut arm.guard {
                        self.visit_expr(g);
                    }
                    self.visit_expr(&mut arm.body);
                }
            }
            TirExprKind::Closure { .. } => {
                // Closure bodies are a separate function: their
                // `return`/`break`/`continue` target the closure, not
                // the enclosing `with`. Do not descend.
            }
            TirExprKind::WithHandler { .. } => {
                unreachable!(
                    "inner WithHandler should already be desugared to a \
                     plain Block by the recursive `lower_dispatch_in_expr`"
                );
            }
            TirExprKind::Binary { left, right, .. } => {
                self.visit_expr(left);
                self.visit_expr(right);
            }
            TirExprKind::ListViewOf { .. } => {
                unreachable!("synthesis::list_view expands every conversion before dispatch")
            }
            TirExprKind::Unary { expr: inner, .. }
            | TirExprKind::Widen { value: inner }
            | TirExprKind::Convert { expr: inner, .. }
            | TirExprKind::Reinterpret { expr: inner }
            | TirExprKind::Move { expr: inner }
            | TirExprKind::FieldAccess { expr: inner, .. }
            | TirExprKind::TupleSpread { expr: inner }
            | TirExprKind::TupleZip { expr: inner }
            | TirExprKind::TupleLen { expr: inner }
            | TirExprKind::TypePackExpansion {
                call_expr: inner, ..
            }
            | TirExprKind::VariantTag { expr: inner }
            | TirExprKind::VariantTest { expr: inner, .. }
            | TirExprKind::VariantPayload { expr: inner, .. } => {
                self.visit_expr(inner);
            }
            TirExprKind::VariadicTupleComprehension {
                iterable,
                destructure,
                body,
                ..
            } => {
                self.visit_expr(iterable);
                for stmt in destructure {
                    self.visit_stmt(stmt);
                }
                self.visit_expr(body);
            }
            TirExprKind::Assign { target, value }
            | TirExprKind::Index {
                expr: target,
                index: value,
            } => {
                self.visit_expr(target);
                self.visit_expr(value);
            }
            TirExprKind::GlobalVarSet { value, .. } => self.visit_expr(value),
            TirExprKind::Call { args, .. } => {
                for arg in args {
                    self.visit_expr(&mut arg.expr);
                }
            }
            TirExprKind::CmRawCall { args, .. } => {
                for arg in args {
                    self.visit_expr(arg);
                }
            }
            TirExprKind::IndirectCall { callee, args } => {
                self.visit_expr(callee);
                for arg in args {
                    self.visit_expr(arg);
                }
            }
            TirExprKind::StructLiteral { fields, .. } => {
                for f in fields {
                    self.visit_expr(&mut f.value);
                }
            }
            TirExprKind::TupleLiteral { elements } | TirExprKind::ArrayLiteral { elements } => {
                for e in elements {
                    self.visit_expr(e);
                }
            }
            TirExprKind::VariantConstruct { payload, .. } => {
                if let Some(p) = payload {
                    self.visit_expr(p);
                }
            }
            TirExprKind::IntLiteral { .. }
            | TirExprKind::FloatLiteral { .. }
            | TirExprKind::BoolLiteral(_)
            | TirExprKind::CharLiteral(_)
            | TirExprKind::StringLiteral(_)
            | TirExprKind::BytesLiteral(_)
            | TirExprKind::Null
            | TirExprKind::Unit
            | TirExprKind::Local { .. }
            | TirExprKind::FuncRef { .. }
            | TirExprKind::GlobalVarGet { .. }
            | TirExprKind::Capture { .. }
            | TirExprKind::EnumConstruct { .. } => {}
        }
    }
}

/// Repackage a handler method's resolved `T` as the `AsyncCall<T>` its call
/// site reads, through the `$cm_wrap_async__*` adapter of the CM function the
/// operation binds. The adapter takes no argument when `T` is unit, so the
/// method call becomes a statement and the wrap is the block's trailing
/// expression.
fn wrap_async_result(
    op: &TirEffectOp,
    method_call: TirExpr,
    method_ret: TypeId,
    entry_source: &ModuleSource,
    span: token::Span,
) -> TirExpr {
    // The elaborator rejects a handler impl for a user-defined async effect.
    let cm_function = op
        .cm_name
        .as_deref()
        .and_then(|cm_name| cm_payload_function_key(cm_name, &op.name))
        .expect("a handled async operation binds a CM import");
    let (wrap_args, prelude) = if method_ret == TypeTable::UNIT {
        (
            vec![],
            vec![TirStmt::new(TirStmtKind::Expr(method_call), span)],
        )
    } else {
        (vec![CallArg::new(method_call, false)], vec![])
    };
    let wrap_call = TirExpr::new(
        TirExprKind::Call {
            func: Box::new(FunctionRef {
                module_source: entry_source.clone(),
                name: cm_wrap_async_func_name(&cm_function),
                template: None,
                monomorph_info: None,
                method_info: None,
            }),
            type_args: vec![],
            args: CallArgs::free(wrap_args),
        },
        op.return_type,
        span,
    );
    if prelude.is_empty() {
        return wrap_call;
    }
    let mut stmts = prelude;
    stmts.push(TirStmt::new(TirStmtKind::Expr(wrap_call), span));
    TirExpr::new(
        TirExprKind::Block(TirBlock::new(stmts, span)),
        op.return_type,
        span,
    )
}

/// The parameters of a closure standing in for an operation: the operation's
/// own, none of which the stub writes.
fn op_closure_params(op: &TirEffectOp, span: Span) -> Vec<TirLocal> {
    op.params
        .iter()
        .map(|p| TirLocal {
            name: p.name.clone(),
            type_id: p.type_id,
            is_mut: false,
            span,
        })
        .collect()
}

/// The arguments an operation's closure hands on: each of its parameters,
/// moved.
fn forwarded_args(op: &TirEffectOp, span: Span) -> Vec<CallArg> {
    op.params
        .iter()
        .enumerate()
        .map(|(i, p)| {
            CallArg::new(
                TirExpr::new(
                    TirExprKind::Local {
                        index: i as u32,
                        name: p.name.clone(),
                    },
                    p.type_id,
                    span,
                )
                .moved(),
                false,
            )
        })
        .collect()
}

/// The type the dispatch closures hold a handler of `handler_type` as: a
/// reference as it is, and a value as the `&mut` to the copy
/// [`bind_handler`] makes.
fn handler_reference_type(handler_type: TypeId, type_table: &RefCell<TypeTable>) -> TypeId {
    if type_table
        .borrow()
        .spelled_ref_pointee(handler_type)
        .is_some()
    {
        handler_type
    } else {
        type_table.borrow_mut().make_mut_ref(handler_type)
    }
}

/// Declare into `prelude` the local, named `name`, that the dispatch closures
/// read `handler` from, of `reference_type` ([`handler_reference_type`]): a
/// reference as it is, and a value as `&mut` of a copy of it named
/// `copy_name`. A handler written by value is a copy, which its `&mut self`
/// methods change for the rest of the block.
fn bind_handler(
    handler: TirExpr,
    reference_type: TypeId,
    [name, copy_name]: [String; 2],
    ctx: &mut LowerCtx,
    prelude: &mut Vec<TirStmt>,
) -> (u32, String) {
    let span = handler.span;
    let value_type = handler.type_id;
    let reference = if reference_type == value_type {
        handler
    } else {
        let copy = ctx.alloc_local(value_type);
        prelude.push(let_mut_stmt(&copy_name, copy, value_type, handler));
        mut_ref_expr(
            local_ref(copy, &copy_name, value_type),
            reference_type,
            span,
        )
    };
    let local = ctx.alloc_local(reference_type);
    prelude.push(TirStmt::new(
        TirStmtKind::Let {
            name: name.clone(),
            local_index: local,
            is_mut: false,
            type_id: reference_type,
            value: Some(reference),
            storage: LetStorage::Aliased,
        },
        span,
    ));
    (local, name)
}

/// Build the `op_<n>` closure `|<op_params>| $h_<E>.<E>::<op>(<op_params>)` for
/// one (effect, op, handler-impl) triple. The receiver is a `Capture { index: 0 }`
/// holding whatever `$h_<E>` holds, which the lower-phase closure pass turns
/// into a field access on the functor struct. Typed at the call-site type, so an
/// async operation wraps the result in its CM function's `$cm_wrap_async__*`.
fn build_handler_op_closure(
    op: &TirEffectOp,
    impl_info: &HandlerImplInfo,
    handler_type: TypeId,
    h_local_index: u32,
    h_name: &str,
    entry_source: &ModuleSource,
    type_table: &std::rc::Rc<std::cell::RefCell<TypeTable>>,
) -> TirExpr {
    let span = synth_span();

    // Closure-local indices start fresh at 0.
    let closure_params = op_closure_params(op, span);
    let arg_call_args = forwarded_args(op, span);

    let target = impl_info
        .methods
        .get(&op.name)
        .expect("caller checked impl_info.methods.contains_key(&op.name)");
    // The mangled name and `method_info` reify registered: for a generic impl,
    // the template.
    let template = FunctionRef {
        module_source: impl_info.impl_module.clone(),
        name: target.mangled_name.clone(),
        template: target.template.clone(),
        monomorph_info: None,
        method_info: Some(target.method_info.clone()),
    };
    let method_ret = impl_method_return_type(op, &type_table.borrow());
    let call_kind = if target.takes_self {
        // `$h.<op>(<args>)`, which the monomorphizer instantiates from `$h`'s type.
        let receiver = TirExpr::new(
            TirExprKind::Capture {
                index: 0,
                name: h_name.to_string(),
            },
            handler_type,
            span,
        );
        TirExprKind::method_call(receiver, template, vec![], arg_call_args)
    } else {
        TirExprKind::Call {
            func: Box::new(static_handler_method_ref(
                template,
                target,
                impl_info.is_blanket,
                handler_type,
                &type_table.borrow(),
            )),
            type_args: vec![],
            args: CallArgs::free(arg_call_args),
        }
    };
    let method_call = TirExpr::new(call_kind, method_ret, span);

    let closure_ret = op.return_type;
    let body = if op.is_async {
        wrap_async_result(op, method_call, method_ret, entry_source, span)
    } else {
        method_call
    };

    let captures = if target.takes_self {
        vec![TirCapture {
            name: h_name.to_string(),
            source: CaptureSource::Local(h_local_index),
            type_id: handler_type,
            through_ref: false,
        }]
    } else {
        Vec::new()
    };

    let param_types: Vec<TypeId> = closure_params.iter().map(|p| p.type_id).collect();
    // A `&mut self` handler method writes the handler the closure holds.
    let func_type = type_table.borrow_mut().make_function_with_mut(
        target.takes_mut_self,
        param_types,
        closure_ret,
        vec![],
    );

    TirExpr::new(
        TirExprKind::Closure {
            params: closure_params,
            body: Box::new(body),
            captures,
            functor_id: None,
            address_taken_locals: Box::default(),
            // Synthetic dispatch closure; no body-level let-bindings.
            body_locals: Vec::new(),
        },
        func_type,
        span,
    )
}

/// The static call target of a handler method that declares no `self`: its
/// `template`, instantiated at the handler type's own arguments, or at the
/// handler type itself for a blanket impl.
fn static_handler_method_ref(
    template: FunctionRef,
    target: &HandlerMethodTarget,
    is_blanket: bool,
    handler_type: TypeId,
    tt: &TypeTable,
) -> FunctionRef {
    let handler = deref_type(tt, handler_type);
    let type_args = if is_blanket {
        vec![handler]
    } else {
        tt.nominal_type_args(handler).unwrap_or_default()
    };
    if type_args.is_empty() {
        return template;
    }
    let arg_names: Vec<FqTypeName> = type_args.iter().map(|t| tt.fq_type_name(*t)).collect();
    // A blanket's instance is named after the type it answers for, as a
    // written static call through the blanket names it.
    let method_info = if is_blanket {
        LocalMethodName::new(
            tt.fq_base_type_name(handler),
            target.method_info.trait_name.clone(),
            target.method_info.method_name.clone(),
        )
    } else {
        target.method_info.clone()
    }
    .with_struct_type_args(&arg_names);
    FunctionRef {
        module_source: template.module_source,
        name: method_info.to_mangled_name(),
        template: template.template,
        monomorph_info: Some(MonomorphInfo {
            generic_name: target.mangled_name.clone(),
            impl_type_args: type_args,
            method_type_args: Vec::new(),
            is_blanket,
        }),
        method_info: Some(method_info),
    }
}

/// Build the `|<op_params>| { unreachable() }` stub for an operation the
/// installed handler does not implement — one falling under the `..` wildcard in
/// `impl Effect for T`. `unreachable` returns `Never`, which subtypes any return
/// type, so the stub is well-typed at `fn(<op_params>) -> <op_ret>` and captures
/// nothing.
fn build_trap_closure(
    op: &TirEffectOp,
    type_table: &std::rc::Rc<std::cell::RefCell<TypeTable>>,
) -> TirExpr {
    let span = synth_span();
    op_stub_closure(op, unreachable_call(op.return_type, span), type_table)
}

/// A closure of `op`'s signature whose whole body is `body`: no captures and
/// no locals of its own.
fn op_stub_closure(
    op: &TirEffectOp,
    body: TirExpr,
    type_table: &std::rc::Rc<std::cell::RefCell<TypeTable>>,
) -> TirExpr {
    let span = body.span;
    let params = op_closure_params(op, span);
    let param_types: Vec<TypeId> = params.iter().map(|p| p.type_id).collect();
    let func_type = type_table
        .borrow_mut()
        .make_function(param_types, op.return_type, vec![]);
    TirExpr::new(
        TirExprKind::Closure {
            params,
            body: Box::new(body),
            captures: Vec::new(),
            functor_id: None,
            address_taken_locals: Box::default(),
            body_locals: Vec::new(),
        },
        func_type,
        span,
    )
}

/// The stub for an operation a handler leaves out with no rest clause: call the
/// operation's default implementation directly, so the slot behaves as the
/// declaration says the operation behaves when nothing answers for it.
///
/// Like every handler body, it runs in the outer scope — the wrapper installs
/// `outer` before calling any slot — so an `E::op(...)` inside the default
/// reaches the next handler out, not the handler this default is filling.
fn build_default_closure(
    op: &TirEffectOp,
    plan: &DispatchPlan,
    interface_name: &str,
    type_table: &std::rc::Rc<std::cell::RefCell<TypeTable>>,
) -> TirExpr {
    let span = synth_span();
    let args = forwarded_args(op, span);
    let body = TirExpr::new(
        TirExprKind::Call {
            func: Box::new(FunctionRef {
                module_source: plan.decl_module.clone(),
                name: effect_default_impl_name(interface_name, &op.name),
                template: None,
                monomorph_info: None,
                method_info: None,
            }),
            type_args: Vec::new(),
            args: CallArgs::free(args),
        },
        op.return_type,
        span,
    );
    op_stub_closure(op, body, type_table)
}

/// Build the stub for an operation a `..forward` block leaves out: call the
/// operation's own dispatch wrapper, which by then has installed `outer`, so
/// the call lands on the next handler out. Named directly rather than emitted
/// as `E::op(...)` because call-site rewriting has already run.
fn build_forward_closure(
    op: &TirEffectOp,
    plan: &DispatchPlan,
    entry_source: &ModuleSource,
    type_table: &std::rc::Rc<std::cell::RefCell<TypeTable>>,
) -> TirExpr {
    let span = synth_span();
    let args = forwarded_args(op, span);
    let wrapper_name = plan
        .wrapper_names
        .get(&op.name)
        .expect("wrapper name registered for every op in the plan")
        .clone();
    let body = wrapper_call(wrapper_name, args, op.return_type, span, entry_source);
    op_stub_closure(op, body, type_table)
}

/// Rewrite every effect-operation call site to route through a dispatch wrapper.
/// Runs before `cm_binding`, so it matches the two pre-adapter shapes the
/// elaborator emits: a `Call` naming its operation (`TemplateId::Operation`)
/// for `Effect::op(…)`, and a method call naming a resource's operation. Calls
/// inside `$effect_dispatch__*` are left alone.
fn rewrite_call_sites_to_wrappers(
    project: &mut Package,
    plans: &IndexMap<InstantiationKey, DispatchPlan>,
) {
    let entry_source = project.entry_module_source.clone();
    let (user_to_wrapper, resource_op_wrappers) = build_wrapper_indexes(project, plans);
    project.resource_wrappers.clone_from(&resource_op_wrappers);

    for module in dispatching_modules(project) {
        let ctx = RewriteCtx {
            user_to_wrapper: &user_to_wrapper,
            resource_op_wrappers: &resource_op_wrappers,
            type_table: module.type_table.clone(),
            entry_source: &entry_source,
        };
        rewrite_calls_in_functions(&module.functions, &ctx);
    }
}

/// Whether an operation `module` performs reaches the installed handler.
/// `core:rt` is what a handler runs on, and what reports its failure: a panic
/// whose text went to a handled stream would say nothing.
fn dispatches(module: &ModuleSource) -> bool {
    !module.is_core_rt()
}

/// The modules whose calls dispatch. A function names its own module only once
/// link has set it.
fn dispatching_modules(project: &Package) -> impl Iterator<Item = &TirModule> {
    project
        .tir_modules
        .values()
        .filter(|module| dispatches(&module.module_source))
}

fn rewrite_calls_in_functions(
    functions: &[std::rc::Rc<std::cell::RefCell<TirFunction>>],
    ctx: &RewriteCtx<'_>,
) {
    for func_rc in functions {
        let mut func = func_rc.borrow_mut();
        if func.is_dispatch_wrapper || !dispatches(&func.module_source) {
            continue;
        }
        if let Some(body) = &mut func.body {
            rewrite_calls_in_block(body, ctx);
        }
    }
}

/// `(resource, operation name) → [(type_args, wrapper_name)]`. Keyed by the
/// operation's name rather than its `#[cm]` import, which a resource declared
/// without `#[cm(...)]` lacks.
/// Outlives its pass: an instance minted later routes through the same wrappers.
pub type ResourceWrapperIndex = IndexMap<(DefId, String), Vec<(Vec<TypeId>, String)>>;

/// `op → wrapper_name` for user-effect calls (e.g. `Counter::next()`).
type EffectOpWrappers = IndexMap<DefId, String>;

/// One lookup map per call shape: an effect op keys on its declaration, a
/// resource method on `(resource, cm_name)` plus its type args.
fn build_wrapper_indexes(
    project: &Package,
    plans: &IndexMap<InstantiationKey, DispatchPlan>,
) -> (EffectOpWrappers, ResourceWrapperIndex) {
    let effect_index = build_effect_index(project);
    let mut user_to_wrapper = EffectOpWrappers::default();
    let mut resource_op_wrappers: ResourceWrapperIndex = IndexMap::default();
    for (key, plan) in plans {
        let effect = &key.effect;
        let is_resource = effect_index[effect].is_resource;
        for op in &plan.operations {
            let wrapper_name = plan
                .wrapper_names
                .get(&op.name)
                .expect("wrapper name registered for op");
            if is_resource {
                resource_op_wrappers
                    .entry((effect.def(), op.name.clone()))
                    .or_default()
                    .push((key.type_args.clone(), wrapper_name.clone()));
            } else {
                // Effect op: route by its declaration regardless of whether
                // the op carries a CM attribute (the
                // WASI effect adapter generation in cm_binding still kicks in
                // for the wrapper fallback).
                user_to_wrapper.insert(op.def, wrapper_name.clone());
            }
        }
    }
    (user_to_wrapper, resource_op_wrappers)
}

/// The resource half of [`rewrite_call_sites_to_wrappers`] again, for the
/// drops `affine_drop` inserts after it: an installed handler sees a
/// scope-exit drop as it sees one the user wrote (WEP: Affine Types).
pub fn rewrite_resource_drops(project: &Package) {
    for module in dispatching_modules(project) {
        rewrite_resource_calls(
            &module.functions,
            &project.resource_wrappers,
            &module.type_table,
            &project.entry_module_source,
        );
    }
}

/// Post-monomorphize half of [`rewrite_call_sites_to_wrappers`]: a `#[cm]` call
/// whose receiver was a type parameter matched no instantiation until now. The
/// functions ahead of `from` were rewritten already.
pub fn rewrite_resource_calls_monomorphized(flat: &mut FlatPackage, from: usize) {
    rewrite_resource_calls(
        &flat.functions[from..],
        &flat.resource_wrappers,
        &flat.type_table,
        &flat.entry_module_source,
    );
}

fn rewrite_resource_calls(
    functions: &[std::rc::Rc<std::cell::RefCell<TirFunction>>],
    resource_op_wrappers: &ResourceWrapperIndex,
    type_table: &std::rc::Rc<std::cell::RefCell<TypeTable>>,
    entry_source: &ModuleSource,
) {
    if resource_op_wrappers.is_empty() {
        return;
    }
    let no_user_effect_calls = IndexMap::default();
    let ctx = RewriteCtx {
        user_to_wrapper: &no_user_effect_calls,
        resource_op_wrappers,
        type_table: type_table.clone(),
        entry_source,
    };
    rewrite_calls_in_functions(functions, &ctx);
}

/// Read-only context threaded through the call-site rewriter. Bundles
/// the lookup maps and the type table so the recursive walker stays
/// concise. `type_table` is held as the `Rc<RefCell<>>` Form so the
/// rewriter can both query existing types (`get`) and intern fresh
/// `Ref(<receiver-type>)` ids when wrapping a value receiver to match
/// the wrapper's `&Self` first parameter.
struct RewriteCtx<'a> {
    user_to_wrapper: &'a EffectOpWrappers,
    /// For resource method calls. Multiple instantiations live under the same
    /// key; the rewriter narrows by the call's type args.
    resource_op_wrappers: &'a ResourceWrapperIndex,
    type_table: std::rc::Rc<std::cell::RefCell<TypeTable>>,
    entry_source: &'a ModuleSource,
}

/// Pick the wrapper name for a resource method/call. Returns `None` if no
/// instantiation matches (the call falls through to `cm_binding`'s normal
/// rewriting).
fn pick_resource_wrapper(
    resource: DefId,
    op_name: &str,
    call_type_args: &[TypeId],
    ctx: &RewriteCtx<'_>,
) -> Option<String> {
    // `Child::inherited(&c)` names the child, and the operation is keyed under
    // the ancestor declaring it.
    let candidates = ctx
        .type_table
        .borrow()
        .resource_chain(resource)
        .find_map(|declaring| {
            ctx.resource_op_wrappers
                .get(&(declaring, op_name.to_string()))
        })?;
    candidates
        .iter()
        .find(|(args, _)| args == call_type_args)
        .map(|(_, name)| name.clone())
}

/// The resource declaring an operation, as `resource_op_wrappers` keys it.
fn declaring_resource(method_info: &LocalMethodName) -> Option<DefId> {
    if let Some(trait_name) = &method_info.trait_name {
        return trait_name.canonical();
    }
    let Receiver::Type(resource) = method_info.receiver() else {
        return None;
    };
    resource.head().def()
}

/// The type args of a resource type behind any `Ref`/`MutRef`, if the type is
/// a resource.
fn resource_type_args(type_id: TypeId, type_table: &TypeTable) -> Option<Vec<TypeId>> {
    let head = type_table.peel_spelled_refs(type_id);
    type_table.resource_def_of(head)?;
    Some(type_table.generic_type_args(head).unwrap_or_default())
}

fn rewrite_calls_in_block(block: &mut TirBlock, ctx: &RewriteCtx<'_>) {
    for stmt in &mut block.stmts {
        rewrite_calls_in_stmt(stmt, ctx);
    }
}

fn rewrite_calls_in_stmt(stmt: &mut TirStmt, ctx: &RewriteCtx<'_>) {
    match &mut stmt.kind {
        TirStmtKind::Expr(value)
        | TirStmtKind::Yield { value }
        | TirStmtKind::TaskReturn { value } => {
            rewrite_calls_in_expr(value, ctx);
        }
        TirStmtKind::Let { value, .. }
        | TirStmtKind::Return { value }
        | TirStmtKind::Break { value, .. } => {
            if let Some(v) = value {
                rewrite_calls_in_expr(v, ctx);
            }
        }
        TirStmtKind::Continue => {}
        TirStmtKind::Loop { body } | TirStmtKind::LabeledBlock { block: body, .. } => {
            rewrite_calls_in_block(body, ctx);
        }
        TirStmtKind::If {
            condition,
            then_block,
            else_block,
        } => {
            rewrite_calls_in_expr(condition, ctx);
            rewrite_calls_in_block(then_block, ctx);
            if let Some(eb) = else_block {
                rewrite_calls_in_block(eb, ctx);
            }
        }
        TirStmtKind::LetDestructure { value, .. } => {
            rewrite_calls_in_expr(value, ctx);
        }
        TirStmtKind::VariadicForOf { iterable, body, .. } => {
            rewrite_calls_in_expr(iterable, ctx);
            rewrite_calls_in_block(body, ctx);
        }
    }
}

fn rewrite_calls_in_expr(expr: &mut TirExpr, ctx: &RewriteCtx<'_>) {
    // Recurse into children first.
    rewrite_call_children(expr, ctx);

    // Then check if THIS expression is a call worth rewriting. The two
    // pre-cm_binding shapes the rewriter routes are: user-effect calls
    // (`Effect::op(...)`) and resource method calls.
    let new_call: Option<TirExpr> = match &expr.kind {
        TirExprKind::Call { func, args, .. } if args.receiver().is_none() => {
            let return_type = expr.type_id;
            let resource_wrapper = func.method_info.as_ref().and_then(|method_info| {
                pick_resource_wrapper(
                    declaring_resource(method_info)?,
                    &method_info.method_name,
                    &static_call_type_args(func),
                    ctx,
                )
            });
            resource_wrapper
                .or_else(|| {
                    let op = func.template.as_ref().and_then(TemplateId::operation)?;
                    ctx.user_to_wrapper.get(&op).cloned()
                })
                .map(|wrapper| {
                    wrapper_call(
                        wrapper,
                        args.to_vec(),
                        return_type,
                        expr.span,
                        ctx.entry_source,
                    )
                })
        }
        TirExprKind::Call { func, args, .. } if let (Some(receiver), args) = args.split() => {
            let receiver = &receiver.expr;
            // `extends` can declare the method above the receiver's resource,
            // never on a generic one, so the receiver's type args are its.
            if let Some(method_info) = &func.method_info
                && let Some(resource) = declaring_resource(method_info)
                && let Some(type_args) = {
                    // Scoped: the body re-borrows `type_table` mutably.
                    let tt = ctx.type_table.borrow();
                    resource_type_args(receiver.type_id, &tt)
                }
            {
                let return_type = expr.type_id;
                // The receiver keeps its shape: `&r` for a `&self` operation,
                // and `r` itself for one taking `self`, whose wrapper takes the
                // end by value (WEP: Affine Types).
                let mut all_args: Vec<CallArg> = Vec::with_capacity(args.len() + 1);
                all_args.push(CallArg::new(receiver.clone(), false));
                all_args.extend(args.iter().cloned());
                pick_resource_wrapper(resource, &method_info.method_name, &type_args, ctx).map(
                    |wrapper| {
                        wrapper_call(wrapper, all_args, return_type, expr.span, ctx.entry_source)
                    },
                )
            } else {
                None
            }
        }
        _ => None,
    };

    if let Some(new) = new_call {
        expr.rewrite(new);
    }
}

/// Build a `Call` to the dispatch wrapper in the entry module.
fn wrapper_call(
    wrapper_name: String,
    args: Vec<CallArg>,
    return_type: TypeId,
    span: Span,
    entry_source: &ModuleSource,
) -> TirExpr {
    TirExpr::new(
        TirExprKind::Call {
            func: Box::new(FunctionRef {
                module_source: entry_source.clone(),
                name: wrapper_name,
                template: None,
                monomorph_info: None,
                method_info: None,
            }),
            type_args: Vec::new(),
            args: CallArgs::free(args),
        },
        return_type,
        span,
    )
}

fn rewrite_call_children(expr: &mut TirExpr, ctx: &RewriteCtx<'_>) {
    match &mut expr.kind {
        TirExprKind::Block(block) | TirExprKind::LabeledBlock { block, .. } => {
            rewrite_calls_in_block(block, ctx);
        }
        TirExprKind::If {
            condition,
            then_branch,
            else_branch,
        } => {
            rewrite_calls_in_expr(condition, ctx);
            rewrite_calls_in_block(then_branch, ctx);
            if let Some(eb) = else_branch {
                rewrite_calls_in_block(eb, ctx);
            }
        }
        TirExprKind::Match { expr, arms } => {
            rewrite_calls_in_expr(expr, ctx);
            for arm in arms {
                if let Some(g) = &mut arm.guard {
                    rewrite_calls_in_expr(g, ctx);
                }
                rewrite_calls_in_expr(&mut arm.body, ctx);
            }
        }
        TirExprKind::Call { args, .. } => {
            for arg in args {
                rewrite_calls_in_expr(&mut arg.expr, ctx);
            }
        }
        TirExprKind::IndirectCall { callee, args } => {
            rewrite_calls_in_expr(callee, ctx);
            for arg in args {
                rewrite_calls_in_expr(arg, ctx);
            }
        }
        TirExprKind::CmRawCall { args, .. } => {
            for arg in args {
                rewrite_calls_in_expr(arg, ctx);
            }
        }
        TirExprKind::Binary { left, right, .. } => {
            rewrite_calls_in_expr(left, ctx);
            rewrite_calls_in_expr(right, ctx);
        }
        TirExprKind::ListViewOf { .. } => {
            unreachable!("synthesis::list_view expands every conversion before dispatch")
        }
        TirExprKind::Unary { expr, .. }
        | TirExprKind::Widen { value: expr }
        | TirExprKind::Convert { expr, .. }
        | TirExprKind::Reinterpret { expr }
        | TirExprKind::Move { expr }
        | TirExprKind::FieldAccess { expr, .. }
        | TirExprKind::TupleSpread { expr }
        | TirExprKind::TupleZip { expr }
        | TirExprKind::TupleLen { expr }
        | TirExprKind::TypePackExpansion {
            call_expr: expr, ..
        }
        | TirExprKind::VariantTag { expr }
        | TirExprKind::VariantTest { expr, .. }
        | TirExprKind::VariantPayload { expr, .. } => {
            rewrite_calls_in_expr(expr, ctx);
        }
        TirExprKind::VariadicTupleComprehension {
            iterable,
            destructure,
            body,
            ..
        } => {
            rewrite_calls_in_expr(iterable, ctx);
            for stmt in destructure {
                rewrite_calls_in_stmt(stmt, ctx);
            }
            rewrite_calls_in_expr(body, ctx);
        }
        TirExprKind::Assign { target, value } => {
            rewrite_calls_in_expr(target, ctx);
            rewrite_calls_in_expr(value, ctx);
        }
        TirExprKind::GlobalVarSet { value, .. } => {
            rewrite_calls_in_expr(value, ctx);
        }
        TirExprKind::Index { expr, index } => {
            rewrite_calls_in_expr(expr, ctx);
            rewrite_calls_in_expr(index, ctx);
        }
        TirExprKind::StructLiteral { fields, .. } => {
            for field in fields {
                rewrite_calls_in_expr(&mut field.value, ctx);
            }
        }
        TirExprKind::TupleLiteral { elements } | TirExprKind::ArrayLiteral { elements } => {
            for elem in elements {
                rewrite_calls_in_expr(elem, ctx);
            }
        }
        TirExprKind::Closure { body, .. } => {
            rewrite_calls_in_expr(body, ctx);
        }
        TirExprKind::VariantConstruct { payload, .. } => {
            if let Some(p) = payload {
                rewrite_calls_in_expr(p, ctx);
            }
        }
        TirExprKind::WithHandler { bindings, body, .. } => {
            for binding in bindings {
                rewrite_calls_in_expr(&mut binding.handler, ctx);
            }
            rewrite_calls_in_block(body, ctx);
        }
        TirExprKind::IntLiteral { .. }
        | TirExprKind::FloatLiteral { .. }
        | TirExprKind::BoolLiteral(_)
        | TirExprKind::CharLiteral(_)
        | TirExprKind::StringLiteral(_)
        | TirExprKind::BytesLiteral(_)
        | TirExprKind::Null
        | TirExprKind::Unit
        | TirExprKind::Local { .. }
        | TirExprKind::FuncRef { .. }
        | TirExprKind::GlobalVarGet { .. }
        | TirExprKind::Capture { .. }
        | TirExprKind::EnumConstruct { .. } => {}
    }
}

/// Synthesise the dispatch infrastructure, rewrite call sites to route through
/// it, and desugar `WithHandler` into it, before `cm_binding::generate_adapters`.
/// That ordering catches resource calls at their pre-adapter `cm_name`-tagged
/// shape and lets the wrapper fallbacks emit that same shape.
pub fn synthesize_pre_cm_binding(mut project: Package) -> Result<Package, String> {
    let effect_index = build_effect_index(&project);
    let impl_index = build_handler_impl_index(&project, &effect_index);
    let mut active_effects = identify_active_effects(&project, &impl_index);
    active_effects.extend(identify_uncovered_effects(
        &project,
        &effect_index,
        &active_effects,
    ));

    if active_effects.is_empty() {
        return Ok(project);
    }

    // Effects an exported function declares `with E` are open at the boundary
    // (the union of exports' required effects); one handled by every export is
    // not. An open effect's dispatch wrapper routes its no-handler fallback to
    // the CM import instead of trapping — so a default-installing export and a
    // sibling that leaves the effect open can coexist.
    let open_effects = open_boundary_effects(&project);

    let plans = synthesize_dispatch_infrastructure(
        &mut project,
        &effect_index,
        &active_effects,
        &open_effects,
    );
    rewrite_call_sites_to_wrappers(&mut project, &plans);
    lower_with_handler_dispatch_in_modules(&mut project, &plans, &impl_index);
    Ok(project)
}

/// Effects declared in the `with` clause of any exported function — the
/// effects left open at the library boundary.
fn open_boundary_effects(project: &Package) -> IndexSet<DeclaredHead> {
    let mut out: IndexSet<DeclaredHead> = IndexSet::default();
    for module in project.tir_modules.values() {
        for func_rc in &module.functions {
            let func = func_rc.borrow();
            if func.is_export {
                // A generic `Param` effect has no declaration and never keys a
                // monomorphized wrapper.
                out.extend(func.effects.iter().filter_map(|e| match e {
                    EffectRef::Concrete(head) => Some(head.clone()),
                    _ => None,
                }));
            }
        }
    }
    out
}

/// Synthesise one dispatch struct + global + per-op wrapper triple per entry in
/// `active_instantiations`, substituting the template operations from
/// `effect_index` with that instantiation's type args, and return the
/// [`DispatchPlan`] map the later passes consume. `(R, [u8])` and `(R, [i32])`
/// thus get separate infrastructure, as WIR's canonical closure types demand.
fn synthesize_dispatch_infrastructure(
    project: &mut Package,
    effect_index: &IndexMap<EffectKey, EffectMeta>,
    active_instantiations: &IndexSet<InstantiationKey>,
    open_effects: &IndexSet<DeclaredHead>,
) -> IndexMap<InstantiationKey, DispatchPlan> {
    let entry_source = project.entry_module_source.clone();
    // Pre-substitute every active instantiation's operations against the
    // declaration's template. This is done before any dispatch-struct
    // synthesis so that `synthesize_dispatch_struct` sees concrete types
    // when interning the per-op closure function types.
    let entry_module = project
        .tir_modules
        .get(&entry_source)
        .expect("entry module must exist");
    let type_table_rc = entry_module.type_table.clone();
    let mut substituted_metas: IndexMap<InstantiationKey, EffectMeta> = IndexMap::default();
    for key in active_instantiations {
        let template = effect_index
            .get(&key.effect)
            .expect("active instantiation must have a declaration template in the effect index");
        let operations = substitute_operations(
            &template.operations,
            key.effect.def(),
            &key.type_args,
            &mut type_table_rc.borrow_mut(),
        );
        substituted_metas.insert(
            key.clone(),
            EffectMeta {
                operations,
                is_resource: template.is_resource,
            },
        );
    }

    let mut plans: IndexMap<InstantiationKey, DispatchPlan> = IndexMap::default();
    for (key, meta) in &substituted_metas {
        let plan = synthesize_dispatch_struct(project, &entry_source, key, meta);
        plans.insert(key.clone(), plan);
    }
    for plan in plans.values() {
        synthesize_dispatch_global(project, &entry_source, plan);
    }
    for (key, plan) in &mut plans {
        let meta = substituted_metas
            .get(key)
            .expect("substituted meta must exist for every active instantiation");
        synthesize_dispatch_wrappers(project, &entry_source, key, meta, plan, open_effects);
    }
    plans
}

/// An `impl <Effect> for <Type>` block, by its declaration: the one a binding
/// names, a blanket's included.
type HandlerImplKey = DefId;

#[derive(Debug, Clone)]
struct HandlerImplInfo {
    /// The instantiation the block implements. Its trait-side type args keep
    /// `impl Stream<u8> for MockCM` and `impl Stream<i32> for MockCM` apart,
    /// so each gets its own dispatch infrastructure.
    instantiation: InstantiationKey,
    /// Whether `instantiation` mentions the block's own parameter, which no
    /// dispatch infrastructure can be built for.
    names_open_instantiation: bool,
    /// Module that owns the impl block — used to build the
    /// `FunctionRef::module_source` of the generated call.
    impl_module: ModuleSource,
    /// Whether the block is a blanket over its own parameter.
    is_blanket: bool,
    /// Per-operation call target, keyed by operation name.
    methods: IndexMap<String, HandlerMethodTarget>,
    /// The block's `..trap` / `..forward`, deciding what an operation absent
    /// from `methods` does. `None` behaves as `..trap`: a block that lists
    /// every operation never reaches the stub either way.
    rest: Option<RestClause>,
}

/// The TIR function a synthesised dispatch call must target for
/// one effect operation: the impl method's mangled name and its
/// `method_info`, exactly as reify registered them. Reusing them verbatim
/// (rather than reconstructing the name from strings) keeps the
/// synthesised call byte-identical to a user-written method call, so the
/// monomorphizer's template lookup handles generic impls the same way.
#[derive(Debug, Clone)]
struct HandlerMethodTarget {
    mangled_name: String,
    method_info: LocalMethodName,
    template: Option<TemplateId>,
    takes_self: bool,
    takes_mut_self: bool,
}

/// Every `impl` block of an effect or resource in `effect_index`, with the
/// methods emitted into it.
fn build_handler_impl_index(
    project: &Package,
    effect_index: &IndexMap<EffectKey, EffectMeta>,
) -> IndexMap<HandlerImplKey, HandlerImplInfo> {
    let mut out: IndexMap<HandlerImplKey, HandlerImplInfo> = IndexMap::default();
    // Every block, a method-less one ending in a rest clause included.
    for (module_source, module) in &project.tir_modules {
        for tir_impl in &module.impls {
            let Some(effect) = &tir_impl.trait_canonical else {
                continue;
            };
            if !effect_index.contains_key(effect) {
                continue;
            }
            let type_table = module.type_table.borrow();
            out.insert(
                tir_impl.def,
                HandlerImplInfo {
                    instantiation: InstantiationKey {
                        effect: effect.clone(),
                        type_args: tir_impl.trait_type_args.clone(),
                    },
                    names_open_instantiation: tir_impl
                        .trait_type_args
                        .iter()
                        .any(|&arg| type_table.contains_type_param(arg)),
                    impl_module: module_source.clone(),
                    is_blanket: tir_impl.is_blanket,
                    methods: IndexMap::default(),
                    rest: tir_impl.rest,
                },
            );
        }
    }
    for module in project.tir_modules.values() {
        for func_rc in &module.functions {
            let func = func_rc.borrow();
            let (Some(block), Some(method_info)) = (func.impl_origin, &func.method_info) else {
                continue;
            };
            let Some(entry) = out.get_mut(&block) else {
                continue;
            };
            let takes_mut_self = func.params.first().is_some_and(|p| {
                p.is_self()
                    && matches!(
                        module.type_table.borrow().get(p.type_id),
                        ResolvedType::MutRef(_)
                    )
            });
            entry.methods.insert(
                method_info.method_name.clone(),
                HandlerMethodTarget {
                    mangled_name: func.name.clone(),
                    method_info: method_info.clone(),
                    template: func.template_id(),
                    takes_self: func.takes_self(),
                    takes_mut_self,
                },
            );
        }
    }
    out
}

/// Strip a single leading `&` / `&mut` layer to find the underlying
/// struct type that an `impl Effect for T` block targets.
fn deref_type(tt: &TypeTable, type_id: TypeId) -> TypeId {
    match tt.get(type_id) {
        ResolvedType::Ref(inner) | ResolvedType::MutRef(inner) => *inner,
        _ => type_id,
    }
}
