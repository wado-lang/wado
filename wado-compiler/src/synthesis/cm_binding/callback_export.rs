//! The core exports a host of the web imports calls: one per shape of
//! arguments and result to call a Wado closure back through, and the pair that
//! reaches the slots of extern handles. The component lifts none of them: each
//! takes or answers an `externref`, which the Component Model cannot carry.

use std::cell::RefCell;
use std::rc::Rc;

use crate::compiler_item::CompilerItem;
use crate::flat_package::FlatPackage;
use crate::hashmap::IndexSet;
use crate::intrinsic::Intrinsic;
use crate::name::{
    CALLBACK_HANDLE_WORD, ExternSlotAccess, callback_export_name, cm_callback_func_name,
};
use crate::synthesis::common::{
    block, builtin_call, expr_stmt, local_ref, locals_from_params, return_stmt, rt_call,
    synth_param, synth_span,
};
use crate::tir::{ResolvedType, TirExpr, TirExprKind, TirFunction, TypeId};
use crate::type_table::TypeTable;

use super::import_adapter::make_binding_function;

/// The closure types the imports are passed, each with the extern handle type
/// it crosses as.
pub(super) type Callbacks = IndexSet<(TypeId, TypeId)>;

/// What the calls of web imports ask the main module to export.
#[derive(Default)]
pub(super) struct HostCalls {
    pub callbacks: Callbacks,
    /// Whether a call puts an extern handle in a slot, which the host then
    /// reaches.
    pub extern_slots: bool,
}

/// Add the exports `calls` ask for to the entry module, but for those an
/// earlier call added.
pub(super) fn synthesize_host_exports(flat: &mut FlatPackage, calls: &HostCalls) {
    synthesize_callback_exports(flat, &calls.callbacks);
    if calls.extern_slots {
        synthesize_extern_slot_exports(flat);
    }
}

/// Add an export for each shape of arguments and result among `callbacks`.
fn synthesize_callback_exports(flat: &mut FlatPackage, callbacks: &Callbacks) {
    let type_table = Rc::clone(&flat.type_table);
    for &(closure, extern_object) in callbacks {
        let (params, result, name) = {
            let type_table = type_table.borrow();
            let (params, result) = callback_signature(&type_table, closure);
            let name = callback_func_name(&type_table, closure);
            (params.to_vec(), result, name)
        };
        if flat.component_plan.host_core_exports.contains(&name) {
            continue;
        }
        let mut tir_params = vec![synth_param("closure", 0, extern_object)];
        let mut args = Vec::new();
        for (i, &param) in params.iter().enumerate() {
            let name = format!("a{i}");
            let slot = u32::try_from(i + 1).expect("a closure takes few parameters");
            tir_params.push(synth_param(&name, slot, param));
            args.push(local_ref(slot, &name, param));
        }
        let callee = builtin_call(
            Intrinsic::ExternAsClosure,
            vec![local_ref(0, "closure", extern_object)],
            closure,
        );
        let call = TirExpr::new(
            TirExprKind::IndirectCall {
                callee: Box::new(callee),
                args,
            },
            result,
            synth_span(),
        );
        let body = if result == TypeTable::UNIT {
            expr_stmt(call)
        } else {
            return_stmt(Some(call))
        };
        let locals = locals_from_params(&tir_params);
        let function = make_binding_function(
            name,
            tir_params,
            result,
            block(vec![body]),
            u32::try_from(locals.len()).expect("a closure takes few parameters"),
            locals,
        );
        export_to_host(flat, function);
    }
}

/// Add the exports the host reaches an extern handle's slot through
/// ([`ExternSlotAccess`]).
fn synthesize_extern_slot_exports(flat: &mut FlatPackage) {
    let extern_object = flat.type_table.borrow_mut().make_extern_object();
    let accessors = [
        (
            ExternSlotAccess::Put,
            CompilerItem::ExternSlotPut,
            extern_object,
            TypeTable::I32,
        ),
        (
            ExternSlotAccess::Get,
            CompilerItem::ExternSlotGet,
            TypeTable::I32,
            extern_object,
        ),
    ];
    for (access, item, param, result) in accessors {
        let name = access.export_name();
        if flat.component_plan.host_core_exports.contains(&name) {
            continue;
        }
        let params = vec![synth_param("a0", 0, param)];
        let call = rt_call(
            &flat.type_table.borrow(),
            item,
            vec![local_ref(0, "a0", param)],
            result,
            synth_span(),
        );
        let locals = locals_from_params(&params);
        let function = make_binding_function(
            name,
            params,
            result,
            block(vec![return_stmt(Some(call))]),
            1,
            locals,
        );
        export_to_host(flat, function);
    }
}

/// Make `function` a core export of the main module under its own name, in
/// the entry module. The host calls it, so it is a root with a fixed
/// signature.
fn export_to_host(flat: &mut FlatPackage, function: Rc<RefCell<TirFunction>>) {
    {
        let mut function = function.borrow_mut();
        function.is_export = true;
        function.is_cm_export = true;
        function.module_source = flat.entry_module_source.clone();
        let exports = &mut flat.component_plan.host_core_exports;
        exports.push(function.name.clone());
    }
    flat.functions.push(function);
}

/// The function through which the host calls a closure of type `closure` back.
/// Closures whose arguments and results cross as the same words share one.
pub(in crate::synthesis) fn callback_func_name(type_table: &TypeTable, closure: TypeId) -> String {
    let (params, result) = callback_signature(type_table, closure);
    let word = |ty: TypeId| value_word(type_table, ty);
    cm_callback_func_name(&callback_export_name(
        params.iter().map(|&param| word(param)),
        (result != TypeTable::UNIT).then(|| word(result)),
    ))
}

fn callback_signature(type_table: &TypeTable, closure: TypeId) -> (&[TypeId], TypeId) {
    type_table
        .function_signature(closure)
        .expect("an import takes a callback as a closure")
}

/// What the export's name calls a closure argument or result of type `ty`.
/// One name must mean one closure type in the guest, where every extern handle
/// is one `externref`.
fn value_word(type_table: &TypeTable, ty: TypeId) -> &'static str {
    if type_table.is_extern_handle(ty) {
        return CALLBACK_HANDLE_WORD;
    }
    let head = type_table.representation_head(ty);
    let ResolvedType::Primitive(primitive) = type_table.get(head) else {
        unreachable!("the elaborator admits only a scalar or a handle in a callback");
    };
    primitive.as_str()
}
