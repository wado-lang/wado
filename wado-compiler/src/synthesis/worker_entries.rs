//! A worker's entry: the function `core:worker`'s `spawn` was given.
//!
//! A worker is another instance of the component, so a function value cannot
//! reach it, but the function's declaration can: every instance holds the same
//! code. Each function the program takes as a value of an entry's type,
//! `fn(Message) -> Message`, is an entry with an index. One global per entry
//! holds its value, so every value of it is one object, and `entry_index`
//! finds an entry by identity. The worker's `respond` calls the entry at the
//! index the host hands it.

use std::cell::RefCell;
use std::rc::Rc;

use crate::ast::Visibility;
use crate::hashmap::IndexMap;
use crate::module_source::ModuleSource;
use crate::name::{global_init_function, worker_entry_global};
use crate::package::Package;
use crate::tir::{
    GlobalInit, GlobalRole, LocalFrame, ResolvedType, TirBinaryOp, TirExpr, TirExprKind,
    TirFunction, TirGlobal, TirModule, TypeId, initializer_body, placeholder_value,
};
use crate::tir_visitor::{TirMutVisitor, TirRefVisitor};
use crate::type_table::TypeTable;
use crate::world_registry::{WorldExportInfo, worker_exports};

use super::common::{
    binary, block, entry_call, expr_stmt, if_stmt, local_ref, option_none, option_some,
    return_stmt, synth_span, unreachable_call,
};

/// What `spawn` turns an entry into, written by this pass.
const ENTRY_INDEX: &str = "entry_index";

/// What a worker runs, exported as `core:worker/respond`.
const RESPOND: &str = "respond";

/// A function declaration a worker may run: `name` in `module`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct WorkerEntry {
    pub module: ModuleSource,
    pub name: String,
}

/// Every entry the program takes, in the order the modules hold them, with the
/// type of the first value taken of each: none when it starts no worker.
pub fn worker_entries(
    modules: &IndexMap<ModuleSource, TirModule>,
) -> IndexMap<WorkerEntry, TypeId> {
    let Some((worker, respond)) = worker_module(modules) else {
        return IndexMap::default();
    };
    entries_in(modules, &worker.type_table.borrow(), message_type(&respond))
}

/// [`worker_entries`], given what `core:worker` declares. One table serves
/// every module.
fn entries_in(
    modules: &IndexMap<ModuleSource, TirModule>,
    type_table: &TypeTable,
    message: TypeId,
) -> IndexMap<WorkerEntry, TypeId> {
    let mut collector = EntryCollector {
        type_table,
        message,
        entries: IndexMap::default(),
    };
    for module in modules.values() {
        for func in &module.functions {
            if let Some(body) = &func.borrow().body {
                collector.visit_block(body);
            }
        }
    }
    collector.entries
}

/// `core:worker` and its `respond`, where the program starts a worker: only
/// `spawn` keeps `respond`.
fn worker_module(
    modules: &IndexMap<ModuleSource, TirModule>,
) -> Option<(&TirModule, Rc<RefCell<TirFunction>>)> {
    let worker = modules
        .values()
        .find(|m| m.module_source.is_core_worker())?;
    Some((worker, stub(worker, RESPOND)?))
}

/// The type an entry takes and returns, read off `respond`'s request.
fn message_type(respond: &Rc<RefCell<TirFunction>>) -> TypeId {
    respond.borrow().params[1].type_id
}

/// The function `core:worker` declares as `name`, whose body this pass writes.
fn stub(worker: &TirModule, name: &str) -> Option<Rc<RefCell<TirFunction>>> {
    worker
        .functions
        .iter()
        .find(|f| f.borrow().name == name)
        .cloned()
}

/// Whether `ty` is an entry's type, whatever it performs.
fn is_entry_type(type_table: &TypeTable, ty: TypeId, message: TypeId) -> bool {
    matches!(
        type_table.get(ty),
        ResolvedType::Function { is_mut: false, params, return_type, .. }
            if params.as_slice() == [message] && *return_type == message
    )
}

/// The entry a function value `expr` is, where it is one.
fn entry_of(expr: &TirExpr, type_table: &TypeTable, message: TypeId) -> Option<WorkerEntry> {
    let TirExprKind::FuncRef {
        module_source,
        name,
        type_args,
        ..
    } = &expr.kind
    else {
        return None;
    };
    (type_args.is_empty() && is_entry_type(type_table, expr.type_id, message)).then(|| {
        WorkerEntry {
            module: module_source.clone(),
            name: name.clone(),
        }
    })
}

struct EntryCollector<'a> {
    type_table: &'a TypeTable,
    message: TypeId,
    entries: IndexMap<WorkerEntry, TypeId>,
}

impl TirRefVisitor for EntryCollector<'_> {
    fn visit_expr(&mut self, expr: &TirExpr) {
        if let Some(entry) = entry_of(expr, self.type_table, self.message) {
            self.entries.entry(entry).or_insert(expr.type_id);
        }
        self.walk_expr(expr);
    }
}

/// Reads each entry's value out of its global.
struct EntryRewriter<'a> {
    type_table: &'a TypeTable,
    message: TypeId,
    globals: &'a IndexMap<WorkerEntry, String>,
    worker: &'a ModuleSource,
}

impl TirMutVisitor for EntryRewriter<'_> {
    fn visit_expr(&mut self, expr: &mut TirExpr) {
        if let Some(entry) = entry_of(expr, self.type_table, self.message) {
            expr.kind = TirExprKind::GlobalVarGet {
                module_source: self.worker.clone(),
                name: self.globals[&entry].clone(),
            };
            return;
        }
        self.walk_expr(expr);
    }
}

/// Give each entry its global, read every value of it from there, and write
/// `entry_index` and `respond`. The program then exports `core:worker/respond`.
pub fn synthesize_worker_entries(project: &mut Package) {
    let Some((worker, respond)) = worker_module(&project.tir_modules) else {
        return;
    };
    let type_table_rc = Rc::clone(&worker.type_table);
    let message = message_type(&respond);
    let entries = entries_in(&project.tir_modules, &type_table_rc.borrow(), message);
    if entries.is_empty() {
        return;
    }
    let worker_source = worker.module_source.clone();
    let entry_index = stub(worker, ENTRY_INDEX).expect("`spawn` keeps `entry_index`");
    let globals: IndexMap<WorkerEntry, String> = entries
        .keys()
        .enumerate()
        .map(|(index, entry)| (entry.clone(), worker_entry_global(index)))
        .collect();

    {
        let type_table = type_table_rc.borrow();
        let mut rewriter = EntryRewriter {
            type_table: &type_table,
            message,
            globals: &globals,
            worker: &worker_source,
        };
        for module in project.tir_modules.values() {
            for func in &module.functions {
                if let Some(body) = &mut func.borrow_mut().body {
                    rewriter.visit_block(body);
                }
            }
        }
    }

    let span = synth_span();
    let worker = project
        .tir_modules
        .get_mut(&worker_source)
        .expect("`core:worker` is loaded");
    for (entry, &ty) in &entries {
        let name = globals[entry].clone();
        let value = TirExpr::new(
            TirExprKind::FuncRef {
                module_source: entry.module.clone(),
                name: entry.name.clone(),
                type_args: Vec::new(),
                template: None,
            },
            ty,
            span,
        );
        let placeholder = placeholder_value(ty, &type_table_rc.borrow(), span);
        worker
            .functions
            .push(Rc::new(RefCell::new(TirFunction::synthesized(
                worker_source.clone(),
                global_init_function(&name),
                ty,
                initializer_body(value, span),
                LocalFrame::default(),
                span,
            ))));
        worker.globals.push(TirGlobal {
            name,
            ty,
            init: GlobalInit::Deferred(placeholder),
            param: None,
            wado_mutable: false,
            visibility: Visibility::Private,
            module_source: worker_source.clone(),
            span,
            role: GlobalRole::Persistent,
        });
    }

    write_entry_index(
        &entry_index,
        &globals,
        &worker_source,
        &type_table_rc.borrow(),
    );
    write_respond(&respond, &entries);

    project.interface_exports = worker_exports(&project.cm_interface_registry)
        .into_iter()
        .map(|export| WorldExportInfo {
            reexport_origin: Some((worker_source.clone(), RESPOND.to_string())),
            ..export
        })
        .collect();
}

/// `entry_index(entry)`: the index of the entry `entry` is one value of.
fn write_entry_index(
    func: &Rc<RefCell<TirFunction>>,
    globals: &IndexMap<WorkerEntry, String>,
    worker: &ModuleSource,
    type_table: &TypeTable,
) {
    let mut func = func.borrow_mut();
    let param = &func.params[0];
    let (entry_ty, option_ty) = (param.type_id, func.return_type);
    let entry = || local_ref(0, "entry", entry_ty);
    let mut stmts: Vec<_> = globals
        .values()
        .enumerate()
        .map(|(index, global)| {
            let other = TirExpr::new(
                TirExprKind::GlobalVarGet {
                    module_source: worker.clone(),
                    name: global.clone(),
                },
                entry_ty,
                synth_span(),
            );
            let differs = binary(TirBinaryOp::NotIdentical, entry(), other, TypeTable::BOOL);
            let found = option_some(u32_literal(index), option_ty, type_table.compiler_items());
            if_stmt(
                differs,
                block(Vec::new()),
                Some(block(vec![return_stmt(Some(found))])),
            )
        })
        .collect();
    stmts.push(return_stmt(Some(option_none(
        option_ty,
        type_table.compiler_items(),
    ))));
    func.body = Some(block(stmts));
}

/// `respond(index, request)`: what the entry at `index` answers.
fn write_respond(func: &Rc<RefCell<TirFunction>>, entries: &IndexMap<WorkerEntry, TypeId>) {
    let mut func = func.borrow_mut();
    let (index_ty, message) = (func.params[0].type_id, func.params[1].type_id);
    let stmts = entries
        .keys()
        .enumerate()
        .map(|(index, entry)| {
            let is_it = binary(
                TirBinaryOp::Eq,
                local_ref(0, "index", index_ty),
                u32_literal(index),
                TypeTable::BOOL,
            );
            let answer = entry_call(
                &entry.name,
                vec![local_ref(1, "request", message)],
                message,
                entry.module.clone(),
            );
            if_stmt(is_it, block(vec![return_stmt(Some(answer))]), None)
        })
        .chain(std::iter::once(expr_stmt(unreachable_call(
            message,
            synth_span(),
        ))))
        .collect();
    func.body = Some(block(stmts));
}

fn u32_literal(value: usize) -> TirExpr {
    TirExpr::new(
        TirExprKind::IntLiteral {
            value: u64::try_from(value).expect("an index fits in a u64"),
            repr: value.to_string(),
        },
        TypeTable::U32,
        synth_span(),
    )
}
