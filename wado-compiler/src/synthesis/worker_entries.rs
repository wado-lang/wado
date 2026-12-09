//! A worker's entry: the function `core:worker`'s `spawn` or `spawn_typed` was
//! given.
//!
//! A worker is another instance of the component, so a function value cannot
//! reach it, but the function's declaration can: every instance holds the same
//! code. Each function the program takes as a value of an entry's type is an
//! entry with an index. That type is `fn(Message) -> Message`, or
//! `fn(Req) -> Result<Resp, E>` where some reference to `spawn_typed` takes
//! `Req`, `Resp` and `E` as its type arguments. One global per entry holds its
//! value, so every value of it is one object, and `entry_index` finds an entry
//! by identity. The worker's `respond` calls the entry at the index the host
//! hands it, a typed one through `core:message`'s `respond_typed`.

use std::cell::RefCell;
use std::rc::Rc;

use crate::ast::Visibility;
use crate::call_args::CallArgs;
use crate::compiler_item::CompilerItem;
use crate::defs::DefId;
use crate::hashmap::IndexMap;
use crate::module_source::ModuleSource;
use crate::name::{global_init_function, worker_entry_global};
use crate::package::Package;
use crate::tir::{
    CallArg, FunctionRef, GlobalInit, GlobalRole, LocalFrame, ResolvedType, TemplateId,
    TirBinaryOp, TirExpr, TirExprKind, TirFunction, TirGlobal, TirModule, TypeId, initializer_body,
    placeholder_value,
};
use crate::tir_visitor::{TirMutVisitor, TirRefVisitor};
use crate::type_table::TypeTable;
use crate::world_registry::{WorldExportInfo, worker_exports};

use super::common::{
    binary, block, entry_call, expr_stmt, if_stmt, local_ref, option_none, option_some,
    return_stmt, synth_span, unreachable_call,
};

/// A function declaration a worker may run: `name` in `module`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct WorkerEntry {
    pub module: ModuleSource,
    pub name: String,
}

/// What a worker's `respond` calls an entry with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EntryKind {
    /// `fn(Message) -> Message`, called directly.
    Message,
    /// `fn(Req) -> Result<Resp, E>`, called through `respond_typed` at these
    /// `Req`, `Resp` and `E`.
    Typed([TypeId; 3]),
}

/// The kinds of entry the program has: every `Message` entry, and the typed
/// ones at the type arguments of some reference to `spawn_typed`. A reference
/// inside a generic function takes them at type parameters, and adds none.
struct EntryKinds {
    message: TypeId,
    typed: Vec<[TypeId; 3]>,
}

impl EntryKinds {
    /// The kind of entry a value of type `ty` would be, admitted or not.
    fn shape(&self, type_table: &TypeTable, ty: TypeId) -> Option<EntryKind> {
        let ResolvedType::Function {
            is_mut: false,
            params,
            return_type,
            ..
        } = type_table.get(ty)
        else {
            return None;
        };
        let [param] = params.as_slice() else {
            return None;
        };
        if (*param, *return_type) == (self.message, self.message) {
            return Some(EntryKind::Message);
        }
        let (ok, err) = type_table.as_result(*return_type)?;
        Some(EntryKind::Typed([*param, ok, err]))
    }

    /// The kind of entry a value of type `ty` is, where the program admits one.
    fn admitted(&self, type_table: &TypeTable, ty: TypeId) -> Option<EntryKind> {
        self.shape(type_table, ty).filter(|kind| match kind {
            EntryKind::Message => true,
            EntryKind::Typed(types) => self.typed.contains(types),
        })
    }
}

/// What `core:worker` and `core:message` declare for this pass, where the
/// program starts a worker: only `spawn` keeps `respond`.
struct WorkerItems {
    module: ModuleSource,
    entry_index: Rc<RefCell<TirFunction>>,
    respond: Rc<RefCell<TirFunction>>,
    spawn_typed: Option<DefId>,
    respond_typed: Option<FunctionRef>,
}

impl WorkerItems {
    fn find(modules: &IndexMap<ModuleSource, TirModule>) -> Option<Self> {
        let worker = modules
            .values()
            .find(|m| m.module_source.is_core_worker())?;
        let respond = item_function(worker, CompilerItem::WorkerRespond)?;
        let message = modules.values().find(|m| m.module_source.is_core_message());
        Some(Self {
            module: worker.module_source.clone(),
            entry_index: item_function(worker, CompilerItem::WorkerEntryIndex)
                .expect("`spawn` keeps `entry_index`"),
            respond,
            spawn_typed: item_function(worker, CompilerItem::WorkerSpawnTyped)
                .and_then(|f| f.borrow().template_id()?.def()),
            respond_typed: message.and_then(|message| {
                let func = item_function(message, CompilerItem::MessageRespondTyped)?;
                let func =
                    FunctionRef::from_resolved(&func.borrow(), message.module_source.clone());
                Some(func)
            }),
        })
    }

    /// The type an entry takes and returns, read off `respond`'s request.
    fn message(&self) -> TypeId {
        self.respond.borrow().params[1].type_id
    }
}

/// The function `module` declares as `item`.
fn item_function(module: &TirModule, item: CompilerItem) -> Option<Rc<RefCell<TirFunction>>> {
    module
        .functions
        .iter()
        .find(|f| f.borrow().compiler_item == Some(item))
        .cloned()
}

/// Every entry the program takes, in the order the modules hold them, with the
/// type of the first value taken of each: none when it starts no worker.
pub fn worker_entries(
    modules: &IndexMap<ModuleSource, TirModule>,
) -> IndexMap<WorkerEntry, TypeId> {
    let Some(items) = WorkerItems::find(modules) else {
        return IndexMap::default();
    };
    let type_table = modules[&items.module].type_table.borrow();
    entries_in(modules, &type_table, &items).1
}

/// [`worker_entries`], with the kinds of entry it admits. One table serves
/// every module.
fn entries_in(
    modules: &IndexMap<ModuleSource, TirModule>,
    type_table: &TypeTable,
    items: &WorkerItems,
) -> (EntryKinds, IndexMap<WorkerEntry, TypeId>) {
    let mut finder = EntryFinder {
        type_table,
        spawn_typed: items.spawn_typed,
        kinds: EntryKinds {
            message: items.message(),
            typed: Vec::new(),
        },
        candidates: IndexMap::default(),
    };
    for module in modules.values() {
        for func in &module.functions {
            if let Some(body) = &func.borrow().body {
                finder.visit_block(body);
            }
        }
    }
    let EntryFinder {
        kinds, candidates, ..
    } = finder;
    let entries = candidates
        .into_iter()
        .filter(|&(_, ty)| kinds.admitted(type_table, ty).is_some())
        .collect();
    (kinds, entries)
}

/// The entry a function value `expr` would be, of the kind its type has.
fn candidate(expr: &TirExpr, type_table: &TypeTable, kinds: &EntryKinds) -> Option<WorkerEntry> {
    let TirExprKind::FuncRef {
        module_source,
        name,
        type_args,
        ..
    } = &expr.kind
    else {
        return None;
    };
    (type_args.is_empty() && kinds.shape(type_table, expr.type_id).is_some()).then(|| WorkerEntry {
        module: (**module_source).clone(),
        name: name.clone(),
    })
}

/// In one walk, the type arguments of every reference to `spawn_typed`, and
/// every function value that may be an entry, admitted once the walk is done.
struct EntryFinder<'a> {
    type_table: &'a TypeTable,
    spawn_typed: Option<DefId>,
    kinds: EntryKinds,
    candidates: IndexMap<WorkerEntry, TypeId>,
}

impl EntryFinder<'_> {
    /// Admit the typed entries a reference to `template` at `type_args`
    /// names, where it is `spawn_typed` at concrete types.
    fn reference(&mut self, template: Option<&TemplateId>, type_args: &[TypeId]) {
        let is_spawn_typed =
            self.spawn_typed.is_some() && template.and_then(TemplateId::def) == self.spawn_typed;
        if !is_spawn_typed
            || type_args
                .iter()
                .any(|&ty| self.type_table.contains_type_param(ty))
        {
            return;
        }
        let types: [TypeId; 3] = type_args
            .try_into()
            .expect("`spawn_typed` takes `Req`, `Resp` and `E`");
        if !self.kinds.typed.contains(&types) {
            self.kinds.typed.push(types);
        }
    }
}

impl TirRefVisitor for EntryFinder<'_> {
    fn visit_expr(&mut self, expr: &TirExpr) {
        match &expr.kind {
            TirExprKind::Call {
                func, type_args, ..
            } => self.reference(func.template.as_ref(), type_args),
            TirExprKind::FuncRef {
                template,
                type_args,
                ..
            } => self.reference(template.as_deref(), type_args),
            _ => {}
        }
        if let Some(entry) = candidate(expr, self.type_table, &self.kinds) {
            self.candidates.entry(entry).or_insert(expr.type_id);
        }
        self.walk_expr(expr);
    }
}

/// Reads each entry's value out of its global.
struct EntryRewriter<'a> {
    type_table: &'a TypeTable,
    kinds: &'a EntryKinds,
    globals: &'a IndexMap<WorkerEntry, String>,
    worker: &'a ModuleSource,
}

impl TirMutVisitor for EntryRewriter<'_> {
    fn visit_expr(&mut self, expr: &mut TirExpr) {
        if let Some(entry) = candidate(expr, self.type_table, self.kinds)
            && let Some(global) = self.globals.get(&entry)
        {
            expr.kind = TirExprKind::GlobalVarGet {
                module_source: self.worker.clone(),
                name: global.clone(),
            };
            return;
        }
        self.walk_expr(expr);
    }
}

/// The entries, each with its global and the type of its value.
struct EntryGlobals<'a> {
    worker: &'a ModuleSource,
    entries: &'a IndexMap<WorkerEntry, TypeId>,
    globals: &'a IndexMap<WorkerEntry, String>,
}

impl EntryGlobals<'_> {
    /// The value of the entry at `index`, read from its global.
    fn value(&self, index: usize) -> TirExpr {
        let (entry, &ty) = self.entries.get_index(index).expect("an entry's index");
        TirExpr::new(
            TirExprKind::GlobalVarGet {
                module_source: self.worker.clone(),
                name: self.globals[entry].clone(),
            },
            ty,
            synth_span(),
        )
    }
}

/// Give each entry its global, read every value of it from there, and write
/// `entry_index` and `respond`. The program then exports `core:worker/respond`.
pub fn synthesize_worker_entries(project: &mut Package) {
    let Some(items) = WorkerItems::find(&project.tir_modules) else {
        return;
    };
    let type_table_rc = Rc::clone(&project.tir_modules[&items.module].type_table);
    let (kinds, entries) = entries_in(&project.tir_modules, &type_table_rc.borrow(), &items);
    if entries.is_empty() {
        return;
    }
    let globals: IndexMap<WorkerEntry, String> = entries
        .keys()
        .enumerate()
        .map(|(index, entry)| (entry.clone(), worker_entry_global(index)))
        .collect();

    {
        let type_table = type_table_rc.borrow();
        let mut rewriter = EntryRewriter {
            type_table: &type_table,
            kinds: &kinds,
            globals: &globals,
            worker: &items.module,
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
        .get_mut(&items.module)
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
                items.module.clone(),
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
            module_source: items.module.clone(),
            span,
            role: GlobalRole::Persistent,
        });
    }

    let values = EntryGlobals {
        worker: &items.module,
        entries: &entries,
        globals: &globals,
    };
    let type_table = type_table_rc.borrow();
    write_entry_index(&items.entry_index, &values, &type_table);
    write_respond(&items, &values, &kinds, &type_table);

    let respond_name = items.respond.borrow().name.clone();
    project.interface_exports = worker_exports(&project.cm_interface_registry)
        .into_iter()
        .map(|export| WorldExportInfo {
            reexport_origin: Some((items.module.clone(), respond_name.clone())),
            ..export
        })
        .collect();
}

/// `entry_index(entry)`: the index of the entry `entry` is one value of.
fn write_entry_index(
    func: &Rc<RefCell<TirFunction>>,
    values: &EntryGlobals<'_>,
    type_table: &TypeTable,
) {
    let mut func = func.borrow_mut();
    let (entry_ty, option_ty) = (func.params[0].type_id, func.return_type);
    let mut stmts: Vec<_> = (0..values.entries.len())
        .map(|index| {
            let differs = binary(
                TirBinaryOp::NotIdentical,
                local_ref(0, "entry", entry_ty),
                values.value(index),
                TypeTable::BOOL,
            );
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
    items: &WorkerItems,
    values: &EntryGlobals<'_>,
    kinds: &EntryKinds,
    type_table: &TypeTable,
) {
    let mut func = items.respond.borrow_mut();
    let (index_ty, message) = (func.params[0].type_id, func.params[1].type_id);
    let request = || local_ref(1, "request", message);
    let stmts = values
        .entries
        .iter()
        .enumerate()
        .map(|(index, (entry, &ty))| {
            let is_it = binary(
                TirBinaryOp::Eq,
                local_ref(0, "index", index_ty),
                u32_literal(index),
                TypeTable::BOOL,
            );
            let answered = match kinds.admitted(type_table, ty) {
                Some(EntryKind::Message) => {
                    entry_call(&entry.name, vec![request()], message, entry.module.clone())
                }
                Some(EntryKind::Typed(types)) => {
                    let respond_typed = items
                        .respond_typed
                        .clone()
                        .expect("`spawn_typed` keeps `core:message`'s `respond_typed`");
                    TirExpr::new(
                        TirExprKind::Call {
                            func: Box::new(respond_typed),
                            type_args: types.to_vec(),
                            args: CallArgs::free(vec![
                                CallArg::new(request(), false),
                                CallArg::new(values.value(index), false),
                            ]),
                        },
                        message,
                        synth_span(),
                    )
                }
                None => unreachable!("every entry is of a kind the program admits"),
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
