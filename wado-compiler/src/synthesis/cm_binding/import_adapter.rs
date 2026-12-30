//! Import-side CM adapters: one TIR function per referenced import, calling it
//! through the flat CM ABI. A sync import returns the lifted result, an async one an `AsyncCall<T>`.

use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;

use crate::ast::Type;
use crate::component_model::{CmFunctionInfo, CmInterfaceRegistry, EMPTY_TUPLE_AT_BOUNDARY};
use crate::hashmap::IndexSet;
use crate::module_source::{ModuleSource, ModuleSourceInterner};
use crate::name::{minted_name, minted_what};
use crate::tir::{
    EffectRef, FunctionKind, InlineHint, TirBinaryOp, TirBlock, TirExpr, TirExprKind, TirFunction,
    TirLocal, TirParam, TirStmt, TypeId, field_access,
};
use crate::type_table::TypeTable;

use crate::synthesis::common::{
    alloc_local, assign, binary, block, break_stmt, builtin_call, case_chain, cast, cm_raw_call,
    convert, deref_expr, expr_stmt, handle_in_memory, i32_const, if_stmt, internal_call,
    is_affine_resource, let_mut_stmt, let_stmt, linear_alloc, linear_free, local_ref, loop_stmt,
    option_none, option_some, return_stmt, split_packed_ptr_len, struct_literal, synth_param,
    synth_span,
};

use super::cm_free::{FlatSlot, cm_shape, synthesize_free_cm_flat, synthesize_free_cm_value};
use super::lift::{lift_variant_from_disc, materialize_if_needed, synthesize_lift};
use super::lower::{
    buffer_bytes, list_element, list_len, synthesize_flatten_value_to_flat_args,
    synthesize_lower_wasi_type_to_memory,
};
use super::types::{
    CmStdlibNames, LiftContext, LowerContext, binary_add, cm_layout_i32, cm_param_store_plan,
    cm_type_to_type_id, cm_val_type_from_type_id, cm_val_type_to_type_id, flat_load_op,
    flat_store_op, flatten_param_type, needs_flat_result_lifting,
};
use crate::ast::Visibility;
use crate::cm_abi::{CmValType, layout_tuple_with_registry};
use crate::compiler_item::{CompilerItem, ListViewField};
use crate::component_model::{cm_layout_with_registry, cm_return_needs_outptr};

/// Functions produced by [`synthesize_adapter`] for a single WASI import:
/// the user-visible `$cm_binding__*` adapter, plus any auxiliaries (for
/// async imports, the `$cm_lift__*` function the adapter's `AsyncCall<T>`
/// dispatches through).
pub(super) struct AdapterArtifacts {
    pub adapter: Rc<RefCell<TirFunction>>,
    pub auxiliary: Vec<Rc<RefCell<TirFunction>>>,
}

/// Lift the bare discriminant a flat `Result` returns as.
/// A payload takes a flat slot of its own, so only `Result<(), ()>` is flat.
fn synthesize_lift_flat_result(
    ty: &Type,
    disc_expr: TirExpr,
    result_type_id: TypeId,
    ctx: &LiftContext<'_>,
) -> TirExpr {
    assert!(
        matches!(ty, Type::Generic(g) if g.args.iter().all(Type::is_unit)),
        "a flat `Result` carries no payload, got {ty:?}"
    );
    let case = |item| {
        let (case_name, case_index) = {
            let tt = ctx.type_table.borrow();
            let (_, _, name, index) = tt.compiler_items().require_variant_case(item);
            (name.to_string(), index)
        };
        let construct = TirExpr::new(
            TirExprKind::VariantConstruct {
                variant_type: result_type_id,
                case_index,
                case_name,
                payload: None,
            },
            result_type_id,
            synth_span(),
        );
        block(vec![expr_stmt(construct)])
    };
    case_chain(
        || disc_expr.clone(),
        vec![
            (0, case(CompilerItem::ResultOk)),
            (1, case(CompilerItem::ResultErr)),
        ],
        result_type_id,
    )
}

/// Create a `TirFunction` with default metadata fields.
pub(super) fn make_binding_function(
    name: String,
    params: Vec<TirParam>,
    return_type: TypeId,
    body: TirBlock,
    local_count: u32,
    locals: Vec<TirLocal>,
) -> Rc<RefCell<TirFunction>> {
    Rc::new(RefCell::new(TirFunction {
        module_source: ModuleSource::default(),
        name,
        def_id: None,
        visibility: Visibility::Private,
        is_export: false,
        is_async: false,
        type_params: vec![],
        impl_type_params: vec![],
        effect_params: Vec::new(),
        impl_effect_params: Vec::new(),
        impl_origin: None,
        monomorph_info: None,
        method_info: None,
        params,
        return_type,
        task_return_type: None,
        effects: vec![],
        immediates: vec![],
        declared: None,
        body: Some(body),
        span: synth_span(),
        local_count,
        locals,
        address_taken_locals: IndexSet::default(),
        is_cm_binding: true,
        is_cm_export: false,
        inline_hint: InlineHint::Auto,
        compiler_item: None,
        optimizer_callee: None,
        export_name: None,
        allocator_tag: None,
        kind: FunctionKind::Regular,
    }))
}

/// Map a WASI return type to the flat return `TypeId` for the binding.
/// Sync functions with outptr return void from the raw call itself.
fn wasi_return_type_id(
    func_info: &CmFunctionInfo,
    cm_interface_registry: &CmInterfaceRegistry,
) -> TypeId {
    // Truly async imports (e.g., Client::send) use canon lower async and
    // return a subtask handle. Non-async imports with stream/future params
    // use sync lower (handles passed as i32, results returned directly).
    let needs_async_lower = func_info.is_async;
    if needs_async_lower {
        // Async canon lower: raw call returns subtask handle (i32)
        TypeTable::I32
    } else {
        let needs_outptr = func_info
            .return_type
            .as_ref()
            .is_some_and(|rt| cm_return_needs_outptr(rt, cm_interface_registry));
        if needs_outptr {
            // Raw call returns void; the result is read from the outptr.
            TypeTable::UNIT
        } else if let Some(ty) = &func_info.return_type {
            // Flat return: `needs_outptr` is false, so `cm_flatten` yields at
            // most one value — a record flattening to `[i64]` resolves to `i64`,
            // not a blanket `i32`.
            match cm_interface_registry.cm_flatten(ty).first().copied() {
                Some(vt) => cm_val_type_to_type_id(vt),
                None => TypeTable::UNIT,
            }
        } else {
            TypeTable::UNIT
        }
    }
}

/// Synthesise the per-import CM lift function for an async import. Body
/// is built from `func_info.return_type` via [`synthesize_lift`] — the
/// same helper sync imports use, so generic calls inside (e.g.
/// `List::with_capacity`) are visible to the monomorphizer.
fn synthesize_async_lift_function(
    name: String,
    func_info: &CmFunctionInfo,
    inner_type_id: TypeId,
    cm_interface_registry: &CmInterfaceRegistry,
    type_table: &RefCell<TypeTable>,
    interner: &RefCell<ModuleSourceInterner>,
) -> Rc<RefCell<TirFunction>> {
    let mut next_local: u32 = 0;
    let mut locals: Vec<TirLocal> = Vec::new();
    let mut body_stmts: Vec<TirStmt> = Vec::new();

    let outptr_local = next_local;
    locals.push(TirLocal::synth(outptr_local, TypeTable::I32, false));
    next_local += 1;
    let params = vec![synth_param("$outptr", outptr_local, TypeTable::I32)];

    let lifted = if let Some(return_type) = &func_info.return_type {
        let resolved = cm_interface_registry.value_type(return_type);
        let lift_ctx = LiftContext {
            cm_interface_registry,
            type_table,
            interner,
        };
        let lifted = synthesize_lift(
            &resolved,
            local_ref(outptr_local, "$outptr", TypeTable::I32),
            &mut next_local,
            &mut body_stmts,
            &mut locals,
            &lift_ctx,
        );
        materialize_if_needed(lifted, &mut next_local, &mut body_stmts, &mut locals)
    } else {
        TirExpr::new(TirExprKind::Unit, TypeTable::UNIT, synth_span())
    };
    body_stmts.push(return_stmt(Some(lifted)));

    make_binding_function(
        name,
        params,
        inner_type_id,
        block(body_stmts),
        next_local,
        locals,
    )
}

/// The `Option<Subtask>` type an `AsyncCall` holds its subtask as.
fn optional_subtask_type(type_table: &RefCell<TypeTable>) -> TypeId {
    let mut tt = type_table.borrow_mut();
    let subtask = tt.make_subtask();
    tt.make_option(subtask)
}

/// The `None` an `AsyncCall` holds where no subtask is in flight.
fn no_subtask(type_table: &RefCell<TypeTable>) -> TirExpr {
    let option_type = optional_subtask_type(type_table);
    option_none(option_type, type_table.borrow().compiler_items())
}

/// The `Option<WaitableSet>` type an `AsyncCall` holds its set as.
fn optional_set_type(type_table: &RefCell<TypeTable>) -> TypeId {
    let mut tt = type_table.borrow_mut();
    let set = tt.make_waitable_set();
    tt.make_option(set)
}

/// The `None` an `AsyncCall` holds where no subtask waits through a set.
fn no_set(type_table: &RefCell<TypeTable>) -> TirExpr {
    let option_type = optional_set_type(type_table);
    option_none(option_type, type_table.borrow().compiler_items())
}

/// The subtask a packed `(subtask_handle << 4) | status` names, lifted, with
/// the set it waits through; both None where the call completed synchronously
/// and the handle is 0.
fn lift_subtask(
    type_table: &RefCell<TypeTable>,
    packed: TirExpr,
    next_local: &mut u32,
    locals: &mut Vec<TirLocal>,
    stmts: &mut Vec<TirStmt>,
) -> (TirExpr, TirExpr) {
    let option_type = optional_subtask_type(type_table);
    let subtask_type = type_table.borrow_mut().make_subtask();
    let handle_local = alloc_local(next_local, locals, TypeTable::I32);
    let upper = binary(
        TirBinaryOp::Shr,
        convert(packed, TypeTable::U32),
        convert(i32_const(4), TypeTable::U32),
        TypeTable::U32,
    );
    stmts.push(let_stmt(
        "$subtask_handle",
        handle_local,
        TypeTable::I32,
        convert(upper, TypeTable::I32),
    ));
    let handle = || local_ref(handle_local, "$subtask_handle", TypeTable::I32);
    let result_local = alloc_local(next_local, locals, option_type);
    let (none, some) = {
        let tt = type_table.borrow();
        (
            option_none(option_type, tt.compiler_items()),
            option_some(
                cast(&tt, handle(), subtask_type),
                option_type,
                tt.compiler_items(),
            ),
        )
    };
    let result = || local_ref(result_local, "$subtask", option_type);
    stmts.push(let_mut_stmt("$subtask", result_local, option_type, none));
    stmts.push(if_stmt(
        binary(TirBinaryOp::NotEq, handle(), i32_const(0), TypeTable::BOOL),
        block(vec![expr_stmt(assign(result(), some))]),
        None,
    ));
    let set = internal_call(
        CompilerItem::CmCallSet.attr_name(),
        vec![handle()],
        optional_set_type(type_table),
    );
    (result(), set)
}

/// The `Option<ResultBuffer>` an `AsyncCall` holds: `Some(ResultBuffer { ptr,
/// size, align })`, or None for a call that returns nothing.
fn result_buffer(type_table: &RefCell<TypeTable>, ptr: TirExpr, size: u32, align: u32) -> TirExpr {
    let mut tt = type_table.borrow_mut();
    let buffer_type = tt.make_result_buffer();
    let option_type = tt.make_option(buffer_type);
    if size == 0 {
        return option_none(option_type, tt.compiler_items());
    }
    let buffer = struct_literal(
        buffer_type,
        "ResultBuffer",
        [ptr, i32_const(size as i32), i32_const(align as i32)],
    );
    option_some(buffer, option_type, tt.compiler_items())
}

/// The `Option<ArgBuffer>` an `AsyncCall` holds: `Some(ArgBuffer { ptr,
/// release })` for a `record`, or None.
fn arg_buffer(type_table: &RefCell<TypeTable>, record: Option<(TirExpr, TirExpr)>) -> TirExpr {
    let mut tt = type_table.borrow_mut();
    let buffer_type = tt.make_arg_buffer();
    let option_type = tt.make_option(buffer_type);
    let Some((ptr, release)) = record else {
        return option_none(option_type, tt.compiler_items());
    };
    let buffer = struct_literal(buffer_type, "ArgBuffer", [ptr, release]);
    option_some(buffer, option_type, tt.compiler_items())
}

/// The `Option<ExternObject>` an `AsyncCall` holds: the promise an `async`
/// web import answered, or None.
fn optional_promise(type_table: &RefCell<TypeTable>, promise: Option<TirExpr>) -> TirExpr {
    let mut tt = type_table.borrow_mut();
    let extern_object = tt.make_extern_object();
    let option_type = tt.make_option(extern_object);
    match promise {
        Some(promise) => option_some(promise, option_type, tt.compiler_items()),
        None => option_none(option_type, tt.compiler_items()),
    }
}

/// Build the `AsyncCall<T>` struct literal returned by async import paths.
/// Field order and indices mirror the stdlib `AsyncCall` declaration.
fn make_async_call_literal(
    async_call_type: TypeId,
    subtask: TirExpr,
    set: TirExpr,
    buffer: TirExpr,
    lift: TirExpr,
    args: TirExpr,
    promise: TirExpr,
) -> TirExpr {
    struct_literal(
        async_call_type,
        "AsyncCall",
        [subtask, set, buffer, lift, args, promise],
    )
}

/// What the raw call of an `async` import answers, for its `AsyncCall` to hold.
#[derive(Clone, Copy)]
enum Pending {
    /// A packed `(subtask_handle << 4) | status`.
    Subtask,
    /// A promise of the host's, as an `externref`.
    Promise,
}

fn synthesize_async_wrap_function(
    name: String,
    func_info: &CmFunctionInfo,
    inner_type_id: TypeId,
    subtask_type: TypeId,
    outptr_size: u32,
    outptr_align: u32,
    lift_fn_ref: TirExpr,
    ctx: &LowerContext<'_>,
) -> Rc<RefCell<TirFunction>> {
    let mut next_local: u32 = 0;
    let mut locals: Vec<TirLocal> = Vec::new();
    let mut body_stmts: Vec<TirStmt> = Vec::new();

    let mut params: Vec<TirParam> = Vec::new();
    let value_local: Option<u32> = if inner_type_id == TypeTable::UNIT {
        None
    } else {
        let vl = next_local;
        locals.push(TirLocal::synth(vl, inner_type_id, false));
        next_local += 1;
        params.push(synth_param("$value", vl, inner_type_id));
        Some(vl)
    };

    let outptr_expr = if outptr_size > 0 {
        let value_local =
            value_local.expect("outptr_size > 0 implies a non-unit result value to lower");
        let outptr_local = next_local;
        locals.push(TirLocal::synth(outptr_local, TypeTable::I32, false));
        next_local += 1;
        body_stmts.push(let_stmt(
            "$outptr",
            outptr_local,
            TypeTable::I32,
            linear_alloc(
                i32_const(outptr_align as i32),
                i32_const(outptr_size as i32),
            ),
        ));
        let return_type = func_info
            .return_type
            .as_ref()
            .expect("outptr_size > 0 implies a result type");
        body_stmts.extend(synthesize_lower_wasi_type_to_memory(
            return_type,
            local_ref(value_local, "$value", inner_type_id),
            local_ref(outptr_local, "$outptr", TypeTable::I32),
            &mut next_local,
            &mut locals,
            ctx,
        ));
        local_ref(outptr_local, "$outptr", TypeTable::I32)
    } else {
        i32_const(0)
    };

    let no_subtask = no_subtask(ctx.type_table);
    let buffer = result_buffer(ctx.type_table, outptr_expr, outptr_size, outptr_align);
    let no_args = arg_buffer(ctx.type_table, None);
    let no_promise = optional_promise(ctx.type_table, None);
    let completed = make_async_call_literal(
        subtask_type,
        no_subtask,
        no_set(ctx.type_table),
        buffer,
        lift_fn_ref,
        no_args,
        no_promise,
    );
    body_stmts.push(return_stmt(Some(completed)));

    make_binding_function(
        name,
        params,
        subtask_type,
        block(body_stmts),
        next_local,
        locals,
    )
}

/// Lift a CM record that flattens to a single core value. The value is spilled
/// into a scratch buffer and lifted from that canonical memory image (the sole
/// non-unit leaf sits at offset 0), then the buffer is freed once the result is
/// materialized.
fn lift_flat_struct_return(
    resolved: &Type,
    flat: CmValType,
    raw_call: TirExpr,
    raw_call_type: TypeId,
    next_local: &mut u32,
    body_stmts: &mut Vec<TirStmt>,
    locals: &mut Vec<TirLocal>,
    lift_ctx: &LiftContext<'_>,
) -> TirExpr {
    let store_op = flat_store_op(flat);
    let byte_width = match flat {
        CmValType::I32 | CmValType::F32 => 4,
        CmValType::I64 | CmValType::F64 => 8,
    };

    let flat_local = alloc_local(next_local, locals, raw_call_type);
    body_stmts.push(let_stmt("$flat", flat_local, raw_call_type, raw_call));

    let buf_local = alloc_local(next_local, locals, TypeTable::I32);
    body_stmts.push(let_stmt(
        "$flat_buf",
        buf_local,
        TypeTable::I32,
        linear_alloc(i32_const(byte_width), i32_const(byte_width)),
    ));
    body_stmts.push(expr_stmt(builtin_call(
        store_op,
        vec![
            local_ref(buf_local, "$flat_buf", TypeTable::I32),
            local_ref(flat_local, "$flat", raw_call_type),
        ],
        TypeTable::UNIT,
    )));

    let lifted = synthesize_lift(
        resolved,
        local_ref(buf_local, "$flat_buf", TypeTable::I32),
        next_local,
        body_stmts,
        locals,
        lift_ctx,
    );
    let lifted = materialize_if_needed(lifted, next_local, body_stmts, locals);

    body_stmts.push(linear_free(
        local_ref(buf_local, "$flat_buf", TypeTable::I32),
        i32_const(byte_width),
        i32_const(byte_width),
    ));

    lifted
}

/// Synthesize a CM binding function for a WASI import: it takes the WASI
/// function's parameter types, lowers them to the flat CM ABI, calls through
/// `CmRawCall`, and lifts the result back with `synthesize_lift` — inline, so no
/// per-type converters exist. An async import also gets a sibling
/// [`synthesize_async_lift_function`]; both come back in [`AdapterArtifacts`].
pub(super) fn synthesize_adapter(
    func_info: &CmFunctionInfo,
    cm_interface_registry: &CmInterfaceRegistry,
    type_table: &RefCell<TypeTable>,
    interner: &RefCell<ModuleSourceInterner>,
    effects: Vec<EffectRef>,
    entry_source: &ModuleSource,
) -> AdapterArtifacts {
    let lower_ctx = LowerContext {
        cm_interface_registry,
        type_table,
        names: CmStdlibNames::from_type_table(&type_table.borrow()),
    };
    let mut builder = AdapterBuilder {
        func_info,
        lower_ctx,
        interner,
        entry_source,
        next_local: 0,
        params: Vec::new(),
        locals: Vec::new(),
        body_stmts: Vec::new(),
        flat_args: Vec::new(),
        auxiliary: Vec::new(),
        params_in_buffer: false,
    };

    let plans = builder.plan_params();
    let answers_subtask = cm_interface_registry.answers_subtask(func_info);
    let answers_promise = cm_interface_registry.answers_promise(func_info);
    builder.params_in_buffer =
        cm_interface_registry.params_in_buffer(plans.iter().map(|plan| plan.ty), answers_subtask);
    let flat_ranges = builder.emit_param_lowering(&plans);

    let async_args = answers_subtask.then(|| builder.prepare_async_args(&plans, &flat_ranges));
    // A callee answering a value or a promise has read every argument by the
    // time it returns, so the buffers lowering them, the params buffer
    // included, are freed then.
    let sync_frees = if answers_subtask {
        Vec::new()
    } else if builder.params_in_buffer {
        let buf = builder.emit_indirect_params_buffer(&plans, None);
        buffered_arg_frees(
            &plans,
            &local_ref(buf.local, "$params_buf", TypeTable::I32),
            buf,
            builder.lower_ctx.cm_interface_registry,
            &mut builder.next_local,
            &mut builder.locals,
        )
    } else {
        builder.flat_arg_frees(&plans, &flat_ranges)
    };
    let sync_outptr = if func_info.is_async {
        None
    } else {
        builder.alloc_sync_outptr()
    };

    // A web import answers an extern handle, or an `Option` of one, as the one
    // `externref` it is in the guest: there is nothing to lift.
    let extern_ref_return = func_info
        .return_type
        .as_ref()
        .filter(|ty| !func_info.is_async && cm_interface_registry.extern_ref(ty).is_some())
        .map(|ty| builder.cm_type_id(ty));
    let raw_call_return_type = if answers_promise {
        type_table.borrow_mut().make_extern_object()
    } else {
        extern_ref_return.unwrap_or_else(|| wasi_return_type_id(func_info, cm_interface_registry))
    };
    let mut raw_call = cm_raw_call(
        func_info,
        std::mem::take(&mut builder.flat_args),
        raw_call_return_type,
    );
    if !sync_frees.is_empty() {
        raw_call = builder.released_after(raw_call, sync_frees);
    }

    let adapter_return_type = if let Some((async_outptr, args)) = async_args {
        builder.emit_async_result(raw_call, async_outptr, args, Pending::Subtask)
    } else if answers_promise {
        // The host writes the result only once `wait` hands it this buffer.
        let outptr = builder.alloc_async_outptr();
        let no_args = arg_buffer(type_table, None);
        builder.emit_async_result(raw_call, outptr, no_args, Pending::Promise)
    } else if let Some(outptr) = sync_outptr {
        builder.emit_outptr_result(raw_call, outptr)
    } else if let Some(handle_type) = extern_ref_return {
        builder.body_stmts.push(return_stmt(Some(raw_call)));
        handle_type
    } else if let Some(return_type) = &func_info.return_type {
        builder.emit_flat_result(raw_call, raw_call_return_type, return_type)
    } else {
        builder.body_stmts.push(expr_stmt(raw_call));
        TypeTable::UNIT
    };

    let binding = make_binding_function(
        func_info.binding_name(),
        builder.params,
        adapter_return_type,
        block(builder.body_stmts),
        builder.next_local,
        builder.locals,
    );
    binding.borrow_mut().effects.extend(effects);
    AdapterArtifacts {
        adapter: binding,
        auxiliary: builder.auxiliary,
    }
}

/// How one WASI parameter reaches the flat CM ABI call. Classified once per
/// parameter by [`classify_param`]; both the adapter's parameter list and the
/// lowering code derive from the resulting [`ParamPlan`].
#[derive(Clone, Copy)]
enum ParamLowering<'a> {
    /// Flattens to no slots: no adapter param, nothing to lower.
    Unit,
    /// String / List<u8>: a single placeholder param; the stdlib `helper`
    /// packs (ptr, len) into an i64 that is split into two flat args.
    PackedPtrLen { helper: CompilerItem },
    /// General List<T>: single placeholder param; elements are lowered into a
    /// realloc'd linear-memory buffer passed as (ptr, len).
    ListBuffer { elem: &'a Type },
    /// A `&ListView<T>` (see [`CmFunctionInfo::list_args`]), passed as the
    /// (ptr, len) of the block it views. The view frees what it copied where
    /// it drops.
    ListView { elem: &'a Type },
    /// Record, variant, option, result, tuple, or map: a single GC-ref param,
    /// flattened into flat slots or, on a params-buffer call, lowered there.
    Aggregate,
    /// Scalars/handles: flat params matching the CM ABI, forwarded unchanged.
    Direct,
}

/// Lowering plan for one WASI parameter. `first_param`/`param_count` locate
/// its adapter params (allocated during planning, so param locals stay
/// contiguous at indices [0..n-1] as Wasm requires).
struct ParamPlan<'a> {
    name: &'a str,
    ty: &'a Type,
    first_param: usize,
    param_count: usize,
    lowering: ParamLowering<'a>,
}

/// Whether the import adapter takes `ty` as one GC value, which the call site
/// passes through rather than flattening.
pub(super) fn is_gc_passthrough_param(ty: &Type, registry: &CmInterfaceRegistry) -> bool {
    !flatten_param_type(ty, registry).is_empty()
        && !matches!(classify_param(ty, registry), ParamLowering::Direct)
}

/// The `E` of the `List<E>` the registry records a list argument at.
fn list_elem(param_type: &Type) -> &Type {
    match param_type {
        Type::Generic(g) if g.args.len() == 1 => &g.args[0],
        other => unreachable!("a list argument is recorded as a `List<E>`, not {other:?}"),
    }
}

fn classify_param<'t>(param_type: &'t Type, registry: &CmInterfaceRegistry) -> ParamLowering<'t> {
    let item = registry.type_decls().item_of(param_type);
    match param_type {
        Type::Named(_) if item == Some(CompilerItem::String) => ParamLowering::PackedPtrLen {
            helper: CompilerItem::CmLowerString,
        },
        Type::Generic(g)
            if item == Some(CompilerItem::List)
                && matches!(&g.args[0], Type::Named(n) if n.name == "u8") =>
        {
            ParamLowering::PackedPtrLen {
                helper: CompilerItem::CmLowerArrayU8,
            }
        }
        Type::Generic(g) if item == Some(CompilerItem::List) => {
            ParamLowering::ListBuffer { elem: &g.args[0] }
        }
        Type::Named(n)
            if registry.source_interface(n).as_deref().is_some_and(|s| {
                registry.get_struct_fields_by_source(s, &n.name).is_some()
                    || registry.get_variant_cases_by_source(s, &n.name).is_some()
            }) =>
        {
            ParamLowering::Aggregate
        }
        Type::Generic(_)
            if let Some(CompilerItem::Option | CompilerItem::Result | CompilerItem::HashMap) =
                item =>
        {
            ParamLowering::Aggregate
        }
        Type::Tuple(elems) if !elems.is_empty() => ParamLowering::Aggregate,
        // Scalars, plain enums/flags, and resource handles are a single flat
        // param forwarded unchanged; likewise `&self`/`&mut self` receivers
        // and the stream and future handles, all i32. A `Named` here has
        // no registered struct/variant source (the arms above caught those),
        // so it is a scalar/enum/flags/resource — all Direct.
        Type::Named(_) | Type::Reference(_) | Type::MutReference(_) => ParamLowering::Direct,
        Type::Generic(_) if let Some(CompilerItem::Stream | CompilerItem::Future) = item => {
            ParamLowering::Direct
        }
        Type::Tuple(elems) if elems.is_empty() => unreachable!("{EMPTY_TUPLE_AT_BOUNDARY}"),
        other => panic!("unsupported param type shape for CM import lowering: {other:?}"),
    }
}

/// A realloc'd result buffer: the local holding its address plus the
/// allocation's size/align (needed again to free it or to embed it in an
/// `AsyncCall<T>`).
#[derive(Clone, Copy)]
struct OutptrBuffer {
    local: u32,
    size: u32,
    align: u32,
}

fn params_buf_addr(params_buf_local: u32, offset: u32) -> TirExpr {
    offset_addr(
        local_ref(params_buf_local, "$params_buf", TypeTable::I32),
        offset,
    )
}

fn offset_addr(base: TirExpr, offset: u32) -> TirExpr {
    if offset == 0 {
        base
    } else {
        binary_add(base, i32_const(offset as i32))
    }
}

/// Whether the caller frees the memory `plan`'s argument was lowered into once
/// the callee has read it. A view's block is the view's to free.
fn owns_lowered(plan: &ParamPlan<'_>, registry: &CmInterfaceRegistry) -> bool {
    !matches!(plan.lowering, ParamLowering::ListView { .. })
        && cm_shape(plan.ty, registry).owns_memory()
}

/// The frees of what the arguments in the params buffer at `base` own, then of
/// the buffer itself.
fn buffered_arg_frees(
    plans: &[ParamPlan<'_>],
    base: &TirExpr,
    buf: OutptrBuffer,
    registry: &CmInterfaceRegistry,
    next_local: &mut u32,
    locals: &mut Vec<TirLocal>,
) -> Vec<TirStmt> {
    let param_types: Vec<Type> = plans.iter().map(|plan| plan.ty.clone()).collect();
    let offsets = layout_tuple_with_registry(&param_types, registry).offsets;
    let mut frees = Vec::new();
    for (plan, offset) in plans.iter().zip(offsets) {
        if !owns_lowered(plan, registry) {
            continue;
        }
        frees.extend(synthesize_free_cm_value(
            &cm_shape(plan.ty, registry),
            &offset_addr(base.clone(), offset),
            next_local,
            locals,
        ));
    }
    frees.push(linear_free(
        base.clone(),
        i32_const(buf.size as i32),
        i32_const(buf.align as i32),
    ));
    frees
}

/// A record of flat slots, one per 8 bytes, which an async call's
/// `ArgBuffer` keeps the owning arguments' slots in.
const FLAT_RECORD_STRIDE: u32 = 8;

fn flat_record_bytes(slot_count: usize) -> i32 {
    slot_count as i32 * FLAT_RECORD_STRIDE as i32
}

/// Accumulates the adapter function under construction: locals, params, body
/// statements, the flat CM call args, and auxiliary sibling functions.
struct AdapterBuilder<'a> {
    func_info: &'a CmFunctionInfo,
    lower_ctx: LowerContext<'a>,
    interner: &'a RefCell<ModuleSourceInterner>,
    entry_source: &'a ModuleSource,
    next_local: u32,
    params: Vec<TirParam>,
    locals: Vec<TirLocal>,
    body_stmts: Vec<TirStmt>,
    flat_args: Vec<TirExpr>,
    auxiliary: Vec<Rc<RefCell<TirFunction>>>,
    /// See [`CmInterfaceRegistry::params_in_buffer`].
    params_in_buffer: bool,
}

impl<'a> AdapterBuilder<'a> {
    fn registry(&self) -> &'a CmInterfaceRegistry {
        self.lower_ctx.cm_interface_registry
    }

    fn lift_ctx(&self) -> LiftContext<'a> {
        LiftContext {
            cm_interface_registry: self.lower_ctx.cm_interface_registry,
            type_table: self.lower_ctx.type_table,
            interner: self.interner,
        }
    }

    fn cm_type_id(&self, ty: &Type) -> TypeId {
        let mut tt = self.lower_ctx.type_table.borrow_mut();
        cm_type_to_type_id(ty, &mut tt, self.lower_ctx.cm_interface_registry)
    }

    /// The Wado type of a parameter that is an affine resource, owned or
    /// borrowed: the adapter takes the resource's object, not its handle.
    fn affine_resource_param(&self, ty: &Type) -> Option<TypeId> {
        let held = self.cm_type_id(ty);
        is_affine_resource(&self.lower_ctx.type_table.borrow(), held).then_some(held)
    }

    fn push_param(&mut self, name: String, type_id: TypeId) {
        self.params
            .push(synth_param(&name, self.next_local, type_id));
        self.locals
            .push(TirLocal::synth(self.next_local, type_id, false));
        self.next_local += 1;
    }

    /// Classify every WASI parameter once and allocate its adapter params.
    /// String/List params get a single i32 placeholder (the body lowers them
    /// to flat CM args); records/variants/options/results/tuples get a single
    /// GC-ref param; everything else gets flat params matching the CM ABI.
    fn plan_params(&mut self) -> Vec<ParamPlan<'a>> {
        let func_info = self.func_info;
        let mut plans = Vec::with_capacity(func_info.params.len());
        for (index, (param_name, _, param_type)) in func_info.params.iter().enumerate() {
            let flat_tys = flatten_param_type(param_type, self.lower_ctx.cm_interface_registry);
            let lowering = if flat_tys.is_empty() {
                ParamLowering::Unit
            } else if func_info.list_args.contains(&index) {
                ParamLowering::ListView {
                    elem: list_elem(param_type),
                }
            } else {
                classify_param(param_type, self.lower_ctx.cm_interface_registry)
            };
            let first_param = self.params.len();
            match lowering {
                ParamLowering::Unit => {}
                ParamLowering::PackedPtrLen { .. } | ParamLowering::ListBuffer { .. } => {
                    self.push_param(param_name.clone(), TypeTable::I32);
                }
                ParamLowering::ListView { elem } => {
                    let view = self.list_view_type(elem);
                    let view_ref = self.lower_ctx.type_table.borrow_mut().make_ref(view);
                    self.push_param(param_name.clone(), view_ref);
                }
                ParamLowering::Aggregate => {
                    let type_id = self.cm_type_id(param_type);
                    self.push_param(param_name.clone(), type_id);
                }
                ParamLowering::Direct => {
                    if let Some(handle) = self.registry().extern_handle(param_type) {
                        let type_id = self.cm_type_id(&handle);
                        self.push_param(param_name.clone(), type_id);
                    } else if let Some(type_id) = self.affine_resource_param(param_type) {
                        self.push_param(param_name.clone(), type_id);
                    } else {
                        self.push_flat_params(param_name, &flat_tys);
                    }
                }
            }
            plans.push(ParamPlan {
                name: param_name,
                ty: param_type,
                first_param,
                param_count: self.params.len() - first_param,
                lowering,
            });
        }
        plans
    }

    /// The one adapter param `plan` takes.
    fn param_ref(&self, plan: &ParamPlan<'a>) -> TirExpr {
        assert_eq!(plan.param_count, 1);
        let param = &self.params[plan.first_param];
        local_ref(param.local_index, plan.name, param.type_id)
    }

    fn push_flat_params(&mut self, param_name: &str, flat_tys: &[TypeId]) {
        for (j, flat_ty) in flat_tys.iter().enumerate() {
            let name = if flat_tys.len() == 1 {
                param_name.to_string()
            } else {
                minted_name(&minted_what(param_name, "flat"), j)
            };
            self.push_param(name, *flat_ty);
        }
    }

    /// Emit the per-parameter lowering code that turns adapter params into
    /// flat CM args. Intermediate locals land after all param locals. Answers
    /// the flat args each plan pushed.
    fn emit_param_lowering(&mut self, plans: &[ParamPlan<'a>]) -> Vec<Range<usize>> {
        let mut ranges = Vec::with_capacity(plans.len());
        for plan in plans {
            let start = self.flat_args.len();
            match plan.lowering {
                ParamLowering::Unit => {}
                ParamLowering::PackedPtrLen { helper } => {
                    self.emit_packed_ptr_len(plan, helper);
                }
                ParamLowering::ListView { elem } => self.emit_list_view(plan, elem),
                ParamLowering::ListBuffer { elem } => {
                    let param_local = self.params[plan.first_param].local_index;
                    self.emit_list_buffer(plan.name, param_local, elem);
                }
                ParamLowering::Aggregate => {
                    let param_ref = self.param_ref(plan);
                    // An `Option` of an extern handle is one nullable
                    // `externref`, as the import takes it.
                    if self.params_in_buffer || self.registry().extern_ref(plan.ty).is_some() {
                        self.flat_args.push(param_ref);
                    } else {
                        synthesize_flatten_value_to_flat_args(
                            plan.ty,
                            param_ref,
                            plan.name,
                            &mut self.next_local,
                            &mut self.body_stmts,
                            &mut self.locals,
                            &mut self.flat_args,
                            &self.lower_ctx,
                        );
                    }
                }
                ParamLowering::Direct => {
                    let range = plan.first_param..plan.first_param + plan.param_count;
                    for param in &self.params[range] {
                        self.flat_args.push(local_ref(
                            param.local_index,
                            &param.name,
                            param.type_id,
                        ));
                    }
                }
            }
            ranges.push(start..self.flat_args.len());
        }
        ranges
    }

    /// The flat args of each owning parameter in `ranges`, bound to locals so a
    /// free reads the address the call was handed.
    fn bind_owning_slots(
        &mut self,
        plans: &[ParamPlan<'a>],
        ranges: &[Range<usize>],
    ) -> Vec<(&'a Type, Vec<FlatSlot>)> {
        let mut owning = Vec::new();
        for (plan, range) in plans.iter().zip(ranges) {
            // A flat argument that is one `externref` was put in no slot.
            if !owns_lowered(plan, self.lower_ctx.cm_interface_registry)
                || self.registry().extern_ref(plan.ty).is_some()
            {
                continue;
            }
            let mut slots = Vec::with_capacity(range.len());
            for index in range.clone() {
                let arg = self.flat_args[index].clone();
                let ty = arg.type_id;
                let name = minted_name(&minted_what(plan.name, "owned"), index - range.start);
                let local = alloc_local(&mut self.next_local, &mut self.locals, ty);
                self.body_stmts.push(let_stmt(&name, local, ty, arg));
                self.flat_args[index] = local_ref(local, &name, ty);
                slots.push(FlatSlot {
                    local,
                    cm_type: cm_val_type_from_type_id(ty),
                });
            }
            owning.push((plan.ty, slots));
        }
        owning
    }

    /// The frees of what the flat args in `ranges` own, read after the call.
    fn flat_arg_frees(&mut self, plans: &[ParamPlan<'a>], ranges: &[Range<usize>]) -> Vec<TirStmt> {
        let mut frees = Vec::new();
        for (ty, slots) in self.bind_owning_slots(plans, ranges) {
            frees.extend(synthesize_free_cm_flat(
                ty,
                &slots,
                self.lower_ctx.cm_interface_registry,
                &mut self.next_local,
                &mut self.locals,
            ));
        }
        frees
    }

    /// The `Option<ArgBuffer>` of an async call whose arguments went flat:
    /// the owning arguments' slots, copied into a record its release function
    /// frees them from, or None where no argument owns memory.
    fn flat_arg_buffer(&mut self, plans: &[ParamPlan<'a>], ranges: &[Range<usize>]) -> TirExpr {
        let owning = self.bind_owning_slots(plans, ranges);
        let slot_count = owning.iter().map(|(_, slots)| slots.len()).sum();
        if slot_count == 0 {
            return arg_buffer(self.lower_ctx.type_table, None);
        }
        let record = alloc_local(&mut self.next_local, &mut self.locals, TypeTable::I32);
        let record_ref = || local_ref(record, "$args", TypeTable::I32);
        self.body_stmts.push(let_stmt(
            "$args",
            record,
            TypeTable::I32,
            linear_alloc(
                i32_const(FLAT_RECORD_STRIDE as i32),
                i32_const(flat_record_bytes(slot_count)),
            ),
        ));
        for (index, slot) in owning.iter().flat_map(|(_, slots)| slots).enumerate() {
            let value = local_ref(
                slot.local,
                "$arg_slot",
                cm_val_type_to_type_id(slot.cm_type),
            );
            let addr = offset_addr(record_ref(), index as u32 * FLAT_RECORD_STRIDE);
            self.body_stmts.push(expr_stmt(builtin_call(
                flat_store_op(slot.cm_type),
                vec![addr, value],
                TypeTable::UNIT,
            )));
        }
        let release = self.push_release_function(|record, registry, next_local, locals| {
            let mut frees = Vec::new();
            let mut index = 0u32;
            for (ty, slots) in &owning {
                let mut loaded = Vec::with_capacity(slots.len());
                for slot in slots {
                    let cm_type_id = cm_val_type_to_type_id(slot.cm_type);
                    let local = alloc_local(next_local, locals, cm_type_id);
                    let addr = offset_addr(record.clone(), index * FLAT_RECORD_STRIDE);
                    frees.push(let_stmt(
                        "$arg_slot",
                        local,
                        cm_type_id,
                        builtin_call(flat_load_op(slot.cm_type), vec![addr], cm_type_id),
                    ));
                    loaded.push(FlatSlot {
                        local,
                        cm_type: slot.cm_type,
                    });
                    index += 1;
                }
                frees.extend(synthesize_free_cm_flat(
                    ty, &loaded, registry, next_local, locals,
                ));
            }
            frees.push(linear_free(
                record,
                i32_const(flat_record_bytes(slot_count)),
                i32_const(FLAT_RECORD_STRIDE as i32),
            ));
            frees
        });
        arg_buffer(self.lower_ctx.type_table, Some((record_ref(), release)))
    }

    /// The `Option<ArgBuffer>` of an async call whose arguments went through
    /// the params buffer `buf`: the buffer, which its release function frees
    /// with what the arguments in it own.
    fn buffered_arg_buffer(&mut self, plans: &[ParamPlan<'a>], buf: OutptrBuffer) -> TirExpr {
        let release = self.push_release_function(|record, registry, next_local, locals| {
            buffered_arg_frees(plans, &record, buf, registry, next_local, locals)
        });
        let ptr = local_ref(buf.local, "$params_buf", TypeTable::I32);
        arg_buffer(self.lower_ctx.type_table, Some((ptr, release)))
    }

    /// Push the import's `fn(i32)` release function, whose body `frees` builds
    /// from the record address its parameter holds, and answer a `FuncRef` to
    /// it.
    fn push_release_function(
        &mut self,
        frees: impl FnOnce(TirExpr, &CmInterfaceRegistry, &mut u32, &mut Vec<TirLocal>) -> Vec<TirStmt>,
    ) -> TirExpr {
        let mut next_local = 0;
        let mut locals = Vec::new();
        let record = alloc_local(&mut next_local, &mut locals, TypeTable::I32);
        let params = vec![synth_param("$args", record, TypeTable::I32)];
        let body = frees(
            local_ref(record, "$args", TypeTable::I32),
            self.lower_ctx.cm_interface_registry,
            &mut next_local,
            &mut locals,
        );
        let name = self.func_info.release_args_name();
        self.auxiliary.push(make_binding_function(
            name.clone(),
            params,
            TypeTable::UNIT,
            block(body),
            next_local,
            locals,
        ));
        let fn_type = self.lower_ctx.type_table.borrow_mut().make_function(
            vec![TypeTable::I32],
            TypeTable::UNIT,
            Vec::new(),
        );
        self.func_ref(name, fn_type)
    }

    /// A `FuncRef` to a function this adapter synthesizes beside itself.
    fn func_ref(&self, name: String, fn_type: TypeId) -> TirExpr {
        TirExpr::new(
            TirExprKind::func_ref(self.entry_source.clone(), name, Vec::new(), None),
            fn_type,
            synth_span(),
        )
    }

    /// The `ListView<T>` a `list<T>` parameter of `elem`s is viewed through.
    fn list_view_type(&self, elem: &Type) -> TypeId {
        let mut tt = self.lower_ctx.type_table.borrow_mut();
        let registry = self.lower_ctx.cm_interface_registry;
        let elem = cm_type_to_type_id(elem, &mut tt, registry);
        tt.make_list_view(elem)
    }

    /// `&ListView<T>`: the (ptr, len) of the block it views.
    fn emit_list_view(&mut self, plan: &ParamPlan<'a>, elem: &Type) {
        let view_type = self.list_view_type(elem);
<<<<<<< HEAD
        for field in [ListViewField::Ptr, ListViewField::Len] {
            let view = deref_expr(self.param_ref(plan), view_type, synth_span());
            let flat = field_access(
                view,
                field.index(),
                field.field_name(),
                TypeTable::I32,
                synth_span(),
                &self.lower_ctx.type_table.borrow(),
            );
            self.flat_args.push(flat);
        }
||||||| 345fa0d408f
        let field = |this: &Self, field: ListViewField, ty: TypeId| {
            let view = deref_expr(this.param_ref(plan), view_type, synth_span());
            let tt = this.lower_ctx.type_table.borrow();
            field_access(
                view,
                field.index(),
                field.field_name(),
                ty,
                synth_span(),
                &tt,
            )
        };
        let cell = self
            .lower_ctx
            .type_table
            .borrow_mut()
            .make_mut_ref(TypeTable::BOOL);
        let released = deref_expr(
            field(self, ListViewField::Released, cell),
            TypeTable::BOOL,
            synth_span(),
        );
        let trap = block(vec![expr_stmt(unreachable_call(
            TypeTable::UNIT,
            synth_span(),
        ))]);
        self.body_stmts.push(if_stmt(released, trap, None));
        self.flat_args
            .push(field(self, ListViewField::Ptr, TypeTable::I32));
        self.flat_args
            .push(field(self, ListViewField::Len, TypeTable::I32));
=======
        let field = |this: &Self, field: ListViewField, ty: TypeId| {
            let view = deref_expr(this.param_ref(plan), view_type, synth_span());
            let tt = this.lower_ctx.type_table.borrow();
            field_access(view, field.index(), ty, synth_span(), &tt)
        };
        let cell = self
            .lower_ctx
            .type_table
            .borrow_mut()
            .make_mut_ref(TypeTable::BOOL);
        let released = deref_expr(
            field(self, ListViewField::Released, cell),
            TypeTable::BOOL,
            synth_span(),
        );
        let trap = block(vec![expr_stmt(unreachable_call(
            TypeTable::UNIT,
            synth_span(),
        ))]);
        self.body_stmts.push(if_stmt(released, trap, None));
        self.flat_args
            .push(field(self, ListViewField::Ptr, TypeTable::I32));
        self.flat_args
            .push(field(self, ListViewField::Len, TypeTable::I32));
>>>>>>> origin/main
    }

    /// Call the packing helper on `plan`'s param (→ packed i64) and split it
    /// into (ptr, len) flat args.
    fn emit_packed_ptr_len(&mut self, plan: &ParamPlan<'a>, helper: CompilerItem) {
        let packed_name = minted_name(plan.name, "packed");
        let packed_local = alloc_local(&mut self.next_local, &mut self.locals, TypeTable::I64);
        let packed = internal_call(
            helper.attr_name(),
            vec![self.param_ref(plan)],
            TypeTable::I64,
        );
        self.body_stmts
            .push(let_stmt(&packed_name, packed_local, TypeTable::I64, packed));

        let (ptr, len) =
            split_packed_ptr_len(local_ref(packed_local, &packed_name, TypeTable::I64));
        self.flat_args.push(ptr);
        self.flat_args.push(len);
    }

    /// General List<T>: lower each element into a realloc'd linear-memory
    /// buffer and pass (base, len) as flat args.
    fn emit_list_buffer(&mut self, param_name: &str, param_local: u32, elem_type: &Type) {
        let registry = self.lower_ctx.cm_interface_registry;
        let (elem_size, elem_align) = cm_layout_i32(elem_type, registry);

        let (elem_type_id, array_type_id) = {
            let mut tt = self.lower_ctx.type_table.borrow_mut();
            let elem_tid = cm_type_to_type_id(elem_type, &mut tt, registry);
            let list_tid = tt.make_list(elem_tid);
            (elem_tid, list_tid)
        };

        let len_name = minted_name(param_name, "len");
        let base_name = minted_name(param_name, "base");
        let i_name = minted_name(param_name, "i");
        let addr_name = minted_name(param_name, "addr");
        let elem_name = minted_name(param_name, "elem");

        let len_local = alloc_local(&mut self.next_local, &mut self.locals, TypeTable::I32);
        let len_expr = list_len(
            local_ref(param_local, param_name, array_type_id),
            &self.lower_ctx,
        );
        self.body_stmts
            .push(let_stmt(&len_name, len_local, TypeTable::I32, len_expr));

        // $base = realloc(0, 0, align, cm_buffer_bytes($len, elem_size))
        let base_local = alloc_local(&mut self.next_local, &mut self.locals, TypeTable::I32);
        self.body_stmts.push(let_stmt(
            &base_name,
            base_local,
            TypeTable::I32,
            linear_alloc(
                i32_const(elem_align),
                buffer_bytes(local_ref(len_local, &len_name, TypeTable::I32), elem_size),
            ),
        ));

        // $i = 0; loop { if $i >= $len { break; } lower elem[$i]; $i += 1; }
        let i_local = alloc_local(&mut self.next_local, &mut self.locals, TypeTable::I32);
        self.body_stmts
            .push(let_mut_stmt(&i_name, i_local, TypeTable::I32, i32_const(0)));

        let mut loop_body = Vec::new();
        loop_body.push(if_stmt(
            binary(
                TirBinaryOp::GtEq,
                local_ref(i_local, &i_name, TypeTable::I32),
                local_ref(len_local, &len_name, TypeTable::I32),
                TypeTable::BOOL,
            ),
            block(vec![break_stmt()]),
            None,
        ));
        // $addr = $base + $i * elem_size
        let addr_local = alloc_local(&mut self.next_local, &mut self.locals, TypeTable::I32);
        loop_body.push(let_stmt(
            &addr_name,
            addr_local,
            TypeTable::I32,
            binary(
                TirBinaryOp::Add,
                local_ref(base_local, &base_name, TypeTable::I32),
                binary(
                    TirBinaryOp::Mul,
                    local_ref(i_local, &i_name, TypeTable::I32),
                    i32_const(elem_size),
                    TypeTable::I32,
                ),
                TypeTable::I32,
            ),
        ));
        let elem_local = alloc_local(&mut self.next_local, &mut self.locals, elem_type_id);
        loop_body.push(let_stmt(
            &elem_name,
            elem_local,
            elem_type_id,
            list_element(
                local_ref(param_local, param_name, array_type_id),
                local_ref(i_local, &i_name, TypeTable::I32),
                elem_type_id,
                &self.lower_ctx,
            ),
        ));
        // Use the full memory lowerer so aggregate elements lay out their
        // payload correctly instead of being stored as an i32.
        let elem_ref = local_ref(elem_local, &elem_name, elem_type_id);
        let addr_ref = local_ref(addr_local, &addr_name, TypeTable::I32);
        let lower_stmts = synthesize_lower_wasi_type_to_memory(
            elem_type,
            elem_ref,
            addr_ref,
            &mut self.next_local,
            &mut self.locals,
            &self.lower_ctx,
        );
        loop_body.extend(lower_stmts);
        // $i += 1
        loop_body.push(expr_stmt(assign(
            local_ref(i_local, &i_name, TypeTable::I32),
            binary(
                TirBinaryOp::Add,
                local_ref(i_local, &i_name, TypeTable::I32),
                i32_const(1),
                TypeTable::I32,
            ),
        )));
        self.body_stmts.push(loop_stmt(block(loop_body)));

        self.flat_args
            .push(local_ref(base_local, &base_name, TypeTable::I32));
        self.flat_args
            .push(local_ref(len_local, &len_name, TypeTable::I32));
    }

    /// Async canon lower argument setup: allocate the results buffer (only
    /// when the import returns a value — per CM `flatten_functype` the
    /// `results_ptr` exists only then) and switch to a single indirect params
    /// buffer when the flat params exceed the limit. Answers the results
    /// buffer and the `Option<ArgBuffer>` releasing the arguments.
    fn prepare_async_args(
        &mut self,
        plans: &[ParamPlan<'a>],
        ranges: &[Range<usize>],
    ) -> (Option<OutptrBuffer>, TirExpr) {
        let async_outptr = self.alloc_async_outptr();
        if self.params_in_buffer {
            let buf = self.emit_indirect_params_buffer(plans, async_outptr);
            return (async_outptr, self.buffered_arg_buffer(plans, buf));
        }
        let args = self.flat_arg_buffer(plans, ranges);
        if let Some(outptr) = async_outptr {
            self.flat_args
                .push(local_ref(outptr.local, "$async_outptr", TypeTable::I32));
        }
        (async_outptr, args)
    }

    /// Allocate the async results buffer. For `async fn ... -> AsyncCall<T>`
    /// imports `func_info.return_type` already stores the CM-ABI `T` (the
    /// registry strips `AsyncCall<T>` at registration), so its layout is the
    /// buffer layout.
    fn alloc_async_outptr(&mut self) -> Option<OutptrBuffer> {
        let return_type = self.func_info.return_type.as_ref()?;
        let (size, align) =
            cm_layout_with_registry(return_type, self.lower_ctx.cm_interface_registry);
        let local = alloc_local(&mut self.next_local, &mut self.locals, TypeTable::I32);
        self.body_stmts.push(let_stmt(
            "$async_outptr",
            local,
            TypeTable::I32,
            linear_alloc(i32_const(align as i32), i32_const(size as i32)),
        ));
        Some(OutptrBuffer { local, size, align })
    }

    /// Indirect calling: write all params to one linear-memory buffer and
    /// replace the flat args with (`params_ptr`[, `results_ptr`]).
    ///
    /// The buffer layout follows the Component Model Canonical ABI spec,
    /// which uses component-level type sizes (e.g., flags with ≤8 labels =
    /// 1 byte, enums with ≤256 cases = 1 byte), NOT flat type sizes.
    fn emit_indirect_params_buffer(
        &mut self,
        plans: &[ParamPlan<'a>],
        async_outptr: Option<OutptrBuffer>,
    ) -> OutptrBuffer {
        let registry = self.lower_ctx.cm_interface_registry;

        // A param sequence lays out exactly like a tuple of the param types, so
        // this is the layout the writes below assume.
        let param_types: Vec<Type> = plans.iter().map(|plan| plan.ty.clone()).collect();
        let layout = layout_tuple_with_registry(&param_types, registry);
        let param_offsets = layout.offsets;
        let buf_max_align = layout.align;
        let buf_total_size = layout.size;

        let params_buf_local = alloc_local(&mut self.next_local, &mut self.locals, TypeTable::I32);
        self.body_stmts.push(let_stmt(
            "$params_buf",
            params_buf_local,
            TypeTable::I32,
            linear_alloc(
                i32_const(buf_max_align as i32),
                i32_const(buf_total_size as i32),
            ),
        ));

        // Write each param's values to the buffer at CM-computed offsets.
        let mut flat_idx = 0usize;
        for (plan, base_offset) in plans.iter().zip(param_offsets) {
            match plan.lowering {
                ParamLowering::Aggregate => {
                    let value = self.flat_args[flat_idx].clone();
                    flat_idx += 1;
                    self.body_stmts.extend(synthesize_lower_wasi_type_to_memory(
                        plan.ty,
                        value,
                        params_buf_addr(params_buf_local, base_offset),
                        &mut self.next_local,
                        &mut self.locals,
                        &self.lower_ctx,
                    ));
                }
                ParamLowering::Unit
                | ParamLowering::PackedPtrLen { .. }
                | ParamLowering::ListBuffer { .. }
                | ParamLowering::ListView { .. }
                | ParamLowering::Direct => {
                    let stores = cm_param_store_plan(plan.ty, registry);
                    for (sub_offset, store) in stores {
                        let addr = params_buf_addr(params_buf_local, base_offset + sub_offset);
                        let value = handle_in_memory(
                            self.flat_args[flat_idx].clone(),
                            &self.lower_ctx.type_table.borrow(),
                        );
                        flat_idx += 1;
                        self.body_stmts.push(expr_stmt(builtin_call(
                            store,
                            vec![addr, value],
                            TypeTable::UNIT,
                        )));
                    }
                }
            }
        }

        self.flat_args = vec![local_ref(params_buf_local, "$params_buf", TypeTable::I32)];
        if let Some(outptr) = async_outptr {
            self.flat_args
                .push(local_ref(outptr.local, "$async_outptr", TypeTable::I32));
        }
        OutptrBuffer {
            local: params_buf_local,
            size: buf_total_size,
            align: buf_max_align,
        }
    }

    /// `raw_call` made, then `frees` run. The call's value, if any, is bound
    /// first, so what follows reads it from a local.
    fn released_after(&mut self, raw_call: TirExpr, frees: Vec<TirStmt>) -> TirExpr {
        let return_type = raw_call.type_id;
        let value = if return_type == TypeTable::UNIT {
            self.body_stmts.push(expr_stmt(raw_call));
            None
        } else {
            let local = alloc_local(&mut self.next_local, &mut self.locals, return_type);
            self.body_stmts
                .push(let_stmt("$raw_result", local, return_type, raw_call));
            Some(local_ref(local, "$raw_result", return_type))
        };
        self.body_stmts.extend(frees);
        value.unwrap_or_else(|| TirExpr::new(TirExprKind::Unit, TypeTable::UNIT, synth_span()))
    }

    /// Sync imports whose return needs an outptr: allocate the buffer and
    /// append its address as the last flat arg.
    fn alloc_sync_outptr(&mut self) -> Option<OutptrBuffer> {
        let return_type = self.func_info.return_type.as_ref()?;
        if !cm_return_needs_outptr(return_type, self.lower_ctx.cm_interface_registry) {
            return None;
        }
        let (size, align) =
            cm_layout_with_registry(return_type, self.lower_ctx.cm_interface_registry);
        let local = alloc_local(&mut self.next_local, &mut self.locals, TypeTable::I32);
        self.body_stmts.push(let_stmt(
            "$outptr",
            local,
            TypeTable::I32,
            linear_alloc(i32_const(align as i32), i32_const(size as i32)),
        ));
        self.flat_args
            .push(local_ref(local, "$outptr", TypeTable::I32));
        Some(OutptrBuffer { local, size, align })
    }

    /// Async result strategy. The WASI P3 lowered function returns a packed
    /// `(subtask_handle << 4) | status`, its result reaching the outptr buffer
    /// only at `Status::Returned`; a web import returns a promise, whose result
    /// reaches the buffer when `wait()` asks the host for it. The adapter
    /// neither waits nor lifts: it packages what the call answered, the result
    /// buffer, the lift function and the argument buffer `args` into an
    /// `AsyncCall<T>`, leaving `wait()` to do both.
    fn emit_async_result(
        &mut self,
        raw_call: TirExpr,
        async_outptr: Option<OutptrBuffer>,
        args: TirExpr,
        pending: Pending,
    ) -> TypeId {
        let func_info = self.func_info;
        let answered_type = raw_call.type_id;
        let answered_local = alloc_local(&mut self.next_local, &mut self.locals, answered_type);
        self.body_stmts.push(let_stmt(
            "$answered",
            answered_local,
            answered_type,
            raw_call,
        ));
        let answered = local_ref(answered_local, "$answered", answered_type);

        let buffer = match async_outptr {
            Some(outptr) => result_buffer(
                self.lower_ctx.type_table,
                local_ref(outptr.local, "$async_outptr", TypeTable::I32),
                outptr.size,
                outptr.align,
            ),
            None => result_buffer(self.lower_ctx.type_table, i32_const(0), 0, 0),
        };

        // The type argument T for AsyncCall<T> is the CM-level result type
        // (`func_info.return_type` stores the inner T); `()` for void async.
        let inner_type_id = if let Some(return_type) = &func_info.return_type {
            let resolved = self.registry().value_type(return_type);
            self.cm_type_id(&resolved)
        } else {
            TypeTable::UNIT
        };
        let subtask_type = self
            .lower_ctx
            .type_table
            .borrow_mut()
            .make_async_call(inner_type_id);

        // Per-import lift function: `AsyncCall<T>::wait` calls back
        // through this `FuncRef` to materialise the result.
        let lift_fn_name = func_info.lift_name();
        let lift_fn = synthesize_async_lift_function(
            lift_fn_name.clone(),
            func_info,
            inner_type_id,
            self.registry(),
            self.lower_ctx.type_table,
            self.interner,
        );
        let lift_fn_type = self.lower_ctx.type_table.borrow_mut().make_function(
            vec![TypeTable::I32],
            inner_type_id,
            Vec::new(),
        );
        let lift_fn_ref = self.func_ref(lift_fn_name, lift_fn_type);

        let type_table = self.lower_ctx.type_table;
        let (subtask, set, promise) = match pending {
            Pending::Subtask => {
                let (subtask, set) = lift_subtask(
                    type_table,
                    answered,
                    &mut self.next_local,
                    &mut self.locals,
                    &mut self.body_stmts,
                );
                (subtask, set, optional_promise(type_table, None))
            }
            Pending::Promise => (
                no_subtask(type_table),
                no_set(type_table),
                optional_promise(type_table, Some(answered)),
            ),
        };
        let subtask_struct = make_async_call_literal(
            subtask_type,
            subtask,
            set,
            buffer,
            lift_fn_ref.clone(),
            args,
            promise,
        );
        self.body_stmts.push(return_stmt(Some(subtask_struct)));
        self.auxiliary.push(lift_fn);

        let (wrap_size, wrap_align) = match async_outptr {
            Some(outptr) => (outptr.size, outptr.align),
            None => (0, 0),
        };
        self.auxiliary.push(synthesize_async_wrap_function(
            func_info.wrap_async_name(),
            func_info,
            inner_type_id,
            subtask_type,
            wrap_size,
            wrap_align,
            lift_fn_ref,
            &self.lower_ctx,
        ));

        subtask_type
    }

    /// Outptr result strategy: the raw call returns void; lift the result
    /// from the outptr buffer, then free it.
    fn emit_outptr_result(&mut self, raw_call: TirExpr, outptr: OutptrBuffer) -> TypeId {
        self.body_stmts.push(expr_stmt(raw_call));

        let return_type = self
            .func_info
            .return_type
            .as_ref()
            .expect("outptr result implies a return type");
        let resolved = self.registry().value_type(return_type);

        // Inline lifting for all types, including list<T> which uses
        // List::<T>::with_capacity() and .push() with proper monomorphization info.
        let lift_ctx = self.lift_ctx();
        let lifted = synthesize_lift(
            &resolved,
            local_ref(outptr.local, "$outptr", TypeTable::I32),
            &mut self.next_local,
            &mut self.body_stmts,
            &mut self.locals,
            &lift_ctx,
        );

        // Materialize the lifted value into a local before freeing if it
        // contains a bare memory load (e.g., i32.load from the outptr buffer).
        // Complex types are already materialized into locals by synthesize_lift.
        let lifted = materialize_if_needed(
            lifted,
            &mut self.next_local,
            &mut self.body_stmts,
            &mut self.locals,
        );

        self.body_stmts.push(linear_free(
            local_ref(outptr.local, "$outptr", TypeTable::I32),
            i32_const(outptr.size as i32),
            i32_const(outptr.align as i32),
        ));

        let lifted_type_id = lifted.type_id;
        self.body_stmts.push(return_stmt(Some(lifted)));
        lifted_type_id // real type, fixed up at call site if needed
    }

    /// Rebuild a payload-less variant from the bare discriminant it returns as.
    /// An enum passes through as the scalar it already is.
    fn emit_flat_payload_less_variant(
        &mut self,
        raw_call: &TirExpr,
        resolved: &Type,
    ) -> Option<TirExpr> {
        let Type::Named(named) = resolved else {
            return None;
        };
        let registry = self.registry();
        let source = registry.source_interface(named)?;
        let cases = registry.get_variant_cases_by_source(&source, &named.name)?;
        if cases.iter().any(|case| case.payload.is_some()) {
            return None;
        }
        let cases = cases.to_vec();
        let lift_ctx = self.lift_ctx();
        let variant_type = {
            let def = lift_ctx.cm_decl(named);
            lift_ctx.type_table.borrow_mut().make_variant(def)
        };
        Some(lift_variant_from_disc(
            variant_type,
            &cases,
            raw_call.clone(),
            None,
            &mut self.next_local,
            &mut self.body_stmts,
            &mut self.locals,
            &lift_ctx,
        ))
    }

    /// Flat result strategy: the raw call returns the value on the stack, and a
    /// discriminant or a one-value record is rebuilt into its GC form.
    fn emit_flat_result(
        &mut self,
        raw_call: TirExpr,
        raw_call_type: TypeId,
        return_type: &Type,
    ) -> TypeId {
        let registry = self.registry();
        let resolved = registry.value_type(return_type);
        let return_flat = registry.cm_flatten(&resolved);
        // Enums/newtypes flatten to a scalar and pass through; only a struct
        // that flattens to one core value must be rebuilt into its GC form.
        let is_flat_struct = return_flat.len() == 1
            && matches!(&resolved, Type::Named(n)
            if registry
                .source_interface(n)
                .is_some_and(|s| {
                    registry.get_struct_fields_by_source(&s, &n.name).is_some()
                }));
        if let Some(lifted) = self.emit_flat_payload_less_variant(&raw_call, &resolved) {
            let lifted_type_id = lifted.type_id;
            self.body_stmts.push(return_stmt(Some(lifted)));
            return lifted_type_id;
        }
        if needs_flat_result_lifting(&resolved, self.lower_ctx.cm_interface_registry) {
            let disc_local = alloc_local(&mut self.next_local, &mut self.locals, TypeTable::I32);
            self.body_stmts
                .push(let_stmt("$disc", disc_local, TypeTable::I32, raw_call));
            let result_type_id = self.cm_type_id(&resolved);
            let lift_ctx = self.lift_ctx();
            let lifted = synthesize_lift_flat_result(
                &resolved,
                local_ref(disc_local, "$disc", TypeTable::I32),
                result_type_id,
                &lift_ctx,
            );
            let lifted_type_id = lifted.type_id;
            self.body_stmts.push(return_stmt(Some(lifted)));
            lifted_type_id
        } else if is_flat_struct {
            let lift_ctx = self.lift_ctx();
            let lifted = lift_flat_struct_return(
                &resolved,
                return_flat[0],
                raw_call,
                raw_call_type,
                &mut self.next_local,
                &mut self.body_stmts,
                &mut self.locals,
                &lift_ctx,
            );
            let lifted_type_id = lifted.type_id;
            self.body_stmts.push(return_stmt(Some(lifted)));
            lifted_type_id
        } else {
            self.body_stmts.push(return_stmt(Some(raw_call)));
            raw_call_type
        }
    }
}
