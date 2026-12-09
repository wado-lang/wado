//! A worker's entry: the function `core:worker`'s `spawn` or `spawn_typed` was
//! given.
//!
//! A worker is another instance of the component, so a function value cannot
//! reach it, but the function's declaration can: every instance holds the same
//! code. Each function the program takes as a value of an entry's type is an
//! entry with an index. That type is `fn(Message) -> Message`, or a type a
//! `spawn_typed` call takes its entry at. One global per entry holds its
//! value, so every value of it is one object, and `entry_index` finds an entry
//! by identity. The worker's `respond` calls the entry at the index the host
//! hands it, a typed one through `core:message`'s `respond_typed`.

use std::cell::RefCell;
use std::rc::Rc;

use crate::ast::Visibility;
use crate::call_args::CallArgs;
use crate::hashmap::IndexMap;
use crate::module_source::ModuleSource;
use crate::name::{global_init_function, worker_entry_global};
use crate::package::Package;
use crate::tir::{
    CallArg, FunctionRef, GlobalInit, GlobalRole, LocalFrame, ResolvedType, TirBinaryOp, TirExpr,
    TirExprKind, TirFunction, TirGlobal, TirModule, TypeId, initializer_body, placeholder_value,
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

/// What starts a worker on a typed entry.
const SPAWN_TYPED: &str = "spawn_typed";

/// What `core:message` answers a typed entry's request through.
const RESPOND_TYPED: &str = "respond_typed";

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
    entries_in(modules, &worker.type_table.borrow(), &respond).1
}

/// [`worker_entries`], with the shapes an entry takes, given `core:worker`'s
/// `respond`. One table serves every module.
fn entries_in(
    modules: &IndexMap<ModuleSource, TirModule>,
    type_table: &TypeTable,
    respond: &Rc<RefCell<TirFunction>>,
) -> (EntryShapes, IndexMap<WorkerEntry, TypeId>) {
    let shapes = EntryShapes::in_program(modules, type_table, message_type(respond));
    let mut collector = EntryCollector {
        type_table,
        shapes: &shapes,
        entries: IndexMap::default(),
    };
    visit_bodies(modules, &mut collector);
    let entries = collector.entries;
    (shapes, entries)
}

fn visit_bodies(modules: &IndexMap<ModuleSource, TirModule>, visitor: &mut impl TirRefVisitor) {
    for module in modules.values() {
        for func in &module.functions {
            if let Some(body) = &func.borrow().body {
                visitor.visit_block(body);
            }
        }
    }
}

/// A function type's parameter and return type, effects aside, where it
/// takes one parameter and is not `fn mut`.
fn shape_of(type_table: &TypeTable, ty: TypeId) -> Option<(TypeId, TypeId)> {
    match type_table.get(ty) {
        ResolvedType::Function {
            is_mut: false,
            params,
            return_type,
            ..
        } => match params.as_slice() {
            [param] => Some((*param, *return_type)),
            _ => None,
        },
        _ => None,
    }
}

/// The shapes an entry's type takes: `fn(Message) -> Message`, then each
/// type a `spawn_typed` call takes its entry at. A call inside a generic
/// function takes it at a type parameter, and adds none.
struct EntryShapes {
    message: TypeId,
    shapes: Vec<(TypeId, TypeId)>,
}

impl EntryShapes {
    fn in_program(
        modules: &IndexMap<ModuleSource, TirModule>,
        type_table: &TypeTable,
        message: TypeId,
    ) -> Self {
        let mut finder = TypedSpawns {
            type_table,
            shapes: vec![(message, message)],
        };
        visit_bodies(modules, &mut finder);
        Self {
            message,
            shapes: finder.shapes,
        }
    }

    fn admits(&self, type_table: &TypeTable, ty: TypeId) -> bool {
        shape_of(type_table, ty).is_some_and(|shape| self.shapes.contains(&shape))
    }

    /// The `Req`, `Resp` and `E` of a typed entry of type `ty`, or `None`
    /// for an entry that takes and returns `Message`.
    fn typed(&self, type_table: &TypeTable, ty: TypeId) -> Option<[TypeId; 3]> {
        let (param, ret) = shape_of(type_table, ty).expect("an entry's type is a function's");
        if (param, ret) == (self.message, self.message) {
            return None;
        }
        let (ok, err) = type_table
            .as_result(ret)
            .expect("a typed entry returns a `Result`");
        Some([param, ok, err])
    }
}

/// Finds the types `spawn_typed` calls take their entries at.
struct TypedSpawns<'a> {
    type_table: &'a TypeTable,
    shapes: Vec<(TypeId, TypeId)>,
}

impl TirRefVisitor for TypedSpawns<'_> {
    fn visit_expr(&mut self, expr: &TirExpr) {
        if let TirExprKind::Call { func, args, .. } = &expr.kind
            && func.module_source.is_core_worker()
            && func.name == SPAWN_TYPED
        {
            let entry = &args.split().1[0].expr;
            if !self.type_table.contains_type_param(entry.type_id)
                && let Some(shape) = shape_of(self.type_table, entry.type_id)
                && !self.shapes.contains(&shape)
            {
                self.shapes.push(shape);
            }
        }
        self.walk_expr(expr);
    }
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

/// The entry a function value `expr` is, where it is one.
fn entry_of(expr: &TirExpr, type_table: &TypeTable, shapes: &EntryShapes) -> Option<WorkerEntry> {
    let TirExprKind::FuncRef {
        module_source,
        name,
        type_args,
        ..
    } = &expr.kind
    else {
        return None;
    };
    (type_args.is_empty() && shapes.admits(type_table, expr.type_id)).then(|| WorkerEntry {
        module: (**module_source).clone(),
        name: name.clone(),
    })
}

struct EntryCollector<'a> {
    type_table: &'a TypeTable,
    shapes: &'a EntryShapes,
    entries: IndexMap<WorkerEntry, TypeId>,
}

impl TirRefVisitor for EntryCollector<'_> {
    fn visit_expr(&mut self, expr: &TirExpr) {
        if let Some(entry) = entry_of(expr, self.type_table, self.shapes) {
            self.entries.entry(entry).or_insert(expr.type_id);
        }
        self.walk_expr(expr);
    }
}

/// Reads each entry's value out of its global.
struct EntryRewriter<'a> {
    type_table: &'a TypeTable,
    shapes: &'a EntryShapes,
    globals: &'a IndexMap<WorkerEntry, String>,
    worker: &'a ModuleSource,
}

impl TirMutVisitor for EntryRewriter<'_> {
    fn visit_expr(&mut self, expr: &mut TirExpr) {
        if let Some(entry) = entry_of(expr, self.type_table, self.shapes) {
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
    let (shapes, entries) = entries_in(&project.tir_modules, &type_table_rc.borrow(), &respond);
    if entries.is_empty() {
        return;
    }
    let respond_typed = project
        .tir_modules
        .values()
        .find(|m| m.module_source.is_core_message())
        .and_then(|message| {
            let respond_typed = stub(message, RESPOND_TYPED)?;
            Some(FunctionRef::from_resolved(
                &respond_typed.borrow(),
                message.module_source.clone(),
            ))
        });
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
            shapes: &shapes,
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
            TirExprKind::func_ref(entry.module.clone(), entry.name.clone(), Vec::new(), None),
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
    write_respond(
        &respond,
        &entries,
        &shapes,
        respond_typed.as_ref(),
        &type_table_rc.borrow(),
    );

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

/// `respond(index, request)`: what the entry at `index` answers. A typed
/// entry answers through `respond_typed`, which `spawn_typed` keeps.
fn write_respond(
    func: &Rc<RefCell<TirFunction>>,
    entries: &IndexMap<WorkerEntry, TypeId>,
    shapes: &EntryShapes,
    respond_typed: Option<&FunctionRef>,
    type_table: &TypeTable,
) {
    let mut func = func.borrow_mut();
    let (index_ty, message) = (func.params[0].type_id, func.params[1].type_id);
    let request = || local_ref(1, "request", message);
    let stmts = entries
        .iter()
        .enumerate()
        .map(|(index, (entry, &ty))| {
            let is_it = binary(
                TirBinaryOp::Eq,
                local_ref(0, "index", index_ty),
                u32_literal(index),
                TypeTable::BOOL,
            );
            let answered = match shapes.typed(type_table, ty) {
                None => entry_call(&entry.name, vec![request()], message, entry.module.clone()),
                Some(type_args) => {
                    let value = TirExpr::new(
                        TirExprKind::func_ref(
                            entry.module.clone(),
                            entry.name.clone(),
                            Vec::new(),
                            None,
                        ),
                        ty,
                        synth_span(),
                    );
                    let respond_typed = respond_typed
                        .expect("`spawn_typed` keeps `core:message`'s `respond_typed`");
                    TirExpr::new(
                        TirExprKind::Call {
                            func: Box::new(respond_typed.clone()),
                            type_args: type_args.to_vec(),
                            args: CallArgs::free(vec![
                                CallArg::new(request(), false),
                                CallArg::new(value, false),
                            ]),
                        },
                        message,
                        synth_span(),
                    )
                }
            };
            if_stmt(is_it, block(vec![return_stmt(Some(answered))]), None)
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
