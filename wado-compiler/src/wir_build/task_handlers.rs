//! Keeps each task's effect handlers its own.
//!
//! A `with` holds its handler in a global, a slot, which every task of the
//! instance shares. So a task takes its handlers with it while it is suspended:
//! a call that may suspend goes through a wrapper that saves the slots, empties
//! them, and puts them back once the call returns. The task that runs meanwhile,
//! and any task the host starts then, finds the slots as the program began.
//!
//! A callback the host runs during a call of the program's is a task of its own
//! that begins with the caller's handlers. Where it waits, the host returns to
//! the caller, with the slots emptied by that wait. Where it ends after such a
//! wait, no caller is left to take the slots over. So a call that may run a
//! callback puts the caller's slots back, and a callback empties them as it
//! ends.
//!
//! A dependency's call back into the program is a task the host starts too, and
//! the handlers of the task waiting for the dependency answer it. Nothing tells
//! the program which task that is, so where a dependency may call during a wait
//! the slots stay filled.

use super::context::{DEFINED_FUNC_BASE, WirContext};
use crate::hashmap::IndexMap;
use crate::name::{
    EXTERN_IMPORT_MODULE, ExternHostQuery, MangledName, callback_wrapper_name, global_name,
    host_call_wrapper_name, is_cm_callback_func_name, suspension_wrapper_name,
};
use crate::tir::GlobalRole;
use crate::wir::{
    WirExportDesc, WirFuncId, WirFunction, WirGlobal, WirImportDesc, WirInstr, WirLocalId,
    WirLocals, WirMeta, WirName, WirType, WirTypeId,
};
use crate::wir_visitor::WirMutVisitor;

/// What a wrapper does with the slots around the call it makes.
#[derive(Clone, Copy)]
enum Slots {
    /// Empties them for the call, and puts them back after it.
    EmptyDuring,
    /// Leaves them as they are for the call, and puts them back after it.
    FilledDuring,
    /// Leaves them as they are for the call, and empties them after it.
    EmptyAfter,
}

/// Send what crosses between a task and the host through its wrapper. A program
/// with no handler slot has nothing to keep, and crosses as it is.
pub fn suspend_with_handlers(ctx: &mut WirContext<'_>) {
    let slots: Vec<WirGlobal> = ctx
        .package
        .globals
        .iter()
        .filter(|global| global.role == GlobalRole::HandlerSlot)
        .map(|global| {
            let index = ctx.global_map[&global_name(&global.module_source, &global.name)];
            ctx.globals[index as usize].clone()
        })
        .collect();
    if slots.is_empty() {
        return;
    }

    let answers_while_waiting = ctx.package.answers_while_waiting();
    let during_wait = if answers_while_waiting {
        Slots::FilledDuring
    } else {
        Slots::EmptyDuring
    };
    let body_count = ctx.functions.len();
    let mut wrappers = IndexMap::default();
    for (import, type_id) in suspending_imports(ctx) {
        let name = suspension_wrapper_name(import.fq());
        let wrapper = register_wrapper(ctx, &import, type_id, name, &slots, during_wait);
        wrappers.insert(import.index(), wrapper);
    }

    let callbacks = callback_exports(ctx);
    if !callbacks.is_empty() {
        for (import, type_id) in web_imports(ctx) {
            let name = host_call_wrapper_name(import.fq());
            let wrapper =
                register_wrapper(ctx, &import, type_id, name, &slots, Slots::FilledDuring);
            wrappers.insert(import.index(), wrapper);
        }
    }
    // Emptying them would take a waiting task's handlers from the dependency.
    if !answers_while_waiting {
        for export in callbacks {
            let WirExportDesc::Func { func_id } = &ctx.exports[export].desc else {
                unreachable!("a callback export is a function");
            };
            let callback = func_id.clone();
            let type_id =
                ctx.func_type_ids[(callback.index() - DEFINED_FUNC_BASE) as usize].clone();
            let name = callback_wrapper_name(callback.fq());
            let func_id =
                register_wrapper(ctx, &callback, type_id, name, &slots, Slots::EmptyAfter);
            ctx.exports[export].desc = WirExportDesc::Func { func_id };
        }
    }

    let mut redirect = Redirect { wrappers };
    for function in &mut ctx.functions[..body_count] {
        redirect.visit_body(&mut function.body);
    }
}

/// Each function import, with the module and the field it names.
fn function_imports<'a>(
    ctx: &'a WirContext<'_>,
) -> impl Iterator<Item = (WirFuncId, &'a WirTypeId, &'a str, &'a str)> {
    ctx.imports.iter().filter_map(|import| match &import.desc {
        WirImportDesc::Func { type_id, name } => Some((
            ctx.func_map[&MangledName::new(name.fq.clone())].clone(),
            type_id,
            import.module.as_str(),
            import.field.as_str(),
        )),
        WirImportDesc::Memory { .. } => None,
    })
}

fn suspending_imports(ctx: &WirContext<'_>) -> Vec<(WirFuncId, WirTypeId)> {
    let promise_wait = ExternHostQuery::PromiseWait.import_name();
    let canonicals: Vec<u32> = ctx
        .needed_canonicals
        .iter()
        .filter(|(intrinsic, _)| intrinsic.suspends())
        .map(|(_, import)| import.index())
        .collect();
    function_imports(ctx)
        .filter(|(import, _, module, field)| {
            canonicals.contains(&import.index())
                || (*module == EXTERN_IMPORT_MODULE && *field == promise_wait)
        })
        .map(|(import, type_id, ..)| (import, type_id.clone()))
        .collect()
}

/// The web imports, any of which may have the page run a listener before it
/// returns. What the guest asks of its own objects has none run.
fn web_imports(ctx: &WirContext<'_>) -> Vec<(WirFuncId, WirTypeId)> {
    let queries = [
        ExternHostQuery::ClassOf,
        ExternHostQuery::Same,
        ExternHostQuery::PromiseWait,
    ]
    .map(ExternHostQuery::import_name);
    function_imports(ctx)
        .filter(|(_, _, module, field)| {
            *module == EXTERN_IMPORT_MODULE && !queries.iter().any(|query| query == field)
        })
        .map(|(import, type_id, ..)| (import, type_id.clone()))
        .collect()
}

/// The positions in `ctx.exports` of what the host calls closures back through.
fn callback_exports(ctx: &WirContext<'_>) -> Vec<usize> {
    (0..ctx.exports.len())
        .filter(|&i| is_cm_callback_func_name(&ctx.exports[i].name))
        .collect()
}

fn register_wrapper(
    ctx: &mut WirContext<'_>,
    callee: &WirFuncId,
    type_id: WirTypeId,
    name: String,
    slots: &[WirGlobal],
    around: Slots,
) -> WirFuncId {
    let signature = ctx.types[type_id.index() as usize].expect_func();
    let params = signature.params.clone();
    let results = signature.results.clone();

    let mut locals = WirLocals::with_params(
        params
            .iter()
            .enumerate()
            .map(|(i, ty)| (format!("p{i}"), ty.clone())),
    );
    let mut body = Vec::new();
    let mut after = Vec::new();
    for (i, slot) in slots.iter().enumerate() {
        let empty = WirInstr::GlobalSet {
            name: slot.name.clone(),
            value: Box::new(slot.init.clone()),
        };
        if let Slots::EmptyAfter = around {
            after.push(empty);
            continue;
        }
        let saved = locals.add(format!("saved{i}"), slot.ty.clone());
        body.push(WirInstr::LocalSet {
            local: saved,
            value: Box::new(WirInstr::GlobalGet {
                name: slot.name.clone(),
                result_ty: slot.ty.clone(),
            }),
        });
        if let Slots::EmptyDuring = around {
            body.push(empty);
        }
        after.push(WirInstr::GlobalSet {
            name: slot.name.clone(),
            value: Box::new(local_get(saved, &slot.ty)),
        });
    }
    let call = WirInstr::Call {
        func_id: callee.clone(),
        args: params
            .iter()
            .enumerate()
            .map(|(i, ty)| local_get(WirLocals::param_id(i), ty))
            .collect(),
    };
    match results.as_slice() {
        [] => {
            body.push(call);
            body.extend(after);
        }
        [ty] => {
            let result = locals.add("result", ty.clone());
            body.push(WirInstr::LocalSet {
                local: result,
                value: Box::new(call),
            });
            body.extend(after);
            body.push(WirInstr::Return {
                value: Some(Box::new(local_get(result, ty))),
            });
        }
        [_, _, ..] => unreachable!("a function crossing to the host answers one value at most"),
    }

    ctx.register_function(
        WirFunction {
            name: WirName { fq: name },
            type_id,
            body,
            meta: WirMeta::default(),
            generic_origin: None,
            effects: Vec::new(),
            retains: Vec::new(),
            compiler_item: None,
            export_name: None,
            locals,
        },
        None,
    )
}

fn local_get(local: WirLocalId, ty: &WirType) -> WirInstr {
    WirInstr::LocalGet {
        local,
        result_ty: ty.clone(),
    }
}

/// Points each call of a wrapped import at its wrapper.
struct Redirect {
    /// By the import's function index.
    wrappers: IndexMap<u32, WirFuncId>,
}

impl WirMutVisitor for Redirect {
    fn visit_instr(&mut self, instr: &mut WirInstr) {
        if let WirInstr::Call { func_id, .. } = instr
            && let Some(wrapper) = self.wrappers.get(&func_id.index())
        {
            *func_id = wrapper.clone();
        }
        self.walk_instr(instr);
    }
}
