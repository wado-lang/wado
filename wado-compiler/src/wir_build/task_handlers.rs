//! Keeps each task's effect handlers its own.
//!
//! A `with` holds its handler in a global, which every task of the instance
//! shares. So a task takes its handlers with it while it is suspended: a call
//! that may suspend goes through a wrapper that saves the slots, empties them,
//! and puts them back once the call returns. The task that runs meanwhile, and
//! any task the host starts then, finds the slots as the program began.
//!
//! A dependency's call back into the program is a task the host starts too, and
//! the handlers of the task waiting for the dependency answer it. Nothing tells
//! the program which task that is, so where a dependency may call during a wait
//! the slots stay filled.

use super::context::WirContext;
use crate::hashmap::IndexMap;
use crate::name::{ExternHostQuery, MangledName, global_name, suspension_wrapper_name};
use crate::tir::GlobalRole;
use crate::wir::{
    WirFuncId, WirFunction, WirGlobal, WirImportDesc, WirInstr, WirLocalId, WirLocals, WirMeta,
    WirName, WirType,
};
use crate::wir_visitor::WirMutVisitor;

/// What the slots hold while the task that filled them waits.
#[derive(Clone, Copy)]
enum DuringWait {
    Emptied,
    Filled,
}

/// Send every call of a suspending import through its wrapper. A program with
/// no handler slot has nothing to keep, and calls the imports as they are.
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

    let during_wait = if ctx.package.answers_while_waiting() {
        DuringWait::Filled
    } else {
        DuringWait::Emptied
    };
    let body_count = ctx.functions.len();
    let wrappers = suspending_imports(ctx)
        .into_iter()
        .map(|import| {
            let wrapper = register_wrapper(ctx, &import, &slots, during_wait);
            (import.index(), wrapper)
        })
        .collect();
    let mut redirect = Redirect { wrappers };
    for function in &mut ctx.functions[..body_count] {
        redirect.visit_body(&mut function.body);
    }
}

fn suspending_imports(ctx: &WirContext<'_>) -> Vec<WirFuncId> {
    let promise_wait = MangledName::wasi_import(&ExternHostQuery::PromiseWait.import_name());
    ctx.needed_canonicals
        .iter()
        .filter(|(intrinsic, _)| intrinsic.suspends())
        .map(|(_, import)| import)
        .chain(ctx.func_map.get(&promise_wait))
        .cloned()
        .collect()
}

fn register_wrapper(
    ctx: &mut WirContext<'_>,
    import: &WirFuncId,
    slots: &[WirGlobal],
    during_wait: DuringWait,
) -> WirFuncId {
    let type_id = ctx
        .imports
        .iter()
        .filter_map(|import| match &import.desc {
            WirImportDesc::Func { type_id, .. } => Some(type_id.clone()),
            WirImportDesc::Memory { .. } => None,
        })
        .nth(import.index() as usize)
        .expect("`register_import_func` numbers the function imports in order");
    let name = suspension_wrapper_name(import.fq());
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
    let mut restore = Vec::new();
    for (i, slot) in slots.iter().enumerate() {
        let saved = locals.add(format!("saved{i}"), slot.ty.clone());
        body.push(WirInstr::LocalSet {
            local: saved,
            value: Box::new(WirInstr::GlobalGet {
                name: slot.name.clone(),
                result_ty: slot.ty.clone(),
            }),
        });
        match during_wait {
            DuringWait::Emptied => body.push(WirInstr::GlobalSet {
                name: slot.name.clone(),
                value: Box::new(slot.init.clone()),
            }),
            DuringWait::Filled => {}
        }
        restore.push(WirInstr::GlobalSet {
            name: slot.name.clone(),
            value: Box::new(local_get(saved, &slot.ty)),
        });
    }
    let call = WirInstr::Call {
        func_id: import.clone(),
        args: params
            .iter()
            .enumerate()
            .map(|(i, ty)| local_get(WirLocals::param_id(i), ty))
            .collect(),
    };
    match results.as_slice() {
        [] => {
            body.push(call);
            body.extend(restore);
        }
        [ty] => {
            let result = locals.add("result", ty.clone());
            body.push(WirInstr::LocalSet {
                local: result,
                value: Box::new(call),
            });
            body.extend(restore);
            body.push(WirInstr::Return {
                value: Some(Box::new(local_get(result, ty))),
            });
        }
        [_, _, ..] => unreachable!("a suspending import answers one value at most"),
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
