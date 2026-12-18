//! Function body translation — converts TIR expressions and statements to WIR instructions.
//!
//! This is the core of the `tir_to_wir` phase, translating each TIR function body
//! into a sequence of WIR instructions.

use crate::ModuleSource;
use crate::compiler_item::SeqField;
use crate::hashmap::{IndexMap, IndexSet};
use crate::name::{
    global_name, indexed_local_name, minted_name, minted_what, positional_param_name,
    serial_suffixed,
};
use crate::nir::{CallParamSource, FuncId, NirBinaryOp, NirFunction, NirParam, NirUnaryOp};
use crate::optimize::pass_dump;
use crate::primitive::PrimitiveType;
use crate::tir::{ResolvedType, TypeId};
use crate::type_table::TypeTable;
use crate::wir::{WirFieldIdx, WirFunction, WirInstr, WirName, WirType, WirTypeDef, WirTypeId};

use super::context::{SplitParam, WirContext};
use super::primitive_ops::Narrowing;
use super::types::ResourceField;
use crate::canonical::CanonicalIntrinsic;
use crate::name::{
    BACKED_HANDLE_VALUE_FIELD, CELL_FIELD, MangledName, closure_call_wrapper_name,
    closure_inspect_wrapper_name, multi_value_split_local,
};
use crate::nir_arena::{
    ArenaStructField, BlockId, Body, ExprId, ExprKind, NodeRef, Operand, StmtId, StmtKind,
};
use crate::nir_value_graph::{ValueId, ValueKind};
use crate::optimize::arena_query::{MarkerBuiltins, RareRuns};
use crate::optimize::multi_value_return::{block_tail, block_tail_call, split_exits};
use crate::optimize::sroa_variant_return::settled_locals;
use crate::rarity::{Mark, Rarity};
use crate::token::Span;
use crate::wir::{
    CmImportViolation, TraitBoundViolation, WirAbstractHeapType, WirFuncId, WirLocalId, WirLocals,
    WirMeta,
};
use crate::wir_build::context::{CANONICAL_INSPECT_SLOT, CLOSURE_ENV_FIELD, ClosureWrapperFuncs};
use crate::{nir, tir};

pub(super) fn ref_binding_needs_boxing(binding_wir: &WirType, source_wir: &WirType) -> bool {
    match (binding_wir, source_wir) {
        (WirType::Ref { type_id: bt, .. }, WirType::Ref { type_id: st, .. }) => bt != st,
        // A scalar, or a function value whose type has no closure struct and
        // so is an abstract `structref`, is bound over by its cell.
        (WirType::Ref { .. }, _) => true,
        _ => false,
    }
}

pub(super) fn local_get(local: WirLocalId, ty: &WirType) -> WirInstr {
    WirInstr::LocalGet {
        local,
        result_ty: ty.clone(),
    }
}

pub(super) fn local_set(local: WirLocalId, value: WirInstr) -> WirInstr {
    WirInstr::LocalSet {
        local,
        value: Box::new(value),
    }
}

/// Whether `instr` already diverges, so the `unreachable` that would mark its
/// position dead is redundant: the validator's stack is polymorphic after a
/// terminator.
fn ends_diverged(instr: &WirInstr) -> bool {
    instr.ends_with_terminator() && pass_dump::decides("wir_build/elide_terminator_unreachable")
}

/// A read of each of the locals, in order.
fn local_reads(locals: &[(WirLocalId, WirType)]) -> Vec<WirInstr> {
    locals
        .iter()
        .map(|(local, ty)| local_get(*local, ty))
        .collect()
}

/// Recursively collect variable names from Let statements.
///
/// These names are gathered eagerly from the statement tree and preferred
/// when present; any missing entries are then backfilled from
/// `tir_func.locals[idx].name` (for example, slots created in expression
/// contexts the walker doesn't recurse into, or by optimizer passes that
/// allocate locals without emitting a `Let`).
fn collect_let_names(body: &Body, names: &mut IndexMap<u32, String>, block: BlockId) {
    for &sid in &body.blocks[block].stmts {
        match &body.stmts[sid].kind {
            StmtKind::Let {
                name, local_index, ..
            } => {
                names.insert(*local_index, name.clone());
            }
            StmtKind::Loop { body: b } => {
                collect_let_names(body, names, *b);
            }
            StmtKind::If {
                then_block,
                else_block,
                ..
            } => {
                collect_let_names(body, names, *then_block);
                if let Some(eb) = else_block {
                    collect_let_names(body, names, *eb);
                }
            }
            StmtKind::LabeledBlock { block: b, .. } => {
                collect_let_names(body, names, *b);
            }
            _ => {}
        }
    }
}

/// One Wasm parameter of a function: what it carries of the TIR parameter
/// `tir_param` (the whole of it, or `field` where it is split), and its WIR
/// name and type.
pub(super) struct ParamSlot {
    pub(super) tir_param: usize,
    pub(super) field: Option<String>,
    pub(super) name: String,
    pub(super) ty: WirType,
}

/// `tir_func`'s Wasm parameters, in signature order: one per parameter, or
/// one per field of a `ParamAbi::MultiValue` one, so its body needs no entry
/// code at all. A unit parameter has no Wasm representation and takes none.
pub(super) fn param_slots(
    ctx: &WirContext<'_>,
    tir_func: &NirFunction,
    type_table: &TypeTable,
) -> Vec<ParamSlot> {
    let names = resolve_param_names(&tir_func.params);
    let mut out = Vec::new();
    for (tir_param, p) in tir_func.params.iter().enumerate() {
        let name = &names[&p.local_index];
        if let nir::ParamAbi::MultiValue {
            field_types,
            field_names,
            ..
        } = &p.param_abi
        {
            for (field_name, &field_type) in field_names.iter().zip(field_types) {
                let ty = ctx.type_id_to_wir_type(type_table, field_type);
                assert!(
                    !matches!(ty, WirType::Unit),
                    "[WIR] a unit field took a multi-value parameter slot in \
                     `{}`: `optimize::multi_value_param` declines one, and a \
                     slot the call site never fills is an arity mismatch",
                    tir_func.name
                );
                out.push(ParamSlot {
                    tir_param,
                    field: Some(field_name.clone()),
                    name: multi_value_split_local(name, field_name),
                    ty,
                });
            }
            continue;
        }
        let ty = ctx.type_id_to_wir_type(type_table, p.type_id);
        if matches!(ty, WirType::Unit) {
            continue;
        }
        out.push(ParamSlot {
            tir_param,
            field: None,
            name: name.clone(),
            ty,
        });
    }
    out
}

/// The WIR name of every parameter, keyed by local index. The Wasm signature
/// and the body read this one answer, so a slot has one name on both sides.
pub(super) fn resolve_param_names(params: &[NirParam]) -> IndexMap<u32, String> {
    let mut per_name: IndexMap<&str, u32> = IndexMap::default();
    for p in params {
        *per_name.entry(p.name.as_str()).or_default() += 1;
    }

    let mut out = IndexMap::default();
    let mut used: IndexSet<String> = IndexSet::default();
    for p in params {
        let needs_suffix = per_name.get(p.name.as_str()).copied().unwrap_or(0) > 1;
        out.insert(
            p.local_index,
            free_name(&p.name, p.local_index, needs_suffix, &mut used),
        );
    }
    out
}

/// What declaring a WIR local for TIR local `index` of type `ty` requires. A
/// local split into one local per field has no whole local, nor has a
/// parameter reaching here (its ABI split it, or it is a unit), so a whole read
/// or write of either is a lowering bug; and a unit has no Wasm local at all.
fn assert_declares_a_local(index: u32, param_count: usize, split: bool, ty: &WirType) {
    assert!(
        index as usize >= param_count,
        "[WIR] parameter {index} has no local of its own: its ABI split it or it is a unit"
    );
    assert!(
        !split,
        "[WIR] local {index} is split into its fields, so it has no whole local"
    );
    assert!(
        !matches!(ty, WirType::Unit),
        "[WIR] local {index} is a unit, which has no Wasm local"
    );
}

/// Pre-compute the WIR-side name for every TIR local index, once, so
/// [`FunctionTranslator::local_name`] is an O(1) lookup rather than a scan of
/// `params` and `local_names` per reference. Parameters come from
/// [`resolve_param_names`]; a non-param local shadowing a param or let takes the
/// suffix alone, leaving the shadowed name untouched.
fn resolve_local_names(raw: &IndexMap<u32, String>, params: &[NirParam]) -> IndexMap<u32, String> {
    let mut out = resolve_param_names(params);
    let mut used: IndexSet<String> = out.values().cloned().collect();

    let mut total_per_name: IndexMap<&str, u32> = IndexMap::default();
    for name in raw.values() {
        *total_per_name.entry(name.as_str()).or_default() += 1;
    }

    for (idx, name) in raw {
        if out.contains_key(idx) {
            continue;
        }
        let needs_suffix = total_per_name.get(name.as_str()).copied().unwrap_or(0) > 1;
        out.insert(*idx, free_name(name, *idx, needs_suffix, &mut used));
    }
    out
}

/// `name`, suffixed with `_{idx}` until nothing else has taken it. One suffix
/// is not enough: `e` at index 2 gives `e_2`, which another local may spell.
fn free_name(name: &str, idx: u32, needs_suffix: bool, used: &mut IndexSet<String>) -> String {
    let mut out = if needs_suffix {
        serial_suffixed(name, idx)
    } else {
        name.to_string()
    };
    while !used.insert(out.clone()) {
        out = serial_suffixed(&out, idx);
    }
    out
}

/// Register one wrapper per `CanonicalClosure_K` vtable slot for each reachable
/// functor — `$closure_wrapper_N` forwarding to `$call`, plus
/// `$closure_inspect_wrapper_N` / `_alt_` forwarding to the per-functor
/// `^Inspect` impls — each refcasting its args first. Must run before
/// `translate_function_bodies`, which resolves `ClosureToCanonical` against it.
pub fn register_closure_wrappers(ctx: &mut WirContext<'_>) {
    // Snapshot the functor list so we can mutate ctx inside the loop.
    let functors: Vec<nir::ClosureFunctor> = ctx.package.closure_functors.clone();

    for functor in &functors {
        let module_source = &functor.module_source;
        let functor_key = (module_source.clone(), functor.id);
        if ctx.closure_wrapper_funcs.contains_key(&functor_key) {
            continue;
        }

        // Look up the $call func_id, scoped to the correct module.
        // If $call was removed by DCE (closure never used), skip this functor entirely.
        // This check must come before type lookups since DCE may have removed the
        // functor's types from the TypeTable.
        let functor_name = &functor.struct_name;
        let Some(call_func_id) = live_wir_func(ctx, &functor.call_method) else {
            continue;
        };

        // The wrapper's external signature is governed by the *canonical*
        // closure signature — the param / return types of the user-written
        // closure literal — not by the live `call_method.params`, which
        // TIR DAE may have shrunk. Decoupling here is what lets DAE drop
        // an unused `self` (no captures) or unused user args from `$call`
        // without desynchronising the function-table slot type from the
        // typed-fn callers that dispatch through it.
        let user_param_count = functor.canonical_user_params.len();
        let type_table = &*ctx.package.type_table.borrow();
        // Unit params are erased from the canonical signature and the wrapper
        // (matching the function-signature convention and every other
        // canonical-key site); `canonical_to_wrapper` maps each canonical
        // param position to its surviving wrapper slot.
        let mut user_params: Vec<WirType> = Vec::with_capacity(user_param_count);
        let mut canonical_to_wrapper: Vec<Option<usize>> = Vec::with_capacity(user_param_count);
        for (_, ty) in &functor.canonical_user_params {
            let wir_type = ctx.type_id_to_wir_type(type_table, *ty);
            if matches!(wir_type, WirType::Unit) {
                canonical_to_wrapper.push(None);
            } else {
                canonical_to_wrapper.push(Some(user_params.len()));
                user_params.push(wir_type);
            }
        }
        let result_wirs = ctx.result_wir_types(type_table, functor.canonical_return);

        // Decide vtable schema for this functor by looking the canonical
        // return type up in the inspectable gate computed at WirContext
        // start. Non-inspectable signatures get the slim `{ env, func }`
        // schema and skip inspect wrapper registration entirely.
        let return_type = functor.canonical_return;
        let is_inspectable = ctx
            .inspectable_fn_dispatch
            .contains(&(user_param_count, return_type));

        // Get canonical func type, threading the gate so the schema
        // matches what `translate_closure_to_canonical` will emit.
        let user_params_clone = user_params.clone();
        let (call_fn_type_id, _) = ctx.get_or_create_canonical_closure_type(
            user_params,
            result_wirs.clone(),
            is_inspectable,
        );

        // Get functor struct type ID
        let type_table = &*ctx.package.type_table.borrow();
        let functor_wir_type = ctx.type_id_to_wir_type(type_table, functor.ref_type_id);
        let WirType::Ref {
            type_id: functor_struct_type_id,
            ..
        } = &functor_wir_type
        else {
            panic!(
                "[WIR] closure functor `{functor_name}` has no registered struct type (got {functor_wir_type:?})"
            );
        };
        let functor_struct_type_id = functor_struct_type_id.clone();

        // Which wrapper local to forward into the inner `$call` per surviving
        // param, so DAE can freely shrink `$call.params` without breaking the
        // wrapper.
        let call_id = functor
            .call_method
            .borrow()
            .id
            .expect("a functor method is stamped with an id");
        let live_param_sources: Vec<(CallWrapperArg, Option<SplitFields>)> = functor
            .call_param_sources()
            .into_iter()
            .enumerate()
            .filter_map(|(at, source)| {
                let arg = match source {
                    CallParamSource::Env => Some(CallWrapperArg::TypedEnv),
                    // A unit-typed param is erased from both the wrapper and
                    // `$call`'s own WIR signature, so nothing is forwarded.
                    CallParamSource::User(idx) => {
                        canonical_to_wrapper[idx].map(CallWrapperArg::UserParam)
                    }
                }?;
                Some((arg, split_param_fields(ctx, type_table, call_id, at)))
            })
            .collect();

        // Register the call wrapper.
        let global_id = ctx.closure_wrapper_funcs.len();
        let call_wrapper_id = register_call_wrapper(
            ctx,
            module_source,
            global_id,
            call_fn_type_id,
            functor_struct_type_id.clone(),
            functor_wir_type.clone(),
            user_params_clone,
            !result_wirs.is_empty(),
            call_func_id,
            &live_param_sources,
        );

        // Register the inspect wrapper only when the functor's signature is
        // inspectable. It forwards to the per-functor `$Closure_N^Inspect`
        // impl synthesised in lower (Phase 2). When DCE pruned that impl or
        // the `Formatter` struct isn't registered, the wrapper body falls back
        // to `Unreachable` — the slot stays populated so the canonical struct
        // schema is consistent.
        let inspect_wrapper_id = if is_inspectable {
            let callback_fn_type_id = ctx.get_or_create_canonical_callback_fn_type();
            Some(register_inspect_wrapper(
                ctx,
                functor,
                global_id,
                callback_fn_type_id,
                functor_struct_type_id,
            ))
        } else {
            None
        };

        ctx.closure_wrapper_funcs.insert(
            functor_key,
            ClosureWrapperFuncs {
                call: call_wrapper_id,
                inspect: inspect_wrapper_id,
            },
        );
    }
}

/// The fields a parameter taking the multi-value ABI is passed, and the WIR
/// type of each.
type SplitFields = Vec<(String, WirType)>;

/// The fields `func`'s parameter `param` takes, where it takes the
/// multi-value ABI.
fn split_param_fields(
    ctx: &WirContext<'_>,
    type_table: &TypeTable,
    func: FuncId,
    param: usize,
) -> Option<SplitFields> {
    let split = ctx.multi_value_param_funcs.get(&func)?.get(&param)?;
    Some(
        split
            .fields
            .iter()
            .map(|(name, ty)| (name.clone(), ctx.type_id_to_wir_type(type_table, *ty)))
            .collect(),
    )
}

/// What a wrapper hands a parameter for `local` of type `ty`: its value, or
/// the fields `split` names, read off it.
fn forwarded(
    ctx: &WirContext<'_>,
    local: WirLocalId,
    ty: WirType,
    split: Option<&[(String, WirType)]>,
) -> Vec<WirInstr> {
    let value = local_get(local, &ty);
    let Some(fields) = split else {
        return vec![value];
    };
    let WirType::Ref { type_id, .. } = ty else {
        unreachable!("a split parameter holds a struct or a reference to one");
    };
    let st = ctx.struct_def(&type_id);
    fields
        .iter()
        .map(|(field_name, result_ty)| WirInstr::StructGet {
            type_id: type_id.clone(),
            field: st.field_index(field_name),
            expr: Box::new(value.clone()),
            result_ty: result_ty.clone(),
        })
        .collect()
}

/// Declare `name` as a non-null `type_id` reference and set it to `from`,
/// of type `from_ty`, cast down to that type.
fn cast_into_local(
    locals: &mut WirLocals,
    name: &str,
    type_id: &WirTypeId,
    from: WirLocalId,
    from_ty: &WirType,
) -> (WirLocalId, WirInstr) {
    let local = locals.add(
        name,
        WirType::Ref {
            type_id: type_id.clone(),
            nullable: false,
        },
    );
    let set = WirInstr::LocalSet {
        local,
        value: Box::new(WirInstr::RefCast {
            type_id: type_id.clone(),
            nullable: false,
            expr: Box::new(local_get(from, from_ty)),
        }),
    };
    (local, set)
}

/// Source of an argument the wrapper forwards into the inner `$call`.
/// One entry per surviving `call_method.params` slot.
#[derive(Debug, Clone, Copy)]
enum CallWrapperArg {
    /// The refcast `$typed_env` local — corresponds to `$call`'s `self`.
    TypedEnv,
    /// The wrapper's `$pN` user-param local at the given canonical index.
    UserParam(usize),
}

/// Build a call wrapper: refcast `env` to `&$Closure_N` (only when the
/// surviving `$call` still expects `self`), then `call $Closure_N::$call`
/// with the surviving args, each split where its parameter takes the
/// multi-value ABI. The wrapper's external signature stays
/// `(env, canonical_user_params...) -> canonical_return` regardless of
/// which `$call` params have been DAE'd.
fn register_call_wrapper(
    ctx: &mut WirContext<'_>,
    module_source: &ModuleSource,
    global_id: usize,
    fn_type_id: WirTypeId,
    functor_struct_type_id: WirTypeId,
    functor_wir_type: WirType,
    user_params: Vec<WirType>,
    has_result: bool,
    call_func_id: WirFuncId,
    live_param_sources: &[(CallWrapperArg, Option<SplitFields>)],
) -> WirFuncId {
    let abstract_struct_nullable = WirType::AbstractRef {
        heap_type: WirAbstractHeapType::Struct,
        nullable: true,
    };
    let mut locals = WirLocals::with_params(
        std::iter::once(("$env".to_string(), abstract_struct_nullable.clone())).chain(
            user_params
                .iter()
                .enumerate()
                .map(|(i, ty)| (positional_param_name(i), ty.clone())),
        ),
    );
    let env = WirLocals::param_id(0);

    let mut body = Vec::new();
    let typed_env = live_param_sources
        .iter()
        .any(|(s, _)| matches!(s, CallWrapperArg::TypedEnv))
        .then(|| {
            let (typed_env, set) = cast_into_local(
                &mut locals,
                "$typed_env",
                &functor_struct_type_id,
                env,
                &abstract_struct_nullable,
            );
            body.push(set);
            typed_env
        });

    let call_args: Vec<WirInstr> = live_param_sources
        .iter()
        .flat_map(|(src, split)| {
            let (local, ty) = match src {
                CallWrapperArg::TypedEnv => (
                    typed_env.expect("found with `TypedEnv`"),
                    functor_wir_type.clone(),
                ),
                CallWrapperArg::UserParam(idx) => {
                    (WirLocals::param_id(idx + 1), user_params[*idx].clone())
                }
            };
            forwarded(ctx, local, ty, split.as_deref())
        })
        .collect();

    let call_instr = WirInstr::Call {
        func_id: call_func_id,
        args: call_args,
    };
    if has_result {
        body.push(WirInstr::Return {
            value: Some(Box::new(call_instr)),
        });
    } else {
        body.push(call_instr);
    }

    let func = WirFunction {
        name: WirName {
            fq: closure_call_wrapper_name(module_source, global_id),
        },
        type_id: fn_type_id,
        body,
        meta: WirMeta {
            module_source: Some(module_source.clone()),
            ..WirMeta::default()
        },
        generic_origin: None,
        effects: Vec::new(),
        retains: Vec::new(),
        compiler_item: None,
        export_name: None,
        locals,
    };

    ctx.register_function(func, None)
}

/// The WIR function `method` became, or `None` where DCE removed it. Found by
/// identity: `dae` renames what it reshapes.
fn live_wir_func(ctx: &WirContext<'_>, method: &nir::FuncRef) -> Option<WirFuncId> {
    let method = method.borrow();
    if method.is_dead {
        return None;
    }
    let id = method.id.expect("a functor method is stamped with an id");
    ctx.funcid_map.get(&id).cloned()
}

/// Build the inspect wrapper for a functor. Its external
/// signature is fixed at `(env, formatter)` by the canonical callback type, so
/// the function-table slot stays stable across DAE shrinkage on the impl: only
/// surviving params are forwarded. A DCE'd impl leaves an `Unreachable` body,
/// keeping the slot populated so the canonical schema holds.
fn register_inspect_wrapper(
    ctx: &mut WirContext<'_>,
    functor: &nir::ClosureFunctor,
    global_id: usize,
    callback_fn_type_id: WirTypeId,
    functor_struct_type_id: WirTypeId,
) -> WirFuncId {
    let module_source = &functor.module_source;
    let abstract_struct_nullable = WirType::AbstractRef {
        heap_type: WirAbstractHeapType::Struct,
        nullable: true,
    };
    let mut locals = WirLocals::with_params([
        ("$env".to_string(), abstract_struct_nullable.clone()),
        ("$formatter".to_string(), abstract_struct_nullable.clone()),
    ]);
    let (env, formatter_param) = (WirLocals::param_id(0), WirLocals::param_id(1));

    let target_func_id = live_wir_func(ctx, &functor.inspect_method);
    let impl_name = functor.inspect_method.borrow().name.clone();

    // A DCE'd per-functor impl leaves no target: the vtable slot still has to
    // exist so every `CanonicalClosure_K` keeps one schema, and nothing can
    // reach the wrapper, so its body traps.
    let body = match target_func_id {
        None => vec![WirInstr::Unreachable],
        Some(func_id) => {
            // Its current params, after DAE: only the surviving slots forward.
            let impl_params: Vec<(String, TypeId)> = functor
                .inspect_method
                .borrow()
                .params
                .iter()
                .map(|p| (p.name.clone(), p.type_id))
                .collect();
            let needs_typed_env = impl_params.iter().any(|(n, _)| n == "self");
            // The `&mut Formatter` the impl takes, which the abstract
            // `(ref null struct)` argument is cast to.
            let formatter = impl_params.iter().find(|(n, _)| n == "f").map(|&(_, ty)| {
                match ctx.type_id_to_wir_type(&ctx.package.type_table.borrow(), ty) {
                    WirType::Ref { type_id, .. } => type_id,
                    other => unreachable!("a `Formatter` is a struct, not {other:?}"),
                }
            });

            let mut body = Vec::new();
            let mut cast = |name: &str, type_id: &WirTypeId, from: WirLocalId| {
                let (local, set) =
                    cast_into_local(&mut locals, name, type_id, from, &abstract_struct_nullable);
                body.push(set);
                local
            };
            let typed_env =
                needs_typed_env.then(|| cast("$typed_env", &functor_struct_type_id, env));
            let typed_formatter = formatter
                .as_ref()
                .map(|formatter_tid| cast("$typed_formatter", formatter_tid, formatter_param));

            let impl_id = functor
                .inspect_method
                .borrow()
                .id
                .expect("a functor method is stamped with an id");
            let type_table = &*ctx.package.type_table.borrow();
            let call_args: Vec<WirInstr> = impl_params
                .iter()
                .enumerate()
                .flat_map(|(at, (name, _))| {
                    let (local, type_id) = match name.as_str() {
                        "self" => (
                            typed_env.expect("found with `self`"),
                            functor_struct_type_id.clone(),
                        ),
                        "f" => (
                            typed_formatter.expect("found with `f`"),
                            formatter.clone().expect("found with `f`"),
                        ),
                        other => panic!(
                            "closure {impl_name} param `{other}` is neither self nor \
                             formatter; the canonical layout is `(self, f)`."
                        ),
                    };
                    let ty = WirType::Ref {
                        type_id,
                        nullable: false,
                    };
                    let split = split_param_fields(ctx, type_table, impl_id, at);
                    forwarded(ctx, local, ty, split.as_deref())
                })
                .collect();

            body.push(WirInstr::Call {
                func_id,
                args: call_args,
            });
            body
        }
    };

    let func = WirFunction {
        name: WirName {
            fq: closure_inspect_wrapper_name(module_source, global_id),
        },
        type_id: callback_fn_type_id,
        body,
        meta: WirMeta {
            module_source: Some(module_source.clone()),
            ..WirMeta::default()
        },
        generic_origin: None,
        effects: Vec::new(),
        retains: Vec::new(),
        compiler_item: None,
        export_name: None,
        locals,
    };

    ctx.register_function(func, None)
}

/// Build the WIR body for a `FunctionKind::FnCanonicalDispatch` stub: cast
/// `self` to the shared `$canonical_inspectable_base`, then
/// `call_ref (struct.get base $slot self) (self.env, f)`. Every inspectable
/// `CanonicalClosure_K` subtypes that one base, so a stub reaches any shape
/// cast to it. Without an inspectable canonical struct no closure reaches the
/// stub, so its body traps.
fn build_fn_canonical_dispatch_body(
    ctx: &mut WirContext<'_>,
    locals: &mut WirLocals,
    self_box_type_id: Option<TypeId>,
) -> Vec<WirInstr> {
    assert_eq!(
        locals.param_count(),
        2,
        "[WIR] a dispatch stub takes `(self, f)`"
    );
    let (self_param, formatter_param) = (WirLocals::param_id(0), WirLocals::param_id(1));
    let Some(base_type_id) = ctx.canonical_inspectable_base_type_id.clone() else {
        return vec![WirInstr::Unreachable];
    };
    let callback_fn_type_id = ctx.get_or_create_canonical_callback_fn_type();
    let abstract_struct_nullable = WirType::AbstractRef {
        heap_type: WirAbstractHeapType::Struct,
        nullable: true,
    };
    // A `&fn(...)` self parameter is a cell whose `value` carries the closure
    // ref. Unwrap before refcasting.
    let self_load: WirInstr = if let Some(box_type_id) = self_box_type_id {
        let type_table = ctx.package.type_table.borrow();
        let wir_box_type = ctx.type_id_to_wir_type(&type_table, box_type_id);
        drop(type_table);
        let WirType::Ref {
            type_id: box_wir_type_id,
            ..
        } = wir_box_type
        else {
            unreachable!("[WIR] a cell lowers to a struct ref, not {wir_box_type:?}");
        };
        WirInstr::StructGet {
            field: ctx.struct_def(&box_wir_type_id).field_index(CELL_FIELD),
            type_id: box_wir_type_id.clone(),
            expr: Box::new(local_get(
                self_param,
                &WirType::Ref {
                    type_id: box_wir_type_id,
                    nullable: false,
                },
            )),
            result_ty: abstract_struct_nullable.clone(),
        }
    } else {
        local_get(self_param, &abstract_struct_nullable)
    };

    // Local that holds the refcast `self` so we can read both
    // `env` and the chosen vtable slot off it without re-casting.
    let typed_self_ty = WirType::Ref {
        type_id: base_type_id.clone(),
        nullable: false,
    };
    let typed_self = locals.add("$typed_self", typed_self_ty.clone());
    let base = ctx.struct_def(&base_type_id);
    let inspect_field = base.field_index(CANONICAL_INSPECT_SLOT);
    let env_field = base.field_index(CLOSURE_ENV_FIELD);
    vec![
        WirInstr::LocalSet {
            local: typed_self,
            value: Box::new(WirInstr::RefCast {
                type_id: base_type_id.clone(),
                nullable: false,
                expr: Box::new(self_load),
            }),
        },
        WirInstr::CallRef {
            type_id: callback_fn_type_id.clone(),
            func_ref: Box::new(WirInstr::StructGet {
                type_id: base_type_id.clone(),
                field: inspect_field,
                expr: Box::new(local_get(typed_self, &typed_self_ty)),
                result_ty: WirType::Ref {
                    type_id: callback_fn_type_id,
                    nullable: false,
                },
            }),
            args: vec![
                WirInstr::StructGet {
                    type_id: base_type_id,
                    field: env_field,
                    expr: Box::new(local_get(typed_self, &typed_self_ty)),
                    result_ty: abstract_struct_nullable.clone(),
                },
                local_get(formatter_param, &abstract_struct_nullable),
            ],
        },
    ]
}

/// True when an `if` has no meaningful `else` — either no else block, or one
/// whose only instructions are `nop`s. `if let` / `while let` desugaring lowers
/// to `if <test> { … } else { nop }`, which is semantically the implicit-else
/// (fall-through) shape, so guard-clause hinting must treat it like a bare `if`.
fn else_is_empty(else_body: &Option<Vec<WirInstr>>) -> bool {
    match else_body {
        None => true,
        Some(body) => body.iter().all(|i| matches!(i, WirInstr::Nop)),
    }
}

/// Finalize the markers that state an unlikely branch (`cold_path()`,
/// `unlikely_path()`) into `metadata.code.branch_hint`
/// entries by wrapping the enclosing condition in [`WirInstr::BranchHint`]. Two
/// shapes: a marker inside an `if` branch hints that branch unlikely, and an
/// else-less `if cond { <diverges> }` whose fall-through reaches a marker hints
/// the condition likely. The marker itself emits nothing.
fn apply_unlikely_hints(instrs: &mut [WirInstr]) {
    for instr in instrs.iter_mut() {
        apply_unlikely_hints_instr(instr);
    }
    hint_guard_fall_through(instrs, false);
}

/// Backward fall-through pass for the guard-clause idiom. `reaches_unlikely` says
/// whether the path just *after* this slice reaches such a marker
/// before any other divergence; the return value says the same for the path
/// *before* it. A guard in front of an unlikely path gets its taken branch
/// hinted likely. Descends transparent `Seq`/`Block` tails, so desugarings still match.
fn hint_guard_fall_through(instrs: &mut [WirInstr], mut reaches_unlikely: bool) -> bool {
    for i in (0..instrs.len()).rev() {
        if reaches_unlikely
            && let WirInstr::If {
                condition,
                then_body,
                else_body,
                ..
            } = &mut instrs[i]
            && else_is_empty(else_body)
            && then_body.iter().any(WirInstr::always_diverges)
            && !WirInstr::is_rare(then_body, Rarity::Unlikely)
        {
            WirInstr::hint_condition(condition, true);
        }
        // Update `reaches_unlikely` for the position before `instrs[i]`. A bare
        // marker makes the path unlikely; a transparent group propagates through its
        // own backward pass; any other unconditional divergence ends it.
        match &mut instrs[i] {
            WirInstr::Rare(mark) if mark.states(Rarity::Unlikely) => reaches_unlikely = true,
            WirInstr::Seq(body) | WirInstr::Block { body, .. } => {
                reaches_unlikely = hint_guard_fall_through(body, reaches_unlikely);
            }
            other if other.always_diverges() => reaches_unlikely = false,
            _ => {}
        }
    }
    reaches_unlikely
}

fn apply_unlikely_hints_instr(instr: &mut WirInstr) {
    match instr {
        WirInstr::If {
            condition,
            then_body,
            else_body,
            ..
        } => {
            apply_unlikely_hints_instr(condition);
            apply_unlikely_hints(then_body);
            if let Some(else_body) = else_body {
                apply_unlikely_hints(else_body);
            }
            let then_cold = WirInstr::is_rare(then_body, Rarity::Unlikely);
            let else_cold = else_body
                .as_ref()
                .is_some_and(|b| WirInstr::is_rare(b, Rarity::Unlikely));
            // Only a single cold side yields an unambiguous hint.
            let likely = match (then_cold, else_cold) {
                (true, false) => false,
                (false, true) => true,
                _ => return,
            };
            WirInstr::hint_condition(condition, likely);
        }
        WirInstr::Block { body, .. } | WirInstr::Loop { body, .. } | WirInstr::Seq(body) => {
            apply_unlikely_hints(body);
        }
        other => other.for_each_child_mut(&mut |c| apply_unlikely_hints_instr(c)),
    }
}

pub fn translate_function_bodies(ctx: &mut WirContext<'_>) {
    let pending: Vec<_> = std::mem::take(&mut ctx.pending_bodies);
    let ctx_has_multi_value_returns = !ctx.multi_value_return_funcs.is_empty();
    let markers = MarkerBuiltins::of(ctx.package);

    for pending_body in &pending {
        let tir_func = pending_body.tir_func.borrow();
        let type_table = pending_body.type_table.borrow();

        // A `fn(..)^Inspect` dispatch stub carries an empty TIR
        // placeholder body; substitute the real one — a vtable indirect call
        // through `CanonicalClosure_K` — rather than translating it. Skipping
        // string-matching post-pass keeps name-format knowledge
        // confined to `name.rs` and `synthesis::traits`.
        if tir_func.fn_canonical_dispatch().is_some() {
            let self_box_type_id = tir_func
                .params
                .first()
                .and_then(|p| type_table.cell_payload(p.type_id).map(|_| p.type_id));
            drop(tir_func);
            let func = &mut ctx.functions[pending_body.wir_func_index];
            let mut locals = std::mem::take(&mut func.locals);
            let body = build_fn_canonical_dispatch_body(ctx, &mut locals, self_box_type_id);
            let func = &mut ctx.functions[pending_body.wir_func_index];
            func.locals = locals;
            func.body = body;
            continue;
        }

        if let Some(ref body) = tir_func.body {
            // Build local-name map: params first, then `Let` statement
            // names (which carry the most descriptive identifiers — `?`
            // temps, hoisted-buf names, and so on). `tir_func.locals`
            // backfills entries that no `Let` shadows, covering parameter
            // slots without a body Let, slots created in expression
            // contexts the walker doesn't recurse into, and pre-lower
            // function bodies that haven't been desugared yet.
            let mut local_names = IndexMap::default();
            for param in &tir_func.params {
                local_names.insert(param.local_index, param.name.clone());
            }
            collect_let_names(body, &mut local_names, body.root());
            for (idx, local) in tir_func.locals.iter().enumerate() {
                let key = u32::try_from(idx).unwrap();
                local_names.entry(key).or_insert_with(|| local.name.clone());
            }
            let resolved_local_names = resolve_local_names(&local_names, &tir_func.params);
            let mut tir_locals: IndexMap<u32, WirLocalId> = IndexMap::default();
            let mut param_split_locals: IndexMap<u32, IndexMap<String, (WirLocalId, WirType)>> =
                IndexMap::default();
            for (i, slot) in param_slots(ctx, &tir_func, &type_table)
                .into_iter()
                .enumerate()
            {
                let local = WirLocals::param_id(i);
                let tir_local = tir_func.params[slot.tir_param].local_index;
                match slot.field {
                    None => {
                        tir_locals.insert(tir_local, local);
                    }
                    Some(field) => {
                        param_split_locals
                            .entry(tir_local)
                            .or_default()
                            .insert(field, (local, slot.ty));
                    }
                }
            }
            let locals = std::mem::take(&mut ctx.functions[pending_body.wir_func_index].locals);

            // Translate inside a nested block so the translator (and its reborrow of ctx)
            // is dropped before we write back to ctx.functions below.
            let (mut wir_body, locals) = {
                let mut translator = FunctionTranslator {
                    ctx: &mut *ctx,
                    type_table: &type_table,
                    tir_func: &tir_func,
                    body,
                    label_stack: Vec::new(),
                    match_counter: 0,
                    local_counter: 0,
                    locals,
                    tir_locals,
                    multi_value_split_locals: param_split_locals,
                    resolved_local_names,
                    // Only `try_emit_multi_value_let` reads this, and it returns
                    // early when no callee takes the ABI. A package with none
                    // pays no walk at all.
                    settled_locals: if ctx_has_multi_value_returns {
                        settled_locals(body)
                    } else {
                        IndexSet::default()
                    },
                    multi_value_results_taken: false,
                    force_fixed_string_repr: false,
                    discovered_local_types: IndexMap::default(),
                    rare_heads: rare_heads(body, markers),
                };
                let wir_body = translator.translate_block(body.root());
                (wir_body, translator.locals)
            };
            if pass_dump::decides("wir_build/branch_hints") {
                apply_unlikely_hints(&mut wir_body);
            }
            drop(tir_func);
            let func = &mut ctx.functions[pending_body.wir_func_index];
            func.body = wir_body;
            func.locals = locals;
        } else {
            unreachable!("[WIR] registration pends only a function with a body or a dispatch stub");
        }
    }
}

/// Where each rare run of `body` opens, and in which halves. A run whose head
/// is a marker stating its half has its [`WirInstr::Rare`] already.
fn rare_heads(body: &Body, markers: MarkerBuiltins) -> IndexMap<StmtId, Mark> {
    let heads = |rarity| {
        let runs = RareRuns::of(body, markers, rarity);
        runs.heads(body)
            .filter(|&s| !runs.is_run_marker(body, s))
            .collect::<IndexSet<_>>()
    };
    let (unlikely, cold) = (heads(Rarity::Unlikely), heads(Rarity::Cold));
    unlikely
        .union(&cold)
        .filter_map(|&s| Mark::of(unlikely.contains(&s), cold.contains(&s)).map(|mark| (s, mark)))
        .collect()
}

/// Tracks a Wasm block scope in the label stack for computing br depths.
pub(super) struct LabelEntry {
    /// Label name from TIR (for labeled blocks).
    pub(super) label: Option<String>,
    /// True if this is the outer block wrapping a loop (target for unlabeled break).
    pub(super) is_loop_break: bool,
    /// True if this is a loop instruction (target for continue).
    pub(super) is_loop_continue: bool,
    /// The split locals a `break` to this block binds its call's results into,
    /// when a `let` binds the block's value split.
    pub(super) split_into: Option<Vec<WirLocalId>>,
}

impl LabelEntry {
    /// A block no break names: an `if`, or one built around translated code.
    pub(super) const ANONYMOUS: LabelEntry = LabelEntry {
        label: None,
        is_loop_break: false,
        is_loop_continue: false,
        split_into: None,
    };
}

/// Translator state for a single function.
pub(super) struct FunctionTranslator<'a, 'b> {
    pub(super) ctx: &'a mut WirContext<'b>,
    pub(super) type_table: &'a TypeTable,
    pub(super) tir_func: &'a NirFunction,
    pub(super) body: &'a Body,
    /// Stack of Wasm block scopes for computing br depths.
    pub(super) label_stack: Vec<LabelEntry>,
    /// Counter for generating unique match scrutinee local names.
    pub(super) match_counter: u32,
    /// Counter for generating unique temporary local names.
    pub(super) local_counter: u32,
    /// The function's locals: its parameters, then each the body declares.
    pub(super) locals: WirLocals,
    /// The WIR local of each TIR local that has one.
    tir_locals: IndexMap<u32, WirLocalId>,
    /// WIR-side local names indexed by TIR local index, with shadow / param
    /// collisions already disambiguated, for a dump to read.
    pub(super) resolved_local_names: IndexMap<u32, String>,
    /// TIR locals holding a multi-value-call result, mapped to the WIR split
    /// locals they were unpacked into and keyed by field name. A later
    /// `FieldAccess(LocalGet($tmp), name)` reads the matching split local
    /// instead of `StructGet($tmp, name)`, which would panic at codegen —
    /// `$tmp` was never assigned a struct ref.
    pub(super) multi_value_split_locals: IndexMap<u32, IndexMap<String, (WirLocalId, WirType)>>,
    /// Locals bound once and never assigned again.
    // Only one of those may be split: a second definition would `LocalSet` the
    // base local the split leaves out.
    settled_locals: IndexSet<u32>,
    /// Set while lowering a call whose N results have a taker: the split locals
    /// of a `let` bind, the wildcards of a discard, or a pass-through return.
    // Clear at the `Call` arm means nothing is taking them, so the arm rebuilds
    // the aggregate rather than leaving N results where one is expected.
    multi_value_results_taken: bool,
    /// True while translating the value of a `GlobalVarSet` to a global with
    /// [`crate::nir::NirGlobal::prefer_fixed_string_repr`] set. Bounds-overrides
    /// `package.string_inline_max_bytes` in [`Self::translate_packed_array`]
    /// so `wir_optimize::const_global` can promote the literal eager.
    /// Saved/restored around the `GlobalVarSet` case, so it never leaks into
    /// a sibling literal.
    pub(super) force_fixed_string_repr: bool,
    /// Local types read off the body's `Let` statements, for a function that
    /// reaches here without the lower phase's local allocation.
    discovered_local_types: IndexMap<u32, TypeId>,
    /// The statements a rare run opens with, and in which halves, by
    /// [`rare_heads`].
    rare_heads: IndexMap<StmtId, Mark>,
}

impl FunctionTranslator<'_, '_> {
    /// The WIR local name for `index`, as [`resolve_local_names`] computed it,
    /// falling back to `$local_N`.
    pub(super) fn local_name(&self, index: u32) -> String {
        self.resolved_local_names
            .get(&index)
            .cloned()
            .unwrap_or_else(|| indexed_local_name(index))
    }

    /// The WIR local of TIR local `index`, declared the first time it is asked
    /// for. A parameter's locals are mapped at entry, so only a body local is
    /// declared here.
    pub(super) fn local_id(&mut self, index: u32) -> WirLocalId {
        if let Some(&local) = self.tir_locals.get(&index) {
            return local;
        }
        let ty = self.local_wir_type(index);
        assert_declares_a_local(
            index,
            self.tir_func.params.len(),
            self.multi_value_split_locals.contains_key(&index),
            &ty,
        );
        let local = self.locals.add(self.local_name(index), ty);
        self.tir_locals.insert(index, local);
        local
    }

    /// Declare a synthetic local named by [`Self::fresh_local`].
    pub(super) fn temp(&mut self, what: &str, ty: WirType) -> WirLocalId {
        let name = self.fresh_local(what);
        self.locals.add(name, ty)
    }

    /// Build a `LocalGet` with the WIR type resolved from a TIR local index.
    fn local_get(&mut self, index: u32) -> WirInstr {
        let result_ty = self.local_wir_type(index);
        local_get(self.local_id(index), &result_ty)
    }

    /// Resolve the WIR type of a TIR local variable by index.
    fn local_wir_type(&self, index: u32) -> WirType {
        let param_count = self.tir_func.params.len();
        if (index as usize) < param_count {
            let type_id = self.tir_func.params[index as usize].type_id;
            self.wir_type(type_id)
        } else {
            // `locals` is indexed absolutely (entries 0..param_count are
            // params, entries param_count.. are non-param locals).
            let type_id = self
                .tir_func
                .locals
                .get(index as usize)
                .map(|local| local.type_id)
                .or_else(|| self.discovered_local_types.get(&index).copied())
                .unwrap_or_else(|| panic!("[WIR] local {index} is read but no `let` declared it"));
            self.wir_type(type_id)
        }
    }

    /// Shorthand for `self.ctx.type_id_to_wir_type(self.type_table, type_id)`.
    pub(super) fn wir_type(&self, type_id: TypeId) -> WirType {
        self.ctx.type_id_to_wir_type(self.type_table, type_id)
    }

    /// The WIR type index of a `TypeId` that must lower to a concrete reference
    /// — a struct, variant, array, or list.
    ///
    /// Callers reach for this where the TIR shape already guarantees a
    /// reference — a struct literal's own type, a `&Array<T>` builtin argument,
    /// a variant scrutinee. It panics where the assumption was made rather than
    /// letting the caller emit something that only fails Wasm validation.
    #[track_caller]
    pub(super) fn ref_type_id(&self, type_id: TypeId) -> WirTypeId {
        match self.wir_type(type_id) {
            WirType::Ref { type_id, .. } => type_id,
            other => panic!(
                "[WIR] expected a concrete reference type, got {other:?} for {:?}",
                self.type_table.get(type_id)
            ),
        }
    }

    /// The WIR type of field `field` of the struct `struct_type_id`.
    pub(super) fn struct_field_wir_type(
        &self,
        struct_type_id: &WirTypeId,
        field: WirFieldIdx,
    ) -> WirType {
        self.ctx.struct_def(struct_type_id).field(field).ty.clone()
    }

    /// Field `name` of the struct `struct_type_id`.
    pub(super) fn field_index(&self, struct_type_id: &WirTypeId, name: &str) -> WirFieldIdx {
        self.ctx.struct_def(struct_type_id).field_index(name)
    }

    /// `struct.get` of the field `name` of the struct `type_id` off `expr`, and
    /// the field's type.
    pub(super) fn named_field_get(
        &self,
        type_id: WirTypeId,
        name: &str,
        expr: WirInstr,
    ) -> (WirInstr, WirType) {
        let field = self.field_index(&type_id, name);
        self.field_get(type_id, field, expr)
    }

    /// `struct.get` of field `field` of the struct `type_id` off `expr`, and
    /// the field's type.
    pub(super) fn field_get(
        &self,
        type_id: WirTypeId,
        field: WirFieldIdx,
        expr: WirInstr,
    ) -> (WirInstr, WirType) {
        let ty = self.struct_field_wir_type(&type_id, field);
        (self.ctx.struct_get(type_id, field, expr), ty)
    }

    /// The field of the `List` struct `list` its backing array is in.
    pub(super) fn list_backing_field(&self, list: &WirTypeId) -> WirFieldIdx {
        self.field_index(list, SeqField::Backing.field_name())
    }

    /// The backing array of `arr`, a value of the `List` type `list_type`.
    pub(super) fn list_backing(&self, list_type: TypeId, arr: WirInstr) -> WirInstr {
        let list = self.ref_type_id(list_type);
        let field = self.list_backing_field(&list);
        self.ctx.struct_get(list, field, arr)
    }

    /// Look up the element WIR type of an array type.
    pub(super) fn array_element_wir_type(&self, array_type_id: &WirTypeId) -> WirType {
        let Some(WirTypeDef::Array(at)) = self.ctx.types.get(array_type_id.index() as usize) else {
            panic!(
                "[WIR] element read from type {}, which is not a registered array",
                array_type_id.index()
            );
        };
        at.element_type.clone()
    }

    /// Build a `StructNew` instruction, wrapping each field value with `RefAsNonNull`
    /// where the struct definition declares a non-nullable reference field.
    pub(super) fn struct_new(&self, type_id: WirTypeId, fields: Vec<WirInstr>) -> WirInstr {
        let fields = self.cast_nonnull_fields(&type_id, fields);
        WirInstr::StructNew { type_id, fields }
    }

    /// Rebuild the aggregate a multi-value call promised, for a site that takes
    /// the whole value rather than its fields.
    // Without this, one such site would cost the ABI to every other site: the
    // classifier decides a function's return ABI once.
    fn rebuild_multi_value_result(
        &mut self,
        call: WirInstr,
        result_type: TypeId,
        fields: &[(String, TypeId)],
    ) -> WirInstr {
        let struct_type = self.ref_type_id(result_type);
        let (bind, bound) = self.bind_multi_value_results_to_temps(call, fields);
        WirInstr::Seq(vec![
            bind,
            self.struct_new(struct_type, local_reads(&bound)),
        ])
    }

    /// [`Self::bind_multi_value_results`] into fresh temporaries, for a taker
    /// with no name of its own to give them.
    fn bind_multi_value_results_to_temps(
        &mut self,
        call: WirInstr,
        fields: &[(String, TypeId)],
    ) -> (WirInstr, Vec<(WirLocalId, WirType)>) {
        let names: Vec<String> = fields
            .iter()
            .map(|(field_name, _)| self.fresh_local(&minted_what("mv", field_name)))
            .collect();
        self.bind_multi_value_results(call, fields, &names)
    }

    /// Declare one local per field, named by `names`, and bind into them the N
    /// results the call leaves on the stack.
    fn bind_multi_value_results(
        &mut self,
        call: WirInstr,
        fields: &[(String, TypeId)],
        names: &[String],
    ) -> (WirInstr, Vec<(WirLocalId, WirType)>) {
        let bound = self.declare_split_locals(fields, names);
        let bind = WirInstr::MultiValueLocalBind {
            instr: Box::new(call),
            locals: bound.iter().map(|(local, _)| Some(*local)).collect(),
        };
        (bind, bound)
    }

    /// Declare one local per field, named by `names`.
    fn declare_split_locals(
        &mut self,
        fields: &[(String, TypeId)],
        names: &[String],
    ) -> Vec<(WirLocalId, WirType)> {
        assert_eq!(
            names.len(),
            fields.len(),
            "[WIR] a multi-value bind needs one local per result"
        );
        fields
            .iter()
            .zip(names)
            .map(|((_, field_type), name)| {
                let ty = self.ctx.type_id_to_wir_type(self.type_table, *field_type);
                (self.locals.add(name.clone(), ty.clone()), ty)
            })
            .collect()
    }

    /// Translate the arguments of a call to `func`, handing a parameter that
    /// takes the multi-value ABI over one field at a time.
    fn translate_args_for_callee(
        &mut self,
        func_id: FuncId,
        ordered: &[Operand],
        value_block: bool,
    ) -> (Vec<WirInstr>, Vec<WirInstr>) {
        let split = self
            .ctx
            .multi_value_param_funcs
            .get(&func_id)
            .cloned()
            .unwrap_or_default();
        self.without_multi_value_results(|t| t.translate_args(ordered, &split, value_block))
    }

    /// One argument as N values, taken off a multi-value call's results or a
    /// literal's own initialisers — also where an inlined block ends in one,
    /// after its leading statements, and where a split `&S` references one.
    /// Anything else spills once and reads it back.
    fn split_argument(
        &mut self,
        op: Operand,
        fields: &[(String, TypeId)],
    ) -> (Vec<WirInstr>, Vec<WirInstr>) {
        let mut lead: Vec<StmtId> = Vec::new();
        let mut tail = block_tail(self.body, op, &mut lead);
        if let Some(e) = tail.as_expr()
            && let ExprKind::Unary {
                op: NirUnaryOp::Ref,
                expr,
            } = self.body.exprs[e].kind
        {
            tail = block_tail(self.body, expr, &mut lead);
        }
        if let Some(expr) = tail.as_expr() {
            let results = match &self.body.exprs[expr].kind {
                ExprKind::Call { func_id, .. } => self
                    .multi_value_result_fields(*func_id)
                    .filter(|got| self.abi_fields_cover(got, fields))
                    .map(<[_]>::to_vec),
                _ => None,
            };
            if let Some(results) = results {
                let mut instrs = self.translate_stmts(&lead);
                let call = self.take_multi_value_results(|t| t.translate_expr(expr));
                let (bind, bound) = self.bind_multi_value_results_to_temps(call, &results);
                instrs.push(bind);
                // A parameter takes the fields its callee reads, a subset of
                // what the call returns.
                let reads = fields
                    .iter()
                    .map(|(name, _)| {
                        let at = results.iter().position(|(n, _)| n == name);
                        let (local, ty) = &bound[at.expect("covered field")];
                        local_get(*local, ty)
                    })
                    .collect();
                return (instrs, reads);
            }
            match &self.body.exprs[expr].kind {
                // A split `&S` takes only the fields its callee reads, so the
                // literal may write more: each still runs where it stands.
                ExprKind::StructLiteral {
                    fields: written, ..
                } if fields
                    .iter()
                    .all(|(n, _)| written.iter().any(|f| f.name == *n)) =>
                {
                    let written = written.clone();
                    let mut instrs = self.translate_stmts(&lead);
                    let (split, reads) = self.split_struct_literal(&written, fields);
                    instrs.extend(split);
                    return (instrs, reads);
                }
                _ => {}
            }
        }

        let (prelude, read_whole) = self.spill_operand(op, "mv_arg");
        let reads = self.field_reads(op, &read_whole, fields);
        (prelude, reads)
    }

    /// The split locals holding `fields`, where `op` reads, or references, a
    /// local that arrived or was bound field by field. Its aggregate was never
    /// built, so these are the only place its fields are.
    fn split_local_fields(
        &self,
        op: Operand,
        fields: &[(String, TypeId)],
    ) -> Option<Vec<WirInstr>> {
        let index = self.body.argument_local(op)?;
        let splits = self.multi_value_split_locals.get(&index)?;
        Some(
            fields
                .iter()
                .map(|(name, _)| {
                    let (local, ty) = splits.get(name).unwrap_or_else(|| {
                        panic!(
                            "[WIR] split local {index} carries no field `{name}` its callee takes"
                        )
                    });
                    local_get(*local, ty)
                })
                .collect(),
        )
    }

    /// A read of each of `fields` off `whole`, the value `op` evaluates to.
    fn field_reads(
        &self,
        op: Operand,
        whole: &WirInstr,
        fields: &[(String, TypeId)],
    ) -> Vec<WirInstr> {
        let struct_type = self.ref_type_id(self.operand_type_id(op));
        let st = self.ctx.struct_def(&struct_type);
        fields
            .iter()
            .map(|(field_name, field_type)| WirInstr::StructGet {
                type_id: struct_type.clone(),
                field: st.field_index(field_name),
                expr: Box::new(whole.clone()),
                result_ty: self.ctx.type_id_to_wir_type(self.type_table, *field_type),
            })
            .collect()
    }

    /// A struct literal's initialisers as the callee's N arguments, so the
    /// aggregate is never built.
    // Each is spilled in the order it was written, because the ABI reads them
    // in declaration order and the two can differ.
    fn split_struct_literal(
        &mut self,
        written: &[ArenaStructField],
        fields: &[(String, TypeId)],
    ) -> (Vec<WirInstr>, Vec<WirInstr>) {
        let mut prelude = Vec::new();
        let mut by_name: IndexMap<String, WirInstr> = IndexMap::default();
        for field in written {
            let (p, read) = self.spill_operand(field.value, "mv_field");
            prelude.extend(p);
            by_name.insert(field.name.clone(), read);
        }
        let reads = fields
            .iter()
            .map(|(name, _)| {
                by_name
                    .swap_remove(name)
                    .expect("literal field checked present")
            })
            .collect();
        (prelude, reads)
    }

    /// Evaluate `op` into a fresh local, and answer that with the read of it.
    /// Pins the evaluation where it stands, ahead of whatever follows.
    fn spill_operand(&mut self, op: Operand, what: &str) -> (Vec<WirInstr>, WirInstr) {
        let ty = self
            .ctx
            .type_id_to_wir_type(self.type_table, self.operand_type_id(op));
        let value = self.translate_operand(op);
        self.spill(value, ty, what)
    }

    /// Evaluate `value` into a fresh local of type `ty`, and answer that with
    /// the read of it.
    pub(super) fn spill(
        &mut self,
        value: WirInstr,
        ty: WirType,
        what: &str,
    ) -> (Vec<WirInstr>, WirInstr) {
        let local = self.temp(what, ty.clone());
        (vec![local_set(local, value)], local_get(local, &ty))
    }

    /// The per-field result types a multi-value callee returns, in field order.
    fn multi_value_result_fields(&self, func_id: FuncId) -> Option<&[(String, TypeId)]> {
        self.ctx
            .multi_value_return_funcs
            .get(&func_id)
            .map(Vec::as_slice)
    }

    /// Whether a callee's results hold every field another's parameters take,
    /// which the lowered `WirType` of each field decides.
    fn abi_fields_cover(&self, got: &[(String, TypeId)], wanted: &[(String, TypeId)]) -> bool {
        wanted.iter().all(|(wn, wt)| {
            got.iter().any(|(gn, gt)| {
                gn == wn
                    && self.ctx.type_id_to_wir_type(self.type_table, *gt)
                        == self.ctx.type_id_to_wir_type(self.type_table, *wt)
            })
        })
    }

    /// Bind `let local = Call(f)` to one split local per result of `f`, which a
    /// later `FieldAccess` on the local then reads in place of the aggregate.
    // `block_tail_call` is the same recogniser `optimize::multi_value_return`
    // validates call sites with, so the shapes the two accept cannot drift.
    fn try_emit_multi_value_let(&mut self, local_index: u32, value: ExprId) -> Option<WirInstr> {
        if !self.settled_locals.contains(&local_index) {
            return None;
        }
        let mut prefix: Vec<StmtId> = Vec::new();
        if let Some((func_id, _, call)) =
            block_tail_call(self.body, Operand::Expr(value), &mut prefix)
        {
            let fields = self.multi_value_result_fields(func_id)?.to_vec();
            let names = self.multi_value_split_names(local_index, &fields);
            // Whatever ran ahead of the call in the block still has to run, and
            // ahead of the bind — the receiver the call reads is bound there.
            let mut instrs: Vec<WirInstr> = self.translate_stmts(&prefix);
            let call_instr = self.take_multi_value_results(|t| t.translate_expr(call));
            let (bind, bound) = self.bind_multi_value_results(call_instr, &fields, &names);
            instrs.push(bind);
            self.record_multi_value_split(local_index, &fields, bound);
            return Some(WirInstr::Seq(instrs));
        }

        let exits = split_exits(self.body, Operand::Expr(value), |f| {
            let fields = self.multi_value_result_fields(f)?;
            Some(
                fields
                    .iter()
                    .map(|(name, _)| name.clone())
                    .collect::<Vec<_>>(),
            )
        })?;
        let fields = self
            .multi_value_result_fields(exits.calls[0].0)
            .expect("every exit returns multi-value")
            .to_vec();
        let names = self.multi_value_split_names(local_index, &fields);
        let bound = self.declare_split_locals(&fields, &names);
        let split_into: Vec<WirLocalId> = bound.iter().map(|(local, _)| *local).collect();
        self.label_stack.push(LabelEntry {
            label: Some(exits.label.clone()),
            is_loop_break: false,
            is_loop_continue: false,
            split_into: Some(split_into.clone()),
        });
        let stmts = &self.body.blocks[exits.block].stmts;
        let (&last, lead) = stmts
            .split_last()
            .expect("a block with an exit has a statement");
        let mut body = self.translate_stmts(lead);
        match &self.body.stmts[last].kind {
            StmtKind::Expr(tail) => {
                let call = tail.as_expr().expect("an exit is a call");
                body.push(self.bind_multi_value_exit(call, &split_into));
            }
            _ => body.extend(self.translate_stmts(&[last])),
        }
        self.label_stack.pop();
        self.record_multi_value_split(local_index, &fields, bound);
        Some(WirInstr::Block {
            label: Some(exits.label),
            result: None,
            body,
        })
    }

    /// The split locals a `let` of `local_index` binds the N results into.
    fn multi_value_split_names(
        &self,
        local_index: u32,
        fields: &[(String, TypeId)],
    ) -> Vec<String> {
        let base = self.local_name(local_index);
        fields
            .iter()
            .map(|(field_name, _)| multi_value_split_local(&base, field_name))
            .collect()
    }

    /// Bind the results of `call`, one exit of a split block, into `locals`.
    fn bind_multi_value_exit(&mut self, call: ExprId, locals: &[WirLocalId]) -> WirInstr {
        let instr = self.take_multi_value_results(|t| t.translate_expr(call));
        WirInstr::MultiValueLocalBind {
            instr: Box::new(instr),
            locals: locals.iter().copied().map(Some).collect(),
        }
    }

    fn record_multi_value_split(
        &mut self,
        local_index: u32,
        fields: &[(String, TypeId)],
        bound: Vec<(WirLocalId, WirType)>,
    ) {
        let split = fields
            .iter()
            .zip(bound)
            .map(|((field_name, _), local)| (field_name.clone(), local))
            .collect();
        self.multi_value_split_locals.insert(local_index, split);
    }

    /// Lower `f` with the multi-value results accounted for: the caller is
    /// binding or dropping them, so a call inside it may leave N on the stack.
    fn take_multi_value_results<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        self.with_multi_value_results(true, f)
    }

    /// Lower `f` with no taker for a multi-value result. A taker is for the call
    /// itself, never for what the call is passed.
    fn without_multi_value_results<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        self.with_multi_value_results(false, f)
    }

    fn with_multi_value_results<R>(&mut self, taken: bool, f: impl FnOnce(&mut Self) -> R) -> R {
        let outer = std::mem::replace(&mut self.multi_value_results_taken, taken);
        let out = f(self);
        self.multi_value_results_taken = outer;
        out
    }

    /// Whether the callee returns its aggregate as N Wasm results.
    fn callee_returns_multi_value(&self, func_id: FuncId) -> bool {
        self.ctx.multi_value_return_funcs.contains_key(&func_id)
    }

    /// A synthetic local's name, out of the way of every source local, so a
    /// dump tells the two apart.
    ///
    /// Stable in its input, so a name that carries its own identity — one per
    /// match, one per cloned array type — keeps it.
    pub(super) fn unshadowed(&self, mut name: String) -> String {
        while self.resolved_local_names.values().any(|n| *n == name) {
            name.push('_');
        }
        name
    }

    /// An [`Self::unshadowed`] name no other synthetic local in this function
    /// holds either.
    pub(super) fn fresh_local(&mut self, what: &str) -> String {
        self.local_counter += 1;
        self.unshadowed(minted_name(what, self.local_counter))
    }

    /// Return the N results by binding the aggregate and reading its fields —
    /// what a tail [`lift_leaves_to_returns`] cannot reach lowers to instead,
    /// at the cost of the struct the lift would have avoided.
    fn multi_value_return_by_fields(&mut self, value: WirInstr) -> WirInstr {
        let nir::ReturnAbi::MultiValue {
            result_types,
            field_names,
        } = &self.tir_func.return_abi
        else {
            panic!(
                "[WIR] `{}` is not under the multi-value ABI",
                self.tir_func.name
            );
        };
        let result_types = result_types.clone();
        let field_names = field_names.clone();
        assert_eq!(
            field_names.len(),
            result_types.len(),
            "[WIR] the multi-value ABI of `{}` pairs its field names with its result types",
            self.tir_func.name
        );
        let aggregate = self
            .ctx
            .type_id_to_wir_type(self.type_table, self.tir_func.return_type);
        let WirType::Ref { type_id, .. } = &aggregate else {
            panic!(
                "[WIR] the multi-value return of `{}` is not a struct reference",
                self.tir_func.name
            );
        };
        let type_id = type_id.clone();
        let local = self.temp("mv_return", aggregate.clone());
        let st = self.ctx.struct_def(&type_id);
        let fields: Vec<WirInstr> = field_names
            .iter()
            .zip(&result_types)
            .map(|(field_name, result_type)| WirInstr::StructGet {
                type_id: type_id.clone(),
                field: st.field_index(field_name),
                expr: Box::new(local_get(local, &aggregate)),
                result_ty: self.ctx.type_id_to_wir_type(self.type_table, *result_type),
            })
            .collect();
        WirInstr::Seq(vec![
            local_set(local, value),
            WirInstr::Return {
                value: Some(Box::new(WirInstr::Seq(fields))),
            },
        ])
    }

    /// A statement-position call to a `ReturnAbi::MultiValue` function: bind its
    /// N results to wildcards, since a single `Drop` cannot consume them.
    fn try_emit_multi_value_discard(&mut self, value: Operand) -> Option<WirInstr> {
        let mut prefix: Vec<StmtId> = Vec::new();
        let (func_id, _, call) = block_tail_call(self.body, value, &mut prefix)?;
        let arity = self.multi_value_result_fields(func_id)?.len();

        let mut instrs: Vec<WirInstr> = self.translate_stmts(&prefix);
        let call_instr = self.take_multi_value_results(|t| t.translate_expr(call));
        instrs.push(WirInstr::MultiValueLocalBind {
            instr: Box::new(call_instr),
            locals: vec![None; arity],
        });
        Some(WirInstr::Seq(instrs))
    }

    /// The WIR tuple struct type for a `TupleLiteral`, the prelude evaluating its
    /// erased elements, and its field initialisers.
    fn tuple_constructor_args(
        &mut self,
        tuple_type_id: tir::TypeId,
        elements: &[Operand],
    ) -> (WirTypeId, Vec<WirInstr>, Vec<WirInstr>) {
        let type_id = self.ref_type_id(tuple_type_id);
        let value_block = self.prelude_block_holds(tuple_type_id, false);
        let (prelude, raw_fields) = self.translate_args_erasing_unit(elements, value_block);
        let raw_fields = self.as_slots(raw_fields, elements, &type_id);
        let fields = self.cast_nonnull_fields(&type_id, raw_fields);
        (type_id, prelude, fields)
    }

    /// Lower an `ArrayLiteral`: `array.new_fixed<T>(e0, …)` for the raw
    /// `Array<T>` a `[e0, e1, …]` literal denotes (WEP 2026-08-24), wrapped in
    /// `struct.new List<T> { repr, used: N }` where the node is `List`-typed.
    fn build_array_literal(
        &mut self,
        array_type_id: tir::TypeId,
        elements: &[Operand],
    ) -> WirInstr {
        let wir_type = self.ctx.type_id_to_wir_type(self.type_table, array_type_id);
        let WirType::Ref { type_id, .. } = wir_type else {
            panic!(
                "[WIR] ArrayLiteral expected Ref WirType, got {wir_type:?} (type_id={array_type_id:?})"
            );
        };
        let is_raw_array = matches!(
            self.type_table.get(array_type_id),
            ResolvedType::BuiltinArray(_)
        );
        let raw_array_type_id = if is_raw_array {
            type_id.clone()
        } else {
            // The `repr` field is a non-nullable ref to the raw `Array<T>`.
            let WirType::Ref {
                type_id: raw_array_type_id,
                ..
            } = self.struct_field_wir_type(&type_id, self.list_backing_field(&type_id))
            else {
                panic!("[WIR] ArrayLiteral: List<T> struct {type_id:?} has no `repr` array field");
            };
            raw_array_type_id
        };
        let slot_ty = self.array_element_wir_type(&raw_array_type_id);
        let element_instrs: Vec<WirInstr> = elements
            .iter()
            .map(|e| {
                let element = self.translate_operand(*e);
                self.as_slot(element, &slot_ty, self.operand_type_id(*e))
            })
            .collect();
        if is_raw_array {
            return WirInstr::ArrayNewFixed {
                type_id,
                elements: element_instrs,
            };
        }
        let used = i32::try_from(element_instrs.len())
            .unwrap_or_else(|_| panic!("[WIR] array literal has more than i32::MAX elements"));
        self.struct_new(
            type_id,
            vec![
                WirInstr::ArrayNewFixed {
                    type_id: raw_array_type_id,
                    elements: element_instrs,
                },
                WirInstr::I32Const(used),
            ],
        )
    }

    /// What the field `field_access` reads holds, before [`Self::read_slot`],
    /// and the field's WIR type: a boxed field's box.
    fn translate_field_held(&mut self, field_access: ExprId) -> (WirInstr, WirType) {
        let arena = self.body;
        let expr = &arena.exprs[field_access];
        let ExprKind::FieldAccess {
            expr: receiver,
            field_name,
            ..
        } = &expr.kind
        else {
            unreachable!("`translate_field_held` takes a field access");
        };
        // When the receiver is a TIR local that was bound from a
        // multi-value-return Call, read the corresponding split
        // local directly. The aggregate was never materialised
        // as a struct ref — a `StructGet` here would read an
        // uninitialised slot.
        let receiver = *receiver;
        if let Some(re) = receiver.as_expr()
            && let ExprKind::Local {
                index: tir_local, ..
            } = &arena.exprs[re].kind
            && let Some(splits) = self.multi_value_split_locals.get(tir_local)
            && let Some((local, ty)) = splits.get(field_name)
        {
            return (local_get(*local, ty), ty.clone());
        }
        // A stackless field leaves nothing on the stack, so the
        // declaration side dropped it: emit only the receiver for its
        // side effects. `&()` is as empty as `()` here.
        if self.is_stackless_type(expr.type_id) {
            let recv = self.translate_operand(receiver);
            return (
                WirInstr::Seq(vec![WirInstr::Drop(Box::new(recv))]),
                WirType::Unit,
            );
        }
        let recv = self.translate_operand(receiver);
        let wir_type = self
            .ctx
            .type_id_to_wir_type(self.type_table, self.operand_type_id(receiver));
        let WirType::Ref { type_id, .. } = wir_type else {
            panic!(
                "[WIR] FieldAccess receiver expected Ref WirType, got {wir_type:?} (field={field_name}, type_id={:?})",
                self.operand_type_id(receiver)
            );
        };
        self.named_field_get(type_id, field_name, recv)
    }

    /// The name of the field at NIR index `field_index` of the struct
    /// `struct_tid`. The index counts NIR fields, which a Wasm struct leaving
    /// out `()` ones no longer matches one to one.
    pub(super) fn nir_field_name(&self, struct_tid: &WirTypeId, field_index: u32) -> String {
        match self.ctx.nir_field_names.get(&struct_tid.index()) {
            Some(names) => names[field_index as usize].clone(),
            None => match self.ctx.types.get(struct_tid.index() as usize) {
                Some(WirTypeDef::Struct(st)) => st.fields[field_index as usize].name.clone(),
                _ => panic!("[WIR] field {field_index} read from a type that is not a struct"),
            },
        }
    }

    /// Build a `StructSet` instruction, wrapping the value with `RefAsNonNull`
    /// if the target field is a non-nullable reference.
    fn struct_set(
        &self,
        type_id: WirTypeId,
        field: WirFieldIdx,
        expr: WirInstr,
        value: WirInstr,
    ) -> WirInstr {
        let value = if self.struct_field_wir_type(&type_id, field).is_nonnull_ref() {
            WirInstr::RefAsNonNull(Box::new(value))
        } else {
            value
        };
        WirInstr::StructSet {
            type_id,
            field,
            expr: Box::new(expr),
            value: Box::new(value),
        }
    }

    /// Whether a value of `type_id` is an affine resource's `$Resource` object,
    /// which the Component Model sees only as the handle inside it.
    pub(super) fn is_handle_box(&self, type_id: TypeId) -> bool {
        matches!(
            self.wir_type(type_id),
            WirType::Ref { type_id, .. } if type_id == *self.ctx.handle_box()
        )
    }

    /// The type a core function the Component Model provides takes for a
    /// value of `type_id`: a resource as its handle.
    fn core_wir_type(&self, type_id: TypeId) -> WirType {
        if self.is_handle_box(type_id) {
            WirType::I32
        } else {
            self.wir_type(type_id)
        }
    }

    /// Field `field` of an affine resource's box `resource`.
    pub(super) fn resource_field(&self, resource: WirInstr, field: ResourceField) -> WirInstr {
        WirInstr::StructGet {
            type_id: self.ctx.handle_box().clone(),
            field: field.index(),
            expr: Box::new(resource),
            result_ty: field.ty(),
        }
    }

    /// Write `value` into field `field` of the box `resource`.
    pub(super) fn set_resource_field(
        &self,
        resource: WirInstr,
        field: ResourceField,
        value: WirInstr,
    ) -> WirInstr {
        WirInstr::StructSet {
            type_id: self.ctx.handle_box().clone(),
            field: field.index(),
            expr: Box::new(resource),
            value: Box::new(value),
        }
    }

    /// The host's handle an affine resource's box holds, 0 where a guest value
    /// backs it.
    pub(super) fn handle_of(&self, resource: WirInstr) -> WirInstr {
        self.resource_field(resource, ResourceField::Handle)
    }

    /// Whether a guest value backs the box `resource`.
    pub(super) fn is_backed_box(&self, resource: WirInstr) -> WirInstr {
        WirInstr::I32Eqz(Box::new(WirInstr::RefIsNull(Box::new(
            self.resource_field(resource, ResourceField::Backing),
        ))))
    }

    /// The handle the host is handed for the box `resource`. A guest value
    /// backing it is no object of the host's, so handing one over traps
    /// (WEP: Guest-Backed Resources).
    pub(super) fn host_handle_of(&mut self, resource: WirInstr) -> WirInstr {
        let (mut seq, resource) = self.rereadable_box(resource, "host_resource");
        seq.push(WirInstr::If {
            condition: Box::new(self.is_backed_box(resource.clone())),
            result: None,
            then_body: vec![WirInstr::Unreachable],
            else_body: None,
        });
        seq.push(self.handle_of(resource));
        WirInstr::Seq(seq)
    }

    /// The box `resource` as an instruction to read more than once: a local
    /// read as it is, so a store into it reaches the place it names, which
    /// `unbox_handle` relies on, and anything else spilled. The spill is
    /// nullable, since a field holding a resource is null once moved out of.
    fn rereadable_box(&mut self, resource: WirInstr, what: &str) -> (Vec<WirInstr>, WirInstr) {
        if matches!(resource, WirInstr::LocalGet { .. }) {
            return (Vec::new(), resource);
        }
        let ty = WirType::Ref {
            type_id: self.ctx.handle_box().clone(),
            nullable: true,
        };
        self.spill(resource, ty, what)
    }

    /// A new box holding the host's `handle`, the object an affine resource is.
    pub(super) fn handle_box_of(&self, handle: WirInstr) -> WirInstr {
        self.struct_new(
            self.ctx.handle_box().clone(),
            vec![handle, ResourceField::Backing.empty()],
        )
    }

    /// A new box holding the guest value `backing`, which stands for the host's
    /// object.
    pub(super) fn backed_box_of(&self, backing: WirInstr) -> WirInstr {
        self.struct_new(
            self.ctx.handle_box().clone(),
            vec![ResourceField::Handle.empty(), backing],
        )
    }

    /// Whether a guest value backs the extern handle `handle`: no host object
    /// is a `$BackedHandle`.
    pub(super) fn is_backed_handle(&self, handle: WirInstr) -> WirInstr {
        WirInstr::RefTest {
            type_id: self.ctx.backed_handle().clone(),
            nullable: false,
            expr: Box::new(WirInstr::ExternInternalize(Box::new(handle))),
        }
    }

    /// Field `field_name` of the struct behind the backed handle `handle`.
    /// Traps on a host object.
    pub(super) fn backed_handle_field(
        &self,
        handle: WirInstr,
        field_name: &str,
        result_ty: WirType,
    ) -> WirInstr {
        let backed = self.ctx.backed_handle().clone();
        WirInstr::StructGet {
            field: self.field_index(&backed, field_name),
            type_id: backed.clone(),
            expr: Box::new(WirInstr::RefCast {
                type_id: backed,
                nullable: false,
                expr: Box::new(WirInstr::ExternInternalize(Box::new(handle))),
            }),
            result_ty,
        }
    }

    /// The value behind the backed handle `handle`, as the `eqref` it is held as.
    pub(super) fn backing_of(&self, handle: WirInstr) -> WirInstr {
        self.backed_handle_field(
            handle,
            BACKED_HANDLE_VALUE_FIELD,
            WirType::AbstractRef {
                heap_type: WirAbstractHeapType::Eq,
                nullable: false,
            },
        )
    }

    /// The extern handle a reference to one, `reference`, reads: the cell
    /// holding it, since an `externref` holds no place to write.
    pub(super) fn extern_handle_behind(&mut self, reference: Operand) -> WirInstr {
        let WirType::Ref { type_id: cell, .. } = self.wir_type(self.operand_type_id(reference))
        else {
            panic!("a reference to an extern handle is a cell");
        };
        WirInstr::StructGet {
            field: self.field_index(&cell, CELL_FIELD),
            type_id: cell,
            expr: Box::new(self.translate_operand(reference)),
            result_ty: WirType::EXTERN,
        }
    }

    /// The struct a value of the `RefMut` type `backing` is.
    pub(super) fn backing_struct(&self, backing: TypeId) -> WirTypeId {
        match self.wir_type(backing) {
            WirType::Ref { type_id, .. } => type_id,
            other => panic!("a `RefMut` value is a struct, got {other:?}"),
        }
    }

    /// Whether `op` hands its resource over as an `own`: the box itself, not a
    /// reference to it, which lowers as a `borrow`.
    fn is_owned_handle_box(&self, op: Operand) -> bool {
        let type_id = self.operand_type_id(op);
        self.is_handle_box(type_id) && !self.type_table.is_reference(type_id)
    }

    /// Empty the box `resource`: 0, which the Component Model never issues as a
    /// handle (index 0 of a handle table is reserved), and no guest value.
    pub(super) fn zero_handle(&mut self, resource: WirInstr) -> WirInstr {
        let (mut seq, resource) = self.rereadable_box(resource, "zeroed");
        for field in ResourceField::ALL {
            seq.push(self.set_resource_field(resource.clone(), field, field.empty()));
        }
        WirInstr::Seq(seq)
    }

    /// Translate `*r = v` for an in-place aggregate referent by copying `v` into
    /// the shared handle field by field, through two temps so each side is
    /// evaluated once. Only the expression-position shape (`let u = (*r = v);`)
    /// reaches here — lower already expands the statement-position one, and
    /// folds a box-shaped referent to a `.value` assignment.
    fn translate_deref_assign(&mut self, ref_expr: Operand, val: WirInstr) -> WirInstr {
        let recv = self.translate_operand(ref_expr);
        let wir_type = self.wir_type(self.operand_type_id(ref_expr));
        let WirType::Ref { type_id, .. } = &wir_type else {
            panic!("[WIR] deref-assign referent expected Ref WirType, got {wir_type:?}");
        };
        let type_id = type_id.clone();
        let fields: Vec<WirType> = self
            .ctx
            .struct_def(&type_id)
            .fields
            .iter()
            .map(|f| f.ty.clone())
            .collect();

        // A WIR-unique prefix, so a dump tells these apart from the lower
        // path's `$deref_ref_{nir_idx}` temps.
        // An affine referent's slot is nullable (WEP: Affine Types).
        let ref_ty = wir_type.clone();
        let ref_local = self.temp("expr_deref_ref", ref_ty.clone());
        let val_local = self.temp("expr_deref_val", ref_ty.clone());
        let mut instrs = Vec::with_capacity(2 + fields.len());
        instrs.push(local_set(ref_local, recv));
        instrs.push(local_set(val_local, val));
        for (index, field_ty) in (0..).zip(fields) {
            let field = WirFieldIdx::new(index);
            let target = local_get(ref_local, &ref_ty);
            let source = WirInstr::StructGet {
                type_id: type_id.clone(),
                field,
                expr: Box::new(local_get(val_local, &ref_ty)),
                result_ty: field_ty,
            };
            instrs.push(self.struct_set(type_id.clone(), field, target, source));
        }
        WirInstr::Seq(instrs)
    }

    /// Wrap each field value with `RefAsNonNull` where the struct definition
    /// declares a non-nullable reference field.
    fn cast_nonnull_fields(&self, type_id: &WirTypeId, fields: Vec<WirInstr>) -> Vec<WirInstr> {
        let idx = type_id.index() as usize;
        if idx < self.ctx.types.len()
            && let WirTypeDef::Struct(st) = &self.ctx.types[idx]
        {
            fields
                .into_iter()
                .enumerate()
                .map(|(i, instr)| {
                    if st.fields.get(i).is_some_and(|f| f.ty.is_nonnull_ref()) {
                        WirInstr::RefAsNonNull(Box::new(instr))
                    } else {
                        instr
                    }
                })
                .collect()
        } else {
            fields
        }
    }

    /// Translate the top-level function body: declares locals and translates statements.
    fn translate_block(&mut self, block_id: BlockId) -> Vec<WirInstr> {
        let arena = self.body;
        let block = &arena.blocks[block_id];

        // Declare local variables, in TIR order.
        // `locals` may only contain body locals (not params) or it may be empty
        // for functions that haven't been through the lower phase's local allocation.
        // Fall back to scanning Let statements to discover locals.
        let param_count = self.tir_func.params.len();
        if self.tir_func.locals.is_empty() {
            // Scan block for Let declarations to discover local types
            self.declare_locals_from_stmts(&block.stmts);
        } else {
            for (i, local) in self.tir_func.locals.iter().enumerate().skip(param_count) {
                let idx = u32::try_from(i).unwrap();
                assert!(
                    local.type_id != TypeTable::UNKNOWN,
                    "[WIR] local `{}` of `{}` has no resolved type",
                    self.local_name(idx),
                    self.tir_func.name
                );
                // Skip unit-type locals (unit has no Wasm representation)
                if !self.is_unit_wir(local.type_id) {
                    self.local_id(idx);
                }
            }
        }

        self.translate_stmts(&block.stmts)
    }

    fn is_unit_wir(&self, type_id: TypeId) -> bool {
        matches!(self.wir_type(type_id), WirType::Unit)
    }

    /// Recover each `let`'s local and its type from the statements. Used when
    /// `locals` is empty, as a library module's are.
    fn declare_locals_from_stmts(&mut self, stmts: &[StmtId]) {
        let param_count = u32::try_from(self.tir_func.params.len()).unwrap();
        for stmt_id in stmts {
            match &self.body.stmts[*stmt_id].kind {
                StmtKind::Let {
                    local_index,
                    type_id,
                    ..
                } => {
                    // Params are already declared.
                    if *local_index >= param_count {
                        // `locals` has no entry to answer a read of it.
                        self.discovered_local_types.insert(*local_index, *type_id);
                        // Skip unit-type locals (unit has no Wasm representation)
                        if !self.is_unit_wir(*type_id) {
                            self.local_id(*local_index);
                        }
                    }
                }
                StmtKind::Loop { body } => {
                    self.declare_locals_from_stmts(&self.body.blocks[*body].stmts);
                }
                StmtKind::If {
                    then_block,
                    else_block,
                    ..
                } => {
                    self.declare_locals_from_stmts(&self.body.blocks[*then_block].stmts);
                    if let Some(eb) = else_block {
                        self.declare_locals_from_stmts(&self.body.blocks[*eb].stmts);
                    }
                }
                StmtKind::LabeledBlock { block, .. } => {
                    self.declare_locals_from_stmts(&self.body.blocks[*block].stmts);
                }
                _ => {}
            }
        }
    }

    /// Put a marker ahead of `stmt` when a rare run opens there, so a WIR reader
    /// finds each run where it starts: an arm is rare when it opens with one.
    fn open_rare_run(&self, stmt: StmtId, instrs: &mut Vec<WirInstr>) {
        if let Some(&mark) = self.rare_heads.get(&stmt) {
            instrs.push(WirInstr::Rare(mark));
        }
    }

    /// Translate a list of TIR statements to WIR instructions (no local declarations).
    pub(super) fn translate_stmts(&mut self, stmts: &[StmtId]) -> Vec<WirInstr> {
        let mut instrs = Vec::new();
        for stmt_id in stmts {
            self.open_rare_run(*stmt_id, &mut instrs);
            if let Some(instr) = self.translate_stmt(*stmt_id) {
                instrs.push(instr);
            }
        }
        instrs
    }

    /// Translate statements where the last expression produces the block's value.
    ///
    /// Used for if-expression branches and labeled-block-expression bodies.
    /// The last `Expr` statement is NOT dropped; it stays on the Wasm stack as the result.
    /// Also handles statement-level If/IfLet as value-producing when they're the
    /// last statement (TIR stores these as statements, not expressions).
    pub(super) fn translate_stmts_as_value(&mut self, stmts: &[StmtId]) -> Vec<WirInstr> {
        let arena = self.body;
        let mut instrs = Vec::new();
        let len = stmts.len();
        for (i, stmt_id) in stmts.iter().enumerate() {
            self.open_rare_run(*stmt_id, &mut instrs);
            let is_last = i + 1 == len;
            if is_last {
                // Last statement: if it's an Expr, translate without drop. A
                // promoted pure value (`Operand::Value`) is the block's value
                // directly — extract it; it is never UNIT.
                if let StmtKind::Expr(op) = &arena.stmts[*stmt_id].kind {
                    let op = *op;
                    let instr = match op {
                        Operand::Expr(expr) => self.translate_expr_as_value(expr),
                        Operand::Value(_) => self.translate_operand(op),
                    };
                    instrs.push(instr);
                    if self.is_stackless_type(self.operand_type_id(op))
                        && !instrs.last().is_some_and(ends_diverged)
                    {
                        instrs.push(WirInstr::Unreachable);
                    }
                    continue;
                }
                // Statement-level If with else can produce a value
                if let StmtKind::If {
                    condition,
                    then_block,
                    else_block: Some(else_block),
                    ..
                } = &arena.stmts[*stmt_id].kind
                {
                    let condition = *condition;
                    let then_block = *then_block;
                    let else_block = *else_block;
                    if let Some(result_type) = self.infer_stmts_result_type(then_block) {
                        let cond = self.translate_operand(condition);
                        self.label_stack.push(LabelEntry::ANONYMOUS);
                        let then_body =
                            self.translate_stmts_as_value(&arena.blocks[then_block].stmts);
                        let else_body =
                            Some(self.translate_stmts_as_value(&arena.blocks[else_block].stmts));
                        self.label_stack.pop();
                        instrs.push(WirInstr::If {
                            condition: Box::new(cond),
                            result: Some(result_type),
                            then_body,
                            else_body,
                        });
                        continue;
                    }
                }
            }
            if let Some(instr) = self.translate_stmt(*stmt_id) {
                let needs_unreachable =
                    is_last && !instr.produces_stack_value() && !ends_diverged(&instr);
                instrs.push(instr);
                if needs_unreachable {
                    instrs.push(WirInstr::Unreachable);
                }
            }
        }
        instrs
    }

    pub(super) fn is_stackless_type(&self, ty: TypeId) -> bool {
        self.type_table.is_stackless(ty)
    }

    /// Infer the WIR result type from the last statement in a block.
    /// Returns `Some(type)` if the last statement can produce a value, `None` otherwise.
    fn infer_stmts_result_type(&self, block_id: BlockId) -> Option<WirType> {
        let arena = self.body;
        arena.blocks[block_id]
            .stmts
            .last()
            .and_then(|stmt_id| match &arena.stmts[*stmt_id].kind {
                StmtKind::Expr(op) => {
                    let ty = self.operand_type_id(*op);
                    if self.is_stackless_type(ty) {
                        None
                    } else {
                        Some(self.ctx.type_id_to_wir_type(self.type_table, ty))
                    }
                }
                StmtKind::If {
                    then_block,
                    else_block: Some(_),
                    ..
                } => self.infer_stmts_result_type(*then_block),
                _ => None,
            })
    }

    /// Translate an expression in "value position" — the result stays on the Wasm stack.
    ///
    /// Handles cases where TIR assigns UNIT type to expressions that actually produce
    /// values in a given context (e.g., nested if expressions, chained assignments).
    pub(super) fn translate_expr_as_value(&mut self, expr_id: ExprId) -> WirInstr {
        let arena = self.body;
        // If the expression already has a non-UNIT type, translate normally
        if !self.is_stackless_type(arena.exprs[expr_id].type_id) {
            return self.translate_expr(expr_id);
        }

        match &arena.exprs[expr_id].kind {
            // If expression with UNIT type but value-producing branches
            ExprKind::If {
                condition,
                then_branch,
                else_branch,
            } => {
                let condition = *condition;
                let then_branch = *then_branch;
                let else_branch = *else_branch;
                if let Some(result_type) = self.infer_stmts_result_type(then_branch) {
                    let cond = self.translate_operand(condition);
                    self.label_stack.push(LabelEntry::ANONYMOUS);
                    let then_body = self.translate_stmts_as_value(&arena.blocks[then_branch].stmts);
                    let else_body =
                        else_branch.map(|b| self.translate_stmts_as_value(&arena.blocks[b].stmts));
                    self.label_stack.pop();
                    return WirInstr::If {
                        condition: Box::new(cond),
                        result: Some(result_type),
                        then_body,
                        else_body,
                    };
                }
                self.translate_expr(expr_id)
            }
            // Block with UNIT type but value-producing last expression. Only
            // where nothing breaks to the label: `Seq` emits no `block`, and
            // pushing no `LabelEntry` for it leaves an enclosed `break` with no
            // target — the same accounting the value arm keeps.
            ExprKind::LabeledBlock { label, block, .. }
                if !arena.breaks_to(NodeRef::Block(*block), label) =>
            {
                let block = *block;
                if self.infer_stmts_result_type(block).is_some() {
                    let body = self.translate_stmts_as_value(&arena.blocks[block].stmts);
                    WirInstr::Seq(body)
                } else {
                    self.translate_expr(expr_id)
                }
            }
            _ => self.translate_expr(expr_id),
        }
    }

    /// Translate a TIR statement to a WIR instruction.
    fn translate_stmt(&mut self, stmt_id: StmtId) -> Option<WirInstr> {
        let arena = self.body;
        match &arena.stmts[stmt_id].kind {
            StmtKind::Let {
                local_index,
                value: Some(value),
                ..
            } => {
                // Phase 5: when the initializer is a direct call to a
                // multi-value-return function, bind the result's N tuple
                // elements into N split locals via `MultiValueLocalBind`
                // instead of trying to `LocalSet` the multi-value-Call
                // result into a single local (which Wasm doesn't allow).
                if let Some(e) = value.as_expr()
                    && let Some(instrs) = self.try_emit_multi_value_let(*local_index, e)
                {
                    return Some(instrs);
                }
                let value_instr = self.translate_operand(*value);
                // If the initializer diverges (`never`), no value reaches the stack,
                // so LocalSet would be invalid. `translate_operand` already appends
                // `unreachable` for `never`-typed expressions, so just emit the
                // diverging instruction; the local is declared but never assigned.
                if self.type_table.is_never(self.operand_type_id(*value)) {
                    Some(value_instr)
                } else if self.is_stackless_type(self.operand_type_id(*value)) {
                    // Unit-type (and `&()`-type) locals have no Wasm
                    // representation; just emit the init expression for its
                    // side effects (usually Nop).
                    Some(value_instr)
                } else {
                    // Value-copy wrappers are materialized at the TIR level by
                    // `lower::plan::value_copy`; the translation here is a plain
                    // LocalSet. `skip_value_copy` is still respected upstream
                    // (the inserter leaves the value unwrapped).
                    Some(local_set(self.local_id(*local_index), value_instr))
                }
            }
            StmtKind::Let { value: None, .. } => None,
            StmtKind::Expr(expr) => {
                let expr = *expr;
                if let Some(instrs) = self.try_emit_multi_value_discard(expr) {
                    return Some(instrs);
                }
                let ty = self.operand_type_id(expr);
                let instr = self.translate_operand(expr);
                // If the expression has a non-unit type, drop it.
                // Exception: assignments and global-var-sets produce void WIR instructions
                // (LocalSet/StructSet/ArraySet/GlobalSet), so don't wrap them in Drop.
                // A promoted pure value (`Operand::Value`) is never one of those.
                let is_void_instr = expr.as_expr().is_some_and(|e| {
                    matches!(
                        &arena.exprs[e].kind,
                        ExprKind::Assign { .. } | ExprKind::GlobalVarSet { .. }
                    )
                });
                if !is_void_instr && !self.is_stackless_type(ty) {
                    Some(WirInstr::Drop(Box::new(instr)))
                } else {
                    Some(instr)
                }
            }
            StmtKind::Return { value } => {
                if let Some(expr) = value {
                    let outer = std::mem::replace(
                        &mut self.multi_value_results_taken,
                        matches!(self.tir_func.return_abi, nir::ReturnAbi::MultiValue { .. }),
                    );
                    let value_instr = self.translate_operand(*expr);
                    self.multi_value_results_taken = outer;
                    // For multi-value-ABI functions, unwrap leaf
                    // `StructNew` aggregate-constructions inside the
                    // return value so the function pushes the N field
                    // values directly onto the stack instead of wrapping
                    // them in a heap struct.
                    if matches!(self.tir_func.return_abi, nir::ReturnAbi::MultiValue { .. }) {
                        match value_instr {
                            // Direct StructNew → Return { Seq(fields) }.
                            WirInstr::StructNew { fields, .. } => Some(WirInstr::Return {
                                value: Some(Box::new(WirInstr::Seq(fields))),
                            }),
                            // A scaffolded return value: a sequential block, or
                            // nested control flow. Each leaf becomes its own
                            // `Return { Seq(fields) }`, so the lifted expression
                            // replaces the whole `Return` rather than nesting.
                            mut other @ (WirInstr::Seq(_)
                            | WirInstr::Block { .. }
                            | WirInstr::If { .. }) => Some(if lifted(&mut other) {
                                other
                            } else {
                                self.multi_value_return_by_fields(other)
                            }),
                            other => Some(WirInstr::Return {
                                value: Some(Box::new(other)),
                            }),
                        }
                    } else {
                        Some(WirInstr::Return {
                            value: Some(Box::new(value_instr)),
                        })
                    }
                } else {
                    Some(WirInstr::Return { value: None })
                }
            }
            StmtKind::Loop { body } => {
                // Generate: block { loop { <body>; br 0; } }
                // The outer block is for break, the inner loop is for continue.
                self.label_stack.push(LabelEntry {
                    label: None,
                    is_loop_break: true,
                    is_loop_continue: false,
                    split_into: None,
                });
                self.label_stack.push(LabelEntry {
                    label: None,
                    is_loop_break: false,
                    is_loop_continue: true,
                    split_into: None,
                });
                let mut body_instrs = self.translate_stmts(&arena.blocks[*body].stmts);
                // Unconditional back-edge: br 0 to loop header
                body_instrs.push(WirInstr::Br { depth: 0 });
                self.label_stack.pop(); // pop loop
                self.label_stack.pop(); // pop outer block
                Some(WirInstr::Block {
                    label: None,
                    result: None,
                    body: vec![WirInstr::Loop {
                        label: None,
                        body: body_instrs,
                    }],
                })
            }
            StmtKind::Break { label, value } => {
                let depth = self.compute_break_depth(label.as_deref());
                let target = &self.label_stack[self.label_stack.len() - 1 - depth as usize];
                if let Some(locals) = target.split_into.clone() {
                    let call = value
                        .and_then(Operand::as_expr)
                        .expect("a split block's exit is a call");
                    let bind = self.bind_multi_value_exit(call, &locals);
                    Some(WirInstr::Seq(vec![bind, WirInstr::Br { depth }]))
                } else if let Some(val) = value {
                    let val_instr = self.translate_operand(*val);
                    Some(WirInstr::Seq(vec![val_instr, WirInstr::Br { depth }]))
                } else {
                    Some(WirInstr::Br { depth })
                }
            }
            StmtKind::Continue => {
                let depth = self.compute_continue_depth();
                Some(WirInstr::Br { depth })
            }
            StmtKind::If {
                condition,
                then_block,
                else_block,
                ..
            } => {
                let cond = self.translate_operand(*condition);
                self.label_stack.push(LabelEntry::ANONYMOUS);
                let then_body = self.translate_stmts(&arena.blocks[*then_block].stmts);
                let else_body = else_block
                    .as_ref()
                    .map(|b| self.translate_stmts(&arena.blocks[*b].stmts));
                self.label_stack.pop();
                Some(WirInstr::If {
                    condition: Box::new(cond),
                    result: None,
                    then_body,
                    else_body,
                })
            }
            StmtKind::LabeledBlock { label, block, .. } => {
                self.label_stack.push(LabelEntry {
                    label: Some(label.clone()),
                    is_loop_break: false,
                    is_loop_continue: false,
                    split_into: None,
                });
                let body_instrs = self.translate_stmts(&arena.blocks[*block].stmts);
                self.label_stack.pop();
                Some(WirInstr::Block {
                    label: Some(label.clone()),
                    result: None,
                    body: body_instrs,
                })
            }
            StmtKind::LetDestructure { value, .. } if self.diverges(*value) => {
                Some(self.translate_operand(*value))
            }
            StmtKind::LetDestructure { pattern, value, .. } => {
                Some(self.translate_let_pattern(*pattern, *value))
            }
        }
    }

    /// Handle a `FunctionRef` that did not resolve to a generated function:
    /// record the two cases the front end admits — an unsatisfied trait bound
    /// and a `#[cm(...)]` member with no backing import — and `panic` on the rest.
    fn unresolved_call_or_trap(
        &mut self,
        func: &nir::FunctionRef,
        span: Span,
        panic_msg: impl FnOnce() -> String,
    ) -> WirInstr {
        let Some(method) = func.method_info.as_ref() else {
            panic!("{}", panic_msg());
        };
        if let Some(trait_name) = method.trait_name.as_ref() {
            self.ctx.trait_bound_violations.push(TraitBoundViolation {
                type_display: method.fq_struct_name().to_display(),
                trait_display: trait_name.to_display(),
                span,
            });
            return WirInstr::Unreachable;
        }
        if let Some(cm_name) = method.cm_name.as_ref() {
            self.ctx.cm_import_violations.push(CmImportViolation {
                call_display: format!(
                    "{}::{}",
                    method.fq_struct_name().to_display(),
                    method.method_name
                ),
                cm_name: cm_name.clone(),
                span,
            });
            return WirInstr::Unreachable;
        }
        panic!("{}", panic_msg());
    }

    /// Translate a TIR expression, wrapping a `never`-typed one in
    /// `Seq([instr, Unreachable])` so it diverges. That tells the validator any
    /// later type expectation in the block is vacuously satisfied, which is what
    /// lets a `never`-typed sub-expression sit in any value position.
    pub(super) fn translate_expr(&mut self, expr_id: ExprId) -> WirInstr {
        let instr = self.translate_expr_inner(expr_id);
        if self.type_table.is_never(self.body.exprs[expr_id].type_id) && !ends_diverged(&instr) {
            WirInstr::Seq(vec![instr, WirInstr::Unreachable])
        } else {
            instr
        }
    }

    /// The `!`-typed operand `kind` reads its layout from. Collapsing an
    /// inlined `return unreachable();` onto its call leaves one where the
    /// callee's result was read, and nothing past it runs.
    fn diverging_layout_operand(&self, kind: &ExprKind) -> Option<Operand> {
        let operand = match kind {
            ExprKind::Match { expr, .. }
            | ExprKind::FieldAccess { expr, .. }
            | ExprKind::Index { expr, .. }
            | ExprKind::VariantTag { expr }
            | ExprKind::VariantTest { expr, .. }
            | ExprKind::VariantPayload { expr, .. }
            | ExprKind::Switch {
                scrutinee: expr, ..
            }
            | ExprKind::Unary {
                op: NirUnaryOp::Deref,
                expr,
            } => *expr,
            _ => return None,
        };
        self.diverges(operand).then_some(operand)
    }

    fn diverges(&self, operand: Operand) -> bool {
        self.type_table.is_never(self.operand_type_id(operand))
    }

    /// Lower an operand to WIR. This is the extraction seam (WEP: The Live
    /// ValueGraph): Phase A operands are all `Expr` and delegate to
    /// `translate_expr`; Phase B materialises a promoted `Operand::Value` from
    /// the graph here.
    pub(super) fn translate_operand(&mut self, op: Operand) -> WirInstr {
        match op {
            Operand::Expr(e) => self.translate_expr(e),
            Operand::Value(v) => self.extract_value(v),
        }
    }

    /// The `(prelude, values)` of a call's arguments or a literal's fields, the
    /// `()` ones erased but still run in order; wrap with [`Self::wrap_call_with_prelude`].
    /// `value_block` says whether that wraps a prelude in a `Block`
    /// ([`Self::prelude_block_holds`]), whose label a break out of an argument
    /// counts.
    pub(super) fn translate_args_erasing_unit(
        &mut self,
        ordered: &[Operand],
        value_block: bool,
    ) -> (Vec<WirInstr>, Vec<WirInstr>) {
        self.translate_args(ordered, &IndexMap::default(), value_block)
    }

    /// As above, with the positions in `split` handed over field by field. One
    /// loop over the whole list, so the ordering analysis sees every argument.
    fn translate_args(
        &mut self,
        ordered: &[Operand],
        split: &IndexMap<usize, SplitParam>,
        value_block: bool,
    ) -> (Vec<WirInstr>, Vec<WirInstr>) {
        // A split local's fields are locals bound once, so handing it on reads
        // them alone, wherever the call reads them.
        let local_read: Vec<bool> = ordered
            .iter()
            .map(|&op| {
                self.reads_a_local(op)
                    || self
                        .body
                        .argument_local(op)
                        .is_some_and(|l| self.multi_value_split_locals.contains_key(&l))
            })
            .collect();
        // Whether evaluating each argument runs code: a local read or a promoted
        // value runs none.
        let runs_code: Vec<bool> = ordered
            .iter()
            .zip(&local_read)
            .map(|(&op, &local)| op.as_expr().is_some() && !local)
            .collect();
        // A diverging argument stays in its place: the call after it is dead
        // code, which validates at any arity, and nothing to its right runs.
        let erased = |this: &Self, op: Operand| {
            let ty = this.operand_type_id(op);
            this.is_stackless_type(ty) && !this.type_table.is_never(ty)
        };
        // A split `&S` reads its referent's fields at the call, as the callee
        // would have, so every argument after it that may write runs before
        // those reads.
        let first_through_ref =
            (0..ordered.len()).find(|i| split.get(i).is_some_and(|p| p.through_ref));
        let may_write: Vec<bool> = ordered.iter().map(|&op| !self.writes_nothing(op)).collect();
        let runs_before_split_reads =
            |i: usize| first_through_ref.is_some_and(|r| i > r) && may_write[i];
        // A local read stays cheap to repeat, so a split parameter takes its
        // fields off one at the call, with nothing evaluated ahead.
        let split_ahead = |i: usize| split.contains_key(&i) && !local_read[i];
        // An argument evaluated into the prelude runs ahead of every argument
        // left on the stack, so each one to its left is spilled to hold source
        // order.
        let evaluated_early = |this: &Self, i: usize, op: Operand| {
            split_ahead(i) || runs_before_split_reads(i) || (erased(this, op) && runs_code[i])
        };
        let last_early = ordered
            .iter()
            .enumerate()
            .filter(|(i, op)| evaluated_early(self, *i, **op))
            .map(|(i, _)| i)
            .next_back();

        let in_block = value_block && last_early.is_some();
        if in_block {
            self.label_stack.push(LabelEntry::ANONYMOUS);
        }
        let mut prelude = Vec::new();
        let mut call_args = Vec::new();
        for (i, &op) in ordered.iter().enumerate() {
            let spilled = last_early.is_some_and(|last| i < last) || runs_before_split_reads(i);
            if (spilled || split_ahead(i)) && self.type_table.is_never(self.operand_type_id(op)) {
                // It diverges where it stands, in source order, and leaves no
                // value, nor fields for a split parameter: the call after it
                // is dead at any arity.
                prelude.push(self.translate_operand(op));
            } else if let Some(param) = split.get(&i) {
                // A local read where nothing after it runs ahead of the call
                // reads its fields there; otherwise the value is taken where
                // it stands, as a later argument may rebind the local, and a
                // split `&S` still reads its fields at the call, after every
                // write.
                if let Some(reads) = self.split_local_fields(op, &param.fields) {
                    call_args.extend(reads);
                } else if local_read[i] && !spilled {
                    let whole = self.translate_operand(op);
                    call_args.extend(self.field_reads(op, &whole, &param.fields));
                } else {
                    let (p, reads) = self.split_argument(op, &param.fields);
                    prelude.extend(p);
                    call_args.extend(reads);
                }
            } else if erased(self, op) {
                if runs_code[i] {
                    prelude.push(self.translate_operand(op));
                }
            } else if spilled {
                let (p, read) = self.spill_operand(op, "arg_spill");
                prelude.extend(p);
                call_args.push(read);
            } else {
                call_args.push(self.translate_operand(op));
            }
        }
        if in_block {
            self.label_stack.pop();
        }
        assert_eq!(last_early.is_some(), !prelude.is_empty());
        (prelude, call_args)
    }

    /// Whether `op` reads a local, or references one: what translates to a
    /// `local.get` alone.
    fn reads_a_local(&self, op: Operand) -> bool {
        let Operand::Expr(e) = op else {
            return false;
        };
        match &self.body.exprs[e].kind {
            ExprKind::Local { .. } => true,
            ExprKind::Unary {
                op: NirUnaryOp::Ref | NirUnaryOp::MutRef,
                expr,
            } => self.reads_a_local(*expr),
            _ => false,
        }
    }

    /// Whether evaluating `op` stores nothing: reads and arithmetic alone.
    fn writes_nothing(&self, op: Operand) -> bool {
        let Operand::Expr(e) = op else {
            return true;
        };
        match &self.body.exprs[e].kind {
            ExprKind::Local { .. } | ExprKind::GlobalVarGet { .. } | ExprKind::PackedArray(_) => {
                true
            }
            ExprKind::Unary { expr, .. }
            | ExprKind::Cast { expr, .. }
            | ExprKind::FieldAccess { expr, .. } => self.writes_nothing(*expr),
            ExprKind::Binary { left, right, .. }
            | ExprKind::Index {
                expr: left,
                index: right,
            } => self.writes_nothing(*left) && self.writes_nothing(*right),
            _ => false,
        }
    }

    /// Whether [`Self::wrap_call_with_prelude`] holds a prelude and the call's
    /// value in a `Block`: everywhere but where its one result cannot hold the
    /// value — a void call, or a `multi_value` callee returning N.
    pub(super) fn prelude_block_holds(&self, result_type: TypeId, multi_value: bool) -> bool {
        !multi_value && !self.is_stackless_type(result_type)
    }

    /// Run `prelude` before `call`, preserving the call's value: a value-typed
    /// `Block` where [`Self::prelude_block_holds`], else a `Seq`.
    pub(super) fn wrap_call_with_prelude(
        &mut self,
        mut prelude: Vec<WirInstr>,
        call: WirInstr,
        result_type: TypeId,
        multi_value: bool,
    ) -> WirInstr {
        if prelude.is_empty() {
            return call;
        }
        prelude.push(call);
        if self.prelude_block_holds(result_type, multi_value) {
            let result_wir = self.ctx.type_id_to_wir_type(self.type_table, result_type);
            WirInstr::Block {
                label: None,
                result: Some(result_wir),
                body: prelude,
            }
        } else {
            WirInstr::Seq(prelude)
        }
    }

    /// The NIR type of an operand — the `ExprNode` type for a skeleton subtree,
    /// or the pool-recorded source type for a promoted pure value.
    pub(super) fn operand_type_id(&self, op: Operand) -> tir::TypeId {
        match op {
            Operand::Expr(e) => self.body.exprs[e].type_id,
            Operand::Value(v) => self
                .body
                .values
                .type_of(v)
                .expect("promoted value has no recorded type"),
        }
    }

    /// `ty`, or `instead` where `ty` is `!`, which selects no op width.
    fn unless_never(&self, ty: TypeId, instead: TypeId) -> TypeId {
        if self.type_table.is_never(ty) {
            instead
        } else {
            ty
        }
    }

    /// Emit a binary op from already-translated operand WIR. Shared by the
    /// skeleton `ExprKind::Binary` path and the value-graph extractor so the
    /// short-circuit / width-truncation behaviour cannot diverge. The left
    /// operand's source type selects the op width, unless it is `!`: then the
    /// right operand's value is what reaches the op, so its type does.
    pub(super) fn emit_binary_wir(
        &mut self,
        op: NirBinaryOp,
        l: WirInstr,
        r: WirInstr,
        [left_ty, right_ty]: [TypeId; 2],
    ) -> WirInstr {
        let left_ty = self.unless_never(left_ty, right_ty);
        // Short-circuit logical operators: `r`'s instruction tree sits in a
        // conditional branch, so it runs only when reached.
        if matches!(op, NirBinaryOp::And) {
            return WirInstr::If {
                condition: Box::new(l),
                result: Some(WirType::I32),
                then_body: vec![r],
                else_body: Some(vec![WirInstr::I32Const(0)]),
            };
        }
        if matches!(op, NirBinaryOp::Or) {
            return WirInstr::If {
                condition: Box::new(l),
                result: Some(WirType::I32),
                then_body: vec![WirInstr::I32Const(1)],
                else_body: Some(vec![r]),
            };
        }
        let result = self.translate_binary_op(&op, Box::new(l), Box::new(r), left_ty);
        // Truncate sub-i32 arithmetic/bitwise results to the correct width;
        // comparisons / logical ops already return a 0/1 i32.
        if !matches!(
            op,
            NirBinaryOp::Eq
                | NirBinaryOp::NotEq
                | NirBinaryOp::Lt
                | NirBinaryOp::LtEq
                | NirBinaryOp::Gt
                | NirBinaryOp::GtEq
                | NirBinaryOp::And
                | NirBinaryOp::Or
                | NirBinaryOp::NotIdentical
        ) && let ResolvedType::Primitive(prim) = self.type_table.get(left_ty)
        {
            return Self::truncate_to_sub_i32(result, prim);
        }
        result
    }

    /// Emit a pure unary op (`Neg` / `Not` / `BitNot`) from already-translated
    /// operand WIR. Shared by the skeleton path and the extractor. The operand's
    /// type selects the op width, unless it is `!`: then the result's does,
    /// since the result's consumer is what reads the op's value.
    pub(super) fn emit_unary_wir(
        &mut self,
        op: NirUnaryOp,
        o: WirInstr,
        [inner_ty, result_ty]: [TypeId; 2],
    ) -> WirInstr {
        let inner_ty = self.unless_never(inner_ty, result_ty);
        let result = self.translate_unary_op(&op, Box::new(o), inner_ty);
        if matches!(op, NirUnaryOp::Neg | NirUnaryOp::BitNot)
            && let ResolvedType::Primitive(prim) = self.type_table.get(inner_ty)
        {
            return Self::truncate_to_sub_i32(result, prim);
        }
        result
    }

    /// Materialise a promoted pure [`Operand::Value`] back to WIR (the
    /// extractor; see `docs/wep-2026-06-05-nir-optimizer-architecture.md`).
    /// Each kind lowers from the pool using the source
    /// type recorded by the builder; composite kinds (`Binary`, `Select`,
    /// `FieldAccess`, …) recurse on their operands. Kinds not yet promotable panic.
    pub(super) fn extract_value(&mut self, v: ValueId) -> WirInstr {
        let kind = self.body.values.kind(v).clone();
        let type_id = self
            .body
            .values
            .type_of(v)
            .expect("promoted value has no recorded type");
        match kind {
            // Width from the literal's own carried `TypeId` (the hash-cons key),
            // not the shared `type_of(v)`: a constant is width-correct regardless
            // of how many differently-typed uses share its `ValueId`. This is the
            // prerequisite that makes a constant safe to promote *early* (before
            // the passes can add a divergent-width use). Behavior-neutral today
            // (late freeze sets `type_of` to the same type); load-bearing for
            // early promotion.
            ValueKind::Int(value, int_ty) => match self.wir_type(int_ty) {
                WirType::I64 | WirType::U64 => WirInstr::I64Const(value as i64),
                _ => WirInstr::I32Const(value as i32),
            },
            ValueKind::Float(bits, float_ty) => match self.type_table.get(float_ty) {
                ResolvedType::Primitive(PrimitiveType::F32) => {
                    WirInstr::F32Const(f64::from_bits(bits) as f32)
                }
                _ => WirInstr::F64Const(f64::from_bits(bits)),
            },
            ValueKind::Bool(b) => WirInstr::I32Const(i32::from(b)),
            ValueKind::Char(c) => WirInstr::I32Const(c as i32),
            ValueKind::Null => {
                assert!(
                    self.type_table.as_option(type_id).is_none(),
                    "[WIR] promoted Null at an Option type: `None` is a UnitCase"
                );
                WirInstr::RefNull {
                    heap_type: WirAbstractHeapType::None,
                }
            }
            ValueKind::UnitCase {
                variant_type,
                case_index,
            } => self.translate_unit_case(variant_type, case_index),
            ValueKind::Unit => WirInstr::Nop,
            ValueKind::Binary { op, lhs, rhs, .. } => {
                let [left_ty, right_ty] = [lhs, rhs].map(|operand| {
                    self.body
                        .values
                        .type_of(operand)
                        .expect("promoted Binary operand has no recorded type")
                });
                let l = self.extract_value(lhs);
                let r = self.extract_value(rhs);
                self.emit_binary_wir(op, l, r, [left_ty, right_ty])
            }
            ValueKind::Unary { op, operand, .. } => {
                let inner_ty = self
                    .body
                    .values
                    .type_of(operand)
                    .expect("promoted Unary operand has no recorded type");
                let o = self.extract_value(operand);
                self.emit_unary_wir(op, o, [inner_ty, type_id])
            }
            ValueKind::Cast { operand, target } => {
                let from_ty = self
                    .body
                    .values
                    .type_of(operand)
                    .expect("promoted Cast operand has no recorded type");
                self.translate_cast(Operand::Value(operand), from_ty, target, Narrowing::Wraps)
            }
            ValueKind::Opaque(id) => self.local_get(self.body.values.promoted_opaque_local(id)),
            // A `Select` (control-merge of pure values) extracts as a
            // value-producing `if`. Sound because the arms are pure values
            // (the builder constructs `Select` only at merges of pure values);
            // re-emitting the `if` recomputes them in the same dominance order.
            ValueKind::Select { cond, then, else_ } => {
                let c = self.extract_value(cond);
                let t = self.extract_value(then);
                let e = self.extract_value(else_);
                let result_ty = self.ctx.type_id_to_wir_type(self.type_table, type_id);
                WirInstr::If {
                    condition: Box::new(c),
                    result: Some(result_ty),
                    then_body: vec![t],
                    else_body: Some(vec![e]),
                }
            }
            ValueKind::FieldAccess {
                receiver,
                field_index,
                ..
            } => {
                // Re-emit `receiver.field` as a `StructGet`. The value carries only
                // `field_index` (the receiver `ValueId` pins the type), so derive
                // the field name from the receiver value's recorded struct type
                // (the builder stamped it from the receiver expr). Soundness of
                // *where* this load runs is the materialiser's job: the shared
                // `heap_ver` guarantees the field is unchanged across uses.
                let recv_nir_ty = self
                    .body
                    .values
                    .type_of(receiver)
                    .expect("promoted FieldAccess receiver has no recorded type");
                let wir_type = self.ctx.type_id_to_wir_type(self.type_table, recv_nir_ty);
                let WirType::Ref {
                    type_id: struct_tid,
                    ..
                } = wir_type
                else {
                    panic!("extract_value FieldAccess: receiver not a Ref: {wir_type:?}");
                };
                let field_name = self.nir_field_name(&struct_tid, field_index);
                // Multi-value-return split: if the receiver is a local that was
                // split into per-field scalars (the aggregate was never
                // materialised), read the split local directly — a `StructGet`
                // would read an uninitialised slot. Mirrors `translate_expr_inner`.
                if let ValueKind::Opaque(oid) = self.body.values.kind(receiver)
                    && let Some(splits) = self
                        .multi_value_split_locals
                        .get(&self.body.values.promoted_opaque_local(*oid))
                    && let Some((local, ty)) = splits.get(&field_name)
                {
                    let (held, ty) = (local_get(*local, ty), ty.clone());
                    return self.read_slot(held, &ty, type_id);
                }
                let recv = self.extract_value(receiver);
                let (held, result_ty) = self.named_field_get(struct_tid, &field_name, recv);
                self.read_slot(held, &result_ty, type_id)
            }
            other => panic!("extract_value: non-constant kind not promotable yet: {other:?}"),
        }
    }

    fn translate_expr_inner(&mut self, expr_id: ExprId) -> WirInstr {
        let arena = self.body;
        let expr = &arena.exprs[expr_id];
        if let Some(diverging) = self.diverging_layout_operand(&expr.kind) {
            return self.translate_operand(diverging);
        }
        match &expr.kind {
            ExprKind::PackedArray(data) => self.translate_packed_array(data, expr.type_id),
            // Orphaned tombstone: never materialised (DCE drops it first).
            ExprKind::Dead => WirInstr::Nop,

            ExprKind::Local { index, .. } => {
                // Nothing declared a stackless local, so there is nothing to
                // push; where its type is never, `translate_expr` appends the
                // `Unreachable` that keeps the placeholder unreachable.
                if self.is_stackless_type(expr.type_id) {
                    WirInstr::Nop
                } else {
                    self.local_get(*index)
                }
            }
            // `register_globals` gives a unit global no slot, so a read is
            // nothing and a write is its value alone, evaluated for effect.
            ExprKind::GlobalVarGet { .. } if self.is_stackless_type(expr.type_id) => WirInstr::Nop,
            ExprKind::GlobalVarGet {
                module_source,
                name,
            } => WirInstr::GlobalGet {
                name: WirName {
                    fq: global_name(module_source, name),
                },
                result_ty: self.wir_type(expr.type_id),
            },
            ExprKind::GlobalVarSet {
                module_source,
                name,
                value,
            } => {
                let prefer_fixed = self.ctx.eager_repr_globals.contains(name);
                let prev_force = self.force_fixed_string_repr;
                if prefer_fixed {
                    self.force_fixed_string_repr = true;
                }
                let val = self.translate_operand(*value);
                self.force_fixed_string_repr = prev_force;
                if self.is_stackless_type(self.operand_type_id(*value)) {
                    return val;
                }
                WirInstr::GlobalSet {
                    name: WirName {
                        fq: global_name(module_source, name),
                    },
                    value: Box::new(val),
                }
            }

            ExprKind::Binary { op, left, right } => {
                let (op, left, right) = (*op, *left, *right);
                let l = self.translate_operand(left);
                let r = self.translate_operand(right);
                let operand_tys = [self.operand_type_id(left), self.operand_type_id(right)];
                self.emit_binary_wir(op, l, r, operand_tys)
            }

            ExprKind::Unary { op, expr: inner } => match op {
                NirUnaryOp::Ref | NirUnaryOp::MutRef => self.translate_operand(*inner),
                NirUnaryOp::Deref => self.translate_operand(*inner),
                _ => {
                    let inner = *inner;
                    let o = self.translate_operand(inner);
                    let inner_and_result = [
                        self.operand_type_id(inner),
                        self.body.exprs[expr_id].type_id,
                    ];
                    self.emit_unary_wir(*op, o, inner_and_result)
                }
            },

            ExprKind::Call {
                func_id,
                args,
                type_args,
                ceiling: _,
            } => {
                // The callee descriptor comes from the function record by
                // `func_id` (Phase 5); the call node carries no `FunctionRef`.
                let func = &self.callee_descriptor(*func_id);
                let type_args = nir::builtin_type_args(
                    type_args,
                    func.monomorph_info
                        .as_ref()
                        .map(|mi| mi.method_type_args.as_slice()),
                );
                if let Some(builtin_name) = func.intrinsic()
                    && let Some(instr) =
                        self.translate_builtin_call(builtin_name, args, type_args, expr.type_id)
                {
                    return instr;
                }

                // Nothing here is binding the results, so the value is wanted
                // whole.
                let rebuild = (!self.multi_value_results_taken)
                    .then(|| self.multi_value_result_fields(*func_id).map(<[_]>::to_vec))
                    .flatten();

                let result_type = expr.type_id;
                let multi_value = rebuild.is_none() && self.callee_returns_multi_value(*func_id);
                let ordered: Vec<Operand> = args.iter().map(|a| a.expr).collect();
                let value_block = self.prelude_block_holds(result_type, multi_value);
                let (prelude, translated_args) =
                    self.translate_args_for_callee(*func_id, &ordered, value_block);

                if let Some(wir_func_id) = self.resolve_call(func, *func_id) {
                    let mut call = WirInstr::Call {
                        func_id: wir_func_id,
                        args: translated_args,
                    };
                    if let Some(fields) = rebuild {
                        call = self.rebuild_multi_value_result(call, result_type, &fields);
                    }
                    self.wrap_call_with_prelude(prelude, call, result_type, multi_value)
                } else {
                    self.unresolved_call_or_trap(func, expr.span, || {
                        format!(
                            "[WIR] unresolved Call: name={:?} module={} builtin={:?} mono={:?} in={:?} span={:?}",
                            func.name,
                            func.module_source,
                            func.intrinsic(),
                            func.monomorph_info,
                            self.tir_func.name,
                            expr.span
                        )
                    })
                }
            }
            ExprKind::StructLiteral { fields, .. } => {
                let wir_type = self.ctx.type_id_to_wir_type(self.type_table, expr.type_id);
                let WirType::Ref { type_id, .. } = wir_type else {
                    let resolved = self.type_table.get(expr.type_id);
                    panic!(
                        "[WIR] StructLiteral expected Ref WirType, got {wir_type:?} (type_id={:?}, resolved={:?})",
                        expr.type_id, resolved
                    );
                };
                let values: Vec<Operand> = fields.iter().map(|f| f.value).collect();
                let value_block = self.prelude_block_holds(expr.type_id, false);
                let (prelude, field_instrs) =
                    self.translate_args_erasing_unit(&values, value_block);
                let field_instrs = self.as_slots(field_instrs, &values, &type_id);
                let new = self.struct_new(type_id, field_instrs);
                self.wrap_call_with_prelude(prelude, new, expr.type_id, false)
            }

            ExprKind::FieldAccess { .. } => {
                let (held, slot_ty) = self.translate_field_held(expr_id);
                self.read_slot(held, &slot_ty, expr.type_id)
            }

            ExprKind::Assign { target, value } => {
                let (target, value) = (*target, *value);
                // The place runs before the stored value.
                if let Some(place) = self.diverging_layout_operand(&arena.exprs[target].kind) {
                    return self.translate_operand(place);
                }
                let val = self.translate_operand(value);
                match &arena.exprs[target].kind {
                    ExprKind::Local { index, .. } => {
                        if self.is_stackless_type(arena.exprs[target].type_id) {
                            return val;
                        }
                        // If the value is a LocalSet from nested chained assignment
                        // (e.g., `h = i = 42`), convert it to LocalTee so it leaves
                        // the assigned value on the stack for the outer assignment.
                        let val = match val {
                            WirInstr::LocalSet { local, value } => {
                                WirInstr::LocalTee { local, value }
                            }
                            other => other,
                        };
                        // Value-copy wrappers for Assign targets are inserted by the
                        // TIR `lower::plan::value_copy` pass; no WIR-level wrapping here.
                        local_set(self.local_id(*index), val)
                    }
                    ExprKind::FieldAccess { expr: receiver, .. }
                        if self.is_stackless_type(arena.exprs[target].type_id) =>
                    {
                        // Neither side leaves a value, so both run for their
                        // effects alone and the receiver's reference is dropped.
                        let recv = self.translate_operand(*receiver);
                        WirInstr::Seq(vec![val, WirInstr::Drop(Box::new(recv))])
                    }
                    ExprKind::FieldAccess {
                        expr: receiver,
                        field_name,
                        ..
                    } => {
                        let receiver = *receiver;
                        let recv = self.translate_operand(receiver);
                        let wir_type = self
                            .ctx
                            .type_id_to_wir_type(self.type_table, self.operand_type_id(receiver));
                        let WirType::Ref { type_id, .. } = wir_type else {
                            panic!(
                                "[WIR] FieldAccess assignment expected Ref receiver, got {wir_type:?} (field={field_name}, type_id={:?})",
                                self.operand_type_id(receiver)
                            );
                        };
                        let target_type = arena.exprs[target].type_id;
                        let field = self.field_index(&type_id, field_name);
                        let slot_ty = self.struct_field_wir_type(&type_id, field);
                        match self.held_box(&slot_ty, target_type) {
                            Some(field_box) => {
                                self.store_boxed_field(type_id, field, [recv, val], field_box)
                            }
                            None => self.struct_set(type_id, field, recv, val),
                        }
                    }
                    ExprKind::Index {
                        expr: array_expr,
                        index: index_expr,
                    } => self.translate_index_assign(*array_expr, *index_expr, val),
                    ExprKind::Unary {
                        op: NirUnaryOp::Deref,
                        expr: ref_expr,
                    } => self.translate_deref_assign(*ref_expr, val),
                    other => panic!(
                        "[WIR] unhandled assignment target shape: {other:?} (type_id={:?})",
                        arena.exprs[target].type_id
                    ),
                }
            }

            ExprKind::Cast {
                expr: inner,
                target_type,
            } => {
                // Type casts become appropriate conversion instructions
                self.translate_cast(
                    *inner,
                    self.operand_type_id(*inner),
                    *target_type,
                    Narrowing::Wraps,
                )
            }

            ExprKind::If {
                condition,
                then_branch,
                else_branch,
            } => {
                let cond = self.translate_operand(*condition);
                let has_result = !self.is_stackless_type(expr.type_id);
                self.label_stack.push(LabelEntry::ANONYMOUS);
                let then_body = if has_result {
                    self.translate_stmts_as_value(&arena.blocks[*then_branch].stmts)
                } else {
                    self.translate_stmts(&arena.blocks[*then_branch].stmts)
                };
                let else_body = else_branch.as_ref().map(|b| {
                    if has_result {
                        self.translate_stmts_as_value(&arena.blocks[*b].stmts)
                    } else {
                        self.translate_stmts(&arena.blocks[*b].stmts)
                    }
                });
                self.label_stack.pop();
                let result_type = if has_result {
                    Some(self.ctx.type_id_to_wir_type(self.type_table, expr.type_id))
                } else {
                    None
                };
                WirInstr::If {
                    condition: Box::new(cond),
                    result: result_type,
                    then_body,
                    else_body,
                }
            }

            ExprKind::Match {
                expr: scrutinee,
                arms,
            } => self.translate_match(*scrutinee, arms, expr.type_id),

            ExprKind::Index {
                expr: array_expr,
                index: index_expr,
            } => self.translate_index(*array_expr, *index_expr),

            ExprKind::TupleLiteral { elements } => {
                // Lower to `struct.new` of the tuple struct type. The
                // multi-value-return Return-arm rewrite later unwraps
                // this back into a `Seq` of field initialisers when the
                // enclosing function has `ReturnAbi::MultiValue`; a
                // call-site destructure binds the results directly
                // (`try_emit_multi_value_let`, and
                // `pattern_match::try_bind_multivalue_builtin` for the
                // wide-integer builtins).
                let (type_id, prelude, fields) =
                    self.tuple_constructor_args(expr.type_id, elements);
                self.wrap_call_with_prelude(
                    prelude,
                    WirInstr::StructNew { type_id, fields },
                    expr.type_id,
                    false,
                )
            }

            ExprKind::ArrayLiteral { elements } => self.build_array_literal(expr.type_id, elements),

            ExprKind::Switch {
                scrutinee,
                min_value,
                table,
                arms,
                default,
            } => self.translate_switch(*scrutinee, *min_value, table, arms, *default, expr.type_id),

            ExprKind::VariantTag { expr: inner } => {
                // Get discriminant field from variant base type
                let inner = *inner;
                let val = self.translate_operand(inner);
                let wir_type = self
                    .ctx
                    .type_id_to_wir_type(self.type_table, self.operand_type_id(inner));
                if let WirType::Ref { type_id, .. } = wir_type {
                    WirInstr::StructGet {
                        type_id,
                        field: WirFieldIdx::VARIANT_DISCRIMINANT,
                        expr: Box::new(val),
                        result_ty: WirType::I32,
                    }
                } else {
                    // A plain `enum` lowers to a bare i32 discriminant (see
                    // `EnumConstruct` below), so the value already is the tag.
                    val
                }
            }
            ExprKind::VariantTest {
                expr: inner,
                case_index,
                case_name: _,
            } => self.translate_variant_test(*inner, *case_index),
            ExprKind::VariantPayload {
                expr: inner,
                case_index,
                payload_type,
            } => {
                // Extracting a stackless payload must yield nothing: the
                // `StructGet` would leave a value where the extraction sits in
                // statement position.
                if self.is_stackless_type(*payload_type) {
                    WirInstr::Nop
                } else {
                    self.translate_variant_payload(*inner, *case_index, *payload_type)
                }
            }
            ExprKind::VariantConstruct {
                variant_type,
                case_index,
                case_name,
                payload,
            } => self.translate_variant_construct(
                *variant_type,
                *case_index,
                case_name,
                *payload,
                expr.type_id,
            ),
            ExprKind::EnumConstruct { case_index, .. } => WirInstr::I32Const(*case_index as i32),

            ExprKind::CmRawCall { target, args, .. } => {
                // The core function takes and returns a resource as its handle.
                // One it takes as an `own` leaves its box zeroed, since the host
                // owns the handle from then on (WEP: Affine Types). The operands
                // are then evaluated in order before the call, so zeroing one
                // box precedes no operand written after it.
                // A guest value backing a box is no object of the host's: a
                // drop of one ends there, and any other call traps on it
                // (WEP: Guest-Backed Resources). A drop reads its box twice,
                // for the test and for the handle, so it spills it as an own
                // does, whether or not the end is taken by value.
                let drops = target
                    .canonical()
                    .is_some_and(CanonicalIntrinsic::ends_handle);
                let spills = drops || args.iter().any(|a| self.is_owned_handle_box(*a));
                let mut before = Vec::new();
                // Where the dropped box is spilled: what follows runs only
                // when no guest value backs it.
                let mut dropped_box = None;
                let translated_args: Vec<WirInstr> = args
                    .iter()
                    .map(|a| {
                        let arg = self.translate_operand(*a);
                        let type_id = self.operand_type_id(*a);
                        if !spills {
                            return if self.is_handle_box(type_id) {
                                self.host_handle_of(arg)
                            } else {
                                arg
                            };
                        }
                        let ty = self.wir_type(type_id);
                        let (spill, read) = self.spill(arg, ty, "cm_arg");
                        before.extend(spill);
                        if !self.is_handle_box(type_id) {
                            return read;
                        }
                        let host_handle = if drops {
                            assert!(dropped_box.is_none(), "a drop ends one handle");
                            dropped_box = Some((before.len(), read.clone()));
                            self.handle_of(read.clone())
                        } else {
                            self.host_handle_of(read.clone())
                        };
                        let (spill, handle) = self.spill(host_handle, WirType::I32, "cm_handle");
                        before.extend(spill);
                        if self.is_owned_handle_box(*a) {
                            before.push(self.zero_handle(read));
                        }
                        handle
                    })
                    .collect();
                let returns_handle = self.is_handle_box(expr.type_id);
                let import_name = target.import_name();
                // The core import is the canonical's to type, not the call
                // site's: a cancel answers with the `u32` its copy ended on
                // where the declaring signature states no result. One binding
                // both types the import and drops the value it returns.
                let discards_result = expr.type_id == TypeTable::UNIT
                    && target
                        .canonical()
                        .is_some_and(CanonicalIntrinsic::returns_discarded_result);
                // Look up in WASI imports (registered by register_imports from TIR imports)
                let func_id = if let Some(func_id) = self
                    .ctx
                    .func_map
                    .get(&MangledName::wasi_import(&import_name))
                {
                    func_id.clone()
                } else {
                    // Not pre-registered — lazily register as a canonical intrinsic.
                    // This handles canonical imports (e.g., "task-return") that may not
                    // be in TIR imports but are needed by CM binding synthesis.
                    let Some(intrinsic) = target.canonical() else {
                        panic!("unregistered WASI import: {import_name}");
                    };
                    let params: Vec<WirType> = args
                        .iter()
                        .map(|a| self.core_wir_type(self.operand_type_id(*a)))
                        .collect();
                    let mut results = if self.type_table.is_stackless(expr.type_id) {
                        vec![]
                    } else {
                        vec![self.core_wir_type(expr.type_id)]
                    };
                    if discards_result {
                        assert!(results.is_empty(), "a UNIT call declares no result");
                        results.push(WirType::I32);
                    }
                    self.ctx
                        .ensure_canonical(intrinsic.clone(), params, results)
                };
                let call = WirInstr::Call {
                    func_id,
                    args: translated_args,
                };
                let call = if discards_result {
                    WirInstr::Drop(Box::new(call))
                } else if returns_handle {
                    self.handle_box_of(call)
                } else {
                    call
                };
                if let Some((spilled, dropped)) = dropped_box {
                    let mut ends_host_handle = before.split_off(spilled);
                    ends_host_handle.push(call);
                    before.push(WirInstr::If {
                        condition: Box::new(self.is_backed_box(dropped)),
                        result: None,
                        then_body: Vec::new(),
                        else_body: Some(ends_host_handle),
                    });
                    WirInstr::Seq(before)
                } else if before.is_empty() {
                    call
                } else {
                    before.push(call);
                    WirInstr::Seq(before)
                }
            }

            ExprKind::IndirectCall { callee, args, .. } => {
                self.translate_indirect_call(*callee, args, expr.type_id)
            }
            ExprKind::ClosureToCanonical {
                functor,
                functor_id,
                target_fn_type,
                closure_module,
            } => self.translate_closure_to_canonical(
                *functor,
                *functor_id,
                *target_fn_type,
                closure_module,
            ),

            ExprKind::LabeledBlock { label, block, .. } => {
                let has_result = !self.is_stackless_type(expr.type_id);
                // A Wasm block only earns its keep as a `br` target. Where
                // nothing breaks to the label — every synthesized block, and a
                // written one whose `break` a pass removed — the statements
                // are a plain sequence.
                //
                // `compute_break_depth` reads a `br`'s relative depth off the
                // stack position, so an entry pushed for a block we do not emit
                // would deepen every `br` under it by one. Nothing names this
                // label, so leaving it off the stack loses no target.
                let targeted = arena.breaks_to(NodeRef::Block(*block), label);
                if targeted {
                    self.label_stack.push(LabelEntry {
                        label: Some(label.clone()),
                        is_loop_break: false,
                        is_loop_continue: false,
                        split_into: None,
                    });
                }
                let body = if has_result {
                    self.translate_stmts_as_value(&arena.blocks[*block].stmts)
                } else {
                    self.translate_stmts(&arena.blocks[*block].stmts)
                };
                if !targeted {
                    return WirInstr::Seq(body);
                }
                self.label_stack.pop();
                WirInstr::Block {
                    label: Some(label.clone()),
                    result: has_result
                        .then(|| self.ctx.type_id_to_wir_type(self.type_table, expr.type_id)),
                    body,
                }
            }
        }
    }

    /// Compute the `br` depth for a break statement.
    ///
    /// For labeled break: finds the block with the matching label.
    /// For unlabeled break: finds the outer block wrapping the innermost loop.
    fn compute_break_depth(&self, label: Option<&str>) -> u32 {
        for (i, entry) in self.label_stack.iter().rev().enumerate() {
            if let Some(target_label) = label {
                if entry.label.as_deref() == Some(target_label) {
                    return u32::try_from(i).unwrap();
                }
            } else if entry.is_loop_break {
                return u32::try_from(i).unwrap();
            }
        }
        // Semantic analysis rejects a `break` with no enclosing loop or with an
        // unknown label, so the target is always on the stack. Depth 0 instead
        // would branch out of whatever block happens to be innermost.
        panic!(
            "[WIR] `break` in `{}` has no target block on the label stack (label={label:?})",
            self.tir_func.name
        )
    }

    /// Compute the `br` depth for a continue statement.
    ///
    /// Finds the innermost loop instruction in the label stack.
    fn compute_continue_depth(&self) -> u32 {
        for (i, entry) in self.label_stack.iter().rev().enumerate() {
            if entry.is_loop_continue {
                return u32::try_from(i).unwrap();
            }
        }
        // See `compute_break_depth`: a `continue` outside a loop never gets here.
        panic!(
            "[WIR] `continue` in `{}` has no enclosing loop on the label stack",
            self.tir_func.name
        )
    }
}

/// Turn every leaf that builds the aggregate into a `Return` of the N fields,
/// so a `ReturnAbi::MultiValue` function pushes them instead of a heap struct.
///
/// Reports whether every path now transfers control itself; see [`lifted`],
/// which is how a caller runs this without having to keep a `false`.
fn lift_leaves_to_returns(expr: &mut WirInstr) -> bool {
    match expr {
        WirInstr::StructNew { fields, .. } => {
            let fields = std::mem::take(fields);
            *expr = WirInstr::Return {
                value: Some(Box::new(WirInstr::Seq(fields))),
            };
            true
        }
        WirInstr::Seq(items) => items.last_mut().is_some_and(lift_leaves_to_returns),
        WirInstr::If {
            then_body,
            else_body,
            result,
            ..
        } => {
            // Branches now Return directly; the If no longer produces a value.
            *result = None;
            let then_lifted = then_body.last_mut().is_some_and(lift_leaves_to_returns);
            let else_lifted = else_body
                .as_mut()
                .and_then(|eb| eb.last_mut())
                .is_some_and(lift_leaves_to_returns);
            then_lifted && else_lifted
        }
        WirInstr::Block { body, result, .. } => {
            if result.is_none() {
                return true;
            }
            let reached_every_exit = return_every_exit(body, 0, Tail::IsResult);
            if reached_every_exit {
                *result = None;
            }
            reached_every_exit
        }
        // A tail that already yields the N results — a call to a callee under
        // this same ABI (`multi_value_return`'s tail-call rule). The branch it
        // sits in has had its result type cleared, so without a `Return` its
        // results are left on the stack at the end of the block.
        WirInstr::Call { .. } => {
            let value = std::mem::replace(expr, WirInstr::Nop);
            *expr = WirInstr::Return {
                value: Some(Box::new(value)),
            };
            true
        }
        // A tail that already terminates carries no value and needs no lift;
        // wrapping one would build `Return { value: Unreachable }`, a `Return`
        // whose operand leaves nothing on the stack. Anything else yields
        // something that is not the N results.
        other => other.ends_with_terminator(),
    }
}

/// [`lift_leaves_to_returns`] on a copy, kept only when it reached every path.
///
/// The rewrite descends as it goes, so a value it cannot finish has to be left
/// exactly as it was: the exit stays an exit, and the block keeps the result
/// type it was built with.
fn lifted(value: &mut WirInstr) -> bool {
    let mut trial = value.clone();
    if !lift_leaves_to_returns(&mut trial) {
        return false;
    }
    *value = trial;
    true
}

/// Where the last instruction of a list ends up: yielding the block's result, or
/// feeding whatever operand it was written for.
#[derive(Clone, Copy, PartialEq)]
enum Tail {
    IsResult,
    IsOperand,
}

/// Turn every exit to `target_depth` into a `Return` of its N fields, and
/// report whether it reached all of them — the caller drops the block's result
/// type on that answer.
///
/// Only `Block`, `Loop` and `If` bodies open a Wasm label. Every other child an
/// instruction carries rides at the enclosing depth, `let x = f()?` lowering to
/// `LocalSet { value: If { … } }` among them. Their fall-through tails feed the
/// operand rather than the block, so only a `Br` in them becomes a `Return`.
fn return_every_exit(instrs: &mut [WirInstr], target_depth: u32, tail: Tail) -> bool {
    fn exits_to_target(instr: &WirInstr, target_depth: u32) -> bool {
        match instr {
            WirInstr::Br { depth } => *depth == target_depth,
            WirInstr::Block { body, .. } | WirInstr::Loop { body, .. } => {
                body.iter().any(|i| exits_to_target(i, target_depth + 1))
            }
            WirInstr::If {
                condition,
                then_body,
                else_body,
                ..
            } => {
                exits_to_target(condition, target_depth)
                    || then_body
                        .iter()
                        .any(|i| exits_to_target(i, target_depth + 1))
                    || else_body
                        .as_ref()
                        .is_some_and(|eb| eb.iter().any(|i| exits_to_target(i, target_depth + 1)))
            }
            other => other.any_child(|child| exits_to_target(child, target_depth)),
        }
    }

    /// An exit written as the value and the `Br` side by side.
    fn br_follows(instrs: &[WirInstr], i: usize, target_depth: u32) -> bool {
        instrs
            .get(i + 1)
            .is_some_and(|next| matches!(next, WirInstr::Br { depth } if *depth == target_depth))
    }

    /// An exit written as one `Seq` ending in the value and the `Br`.
    fn exit_as_seq(instr: &WirInstr, target_depth: u32) -> bool {
        let WirInstr::Seq(seq) = instr else {
            return false;
        };
        seq.len() >= 2
            && matches!(seq.last(), Some(WirInstr::Br { depth }) if *depth == target_depth)
    }

    /// Lift the value such a `Seq` carries and drop the `Br` it ends with.
    fn lift_seq_exit(instr: &mut WirInstr) -> bool {
        let WirInstr::Seq(seq) = instr else {
            return false;
        };
        let value = seq.len() - 2;
        if !lifted(&mut seq[value]) {
            return false;
        }
        seq.pop();
        true
    }

    let mut all_rewritten = true;
    let mut i = 0;
    while i < instrs.len() {
        // The value an exit carries can exit to the same target itself, and
        // that one the lift has not rewritten — so it is still counted.
        if br_follows(instrs, i, target_depth) && lifted(&mut instrs[i]) {
            instrs[i + 1] = WirInstr::Nop;
            all_rewritten &= !exits_to_target(&instrs[i], target_depth);
            i += 2;
            continue;
        }
        if exit_as_seq(&instrs[i], target_depth) && lift_seq_exit(&mut instrs[i]) {
            all_rewritten &= !exits_to_target(&instrs[i], target_depth);
            i += 1;
            continue;
        }
        let one_deeper = target_depth + 1;
        let inherited = if tail == Tail::IsResult && i + 1 == instrs.len() {
            Tail::IsResult
        } else {
            Tail::IsOperand
        };
        match &mut instrs[i] {
            WirInstr::Block { body, .. } | WirInstr::Loop { body, .. } => {
                return_every_exit(body, one_deeper, inherited);
            }
            WirInstr::If {
                condition,
                then_body,
                else_body,
                ..
            } => {
                return_every_exit(
                    std::slice::from_mut(condition.as_mut()),
                    target_depth,
                    Tail::IsOperand,
                );
                return_every_exit(then_body, one_deeper, inherited);
                if let Some(eb) = else_body {
                    return_every_exit(eb, one_deeper, inherited);
                }
            }
            WirInstr::Seq(body) => {
                return_every_exit(body, target_depth, inherited);
            }
            other => {
                other.for_each_child_mut(&mut |child| {
                    return_every_exit(std::slice::from_mut(child), target_depth, Tail::IsOperand);
                });
            }
        }
        // Ask after rewriting, never before: a rewritten exit is a `Return`, so
        // what `exits_to_target` still finds is exactly an exit the walk could
        // not reach — and the block must keep its result type for it. Asking
        // first reported every `if` holding an exit as unrewritten, even the
        // ones the recursion below had just converted.
        all_rewritten &= !exits_to_target(&instrs[i], target_depth);
        i += 1;
    }

    // A tail that leaves nothing on the stack has no aggregate to lift — the
    // `Nop` a rewritten exit leaves behind, or a store the block ends with.
    if tail == Tail::IsResult
        && let Some(last) = instrs.last_mut()
        && last.produces_stack_value()
    {
        all_rewritten &= lifted(last);
    }
    all_rewritten
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn param_names_agree_with_the_body() {
        // `e` at index 2 suffixes to `e_2`, which a third parameter spells
        // literally.
        let params = [
            param_named("e", 0),
            param_named("e_2", 1),
            param_named("e", 2),
        ];
        let resolved = resolve_param_names(&params);
        let unique: IndexSet<&str> = resolved.values().map(String::as_str).collect();
        assert_eq!(
            unique.len(),
            resolved.len(),
            "parameter names must be unique: {resolved:?}"
        );

        let raw: IndexMap<u32, String> = params
            .iter()
            .map(|p| (p.local_index, p.name.clone()))
            .collect();
        assert_eq!(resolve_local_names(&raw, &params), resolved);
    }

    #[test]
    fn a_body_local_past_the_parameters_is_declared() {
        assert_declares_a_local(2, 2, false, &WirType::I32);
    }

    #[test]
    #[should_panic(expected = "parameter")]
    fn a_parameter_with_no_local_of_its_own_is_never_declared() {
        assert_declares_a_local(1, 2, false, &WirType::I32);
    }

    #[test]
    #[should_panic(expected = "split")]
    fn a_split_local_is_never_declared_whole() {
        assert_declares_a_local(2, 2, true, &WirType::I32);
    }

    #[test]
    #[should_panic(expected = "unit")]
    fn a_unit_local_is_never_declared() {
        assert_declares_a_local(2, 2, false, &WirType::Unit);
    }

    fn param_named(name: &str, local_index: u32) -> NirParam {
        NirParam {
            name: name.to_string(),
            type_id: TypeId(0),
            local_index,
            is_mut: false,
            is_mut_ref: false,
            span: Span::default(),
            param_abi: nir::ParamAbi::default(),
        }
    }

    #[test]
    fn resolve_local_names_are_globally_unique() {
        // Two `e` locals force the `_{idx}` suffix (`e` at index 2 -> `e_2`),
        // which must not collide with a distinct local literally named `e_2`:
        // a dump would show the two as one local.
        let mut raw: IndexMap<u32, String> = IndexMap::default();
        raw.insert(2, "e".to_string());
        raw.insert(5, "e".to_string());
        raw.insert(10, "e_2".to_string());
        let out = resolve_local_names(&raw, &[]);
        let unique: IndexSet<&str> = out.values().map(String::as_str).collect();
        assert_eq!(
            unique.len(),
            out.len(),
            "resolved names must be unique: {out:?}"
        );
    }
}
