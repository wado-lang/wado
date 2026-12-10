//! A worker's entry: the function `core:worker`'s `spawn` or `spawn_typed` was
//! given.
//!
//! A worker is another instance of the component, so a function value cannot
//! reach it, but the function's declaration can: every instance holds the same
//! code. `spawn` and `spawn_typed` hand their entry to `entry_index<F>`, and
//! each instance of it monomorphization leaves names an entry's type: `F` is
//! `fn(Message) -> Message`, or `fn(Req) -> Result<Resp, E>` at the types some
//! `spawn_typed` instance takes, generic callers included. Each function the
//! program takes as a value of one of those types is an entry with an index.
//! One global per entry holds its value, so every value of it is one object,
//! and `entry_index` finds an entry by identity. The worker's `respond` calls
//! the entry at the index the host hands it, a typed one through the instance
//! of `core:message`'s `respond_typed` at its types.

use std::cell::RefCell;
use std::rc::Rc;

use crate::ast::Visibility;
use crate::call_args::CallArgs;
use crate::compiler_item::CompilerItem;
use crate::defs::DefId;
use crate::flat_package::FlatPackage;
use crate::hashmap::{IndexMap, IndexSet};
use crate::module_source::ModuleSource;
use crate::name::{global_init_function, worker_entry_global};
use crate::package::Package;
use crate::tir::{
    CallArg, EffectRef, FunctionRef, GlobalInit, GlobalRole, LocalFrame, ResolvedType, TirBinaryOp,
    TirExpr, TirExprKind, TirFunction, TirGlobal, TirModule, TypeId, initializer_body,
    placeholder_value,
};
use crate::tir_visitor::{TirMutVisitor, TirRefVisitor};
use crate::type_table::TypeTable;
use crate::world_registry::{WorldExportInfo, worker_exports};

use super::common::{
    binary, block, entry_call, expr_stmt, if_stmt, local_ref, option_none, option_some,
    return_stmt, synth_span, unreachable_call,
};

/// `core:worker` and its `respond`, where the program starts a worker: where a
/// module other than `core:worker` names one of its functions that reaches
/// `entry_index`, `spawn` or `spawn_typed`.
fn kept_respond(
    modules: &IndexMap<ModuleSource, TirModule>,
) -> Option<(ModuleSource, Rc<RefCell<TirFunction>>)> {
    let worker = modules
        .values()
        .find(|m| m.module_source.is_core_worker())?;
    let def = |func: &TirFunction| func.template_id().and_then(|t| t.def());
    let mut starters: IndexSet<DefId> = worker
        .functions
        .iter()
        .map(|f| f.borrow())
        .filter(|f| f.compiler_item == Some(CompilerItem::WorkerEntryIndex))
        .map(|f| def(&f).expect("`entry_index` is a written declaration"))
        .collect();
    loop {
        let known = starters.len();
        for func in &worker.functions {
            let func = func.borrow();
            if names_any(&func, &starters)
                && let Some(id) = def(&func)
            {
                starters.insert(id);
            }
        }
        if starters.len() == known {
            break;
        }
    }
    let starts = modules
        .values()
        .filter(|m| !m.module_source.is_core_worker())
        .flat_map(|m| &m.functions)
        .any(|f| names_any(&f.borrow(), &starters));
    let respond = worker
        .functions
        .iter()
        .find(|f| f.borrow().compiler_item == Some(CompilerItem::WorkerRespond))
        .cloned()?;
    starts.then(|| (worker.module_source.clone(), respond))
}

/// Whether `func`'s body calls one of `functions` or takes one as a value.
fn names_any(func: &TirFunction, functions: &IndexSet<DefId>) -> bool {
    let mut finder = NameFinder {
        functions,
        found: false,
    };
    if let Some(body) = &func.body {
        finder.visit_block(body);
    }
    finder.found
}

struct NameFinder<'a> {
    functions: &'a IndexSet<DefId>,
    found: bool,
}

impl TirRefVisitor for NameFinder<'_> {
    fn visit_expr(&mut self, expr: &TirExpr) {
        if expr
            .kind
            .reached_def()
            .is_some_and(|def| self.functions.contains(&def))
        {
            self.found = true;
        }
        if !self.found {
            self.walk_expr(expr);
        }
    }
}

/// Whether the program starts a worker, and so exports `core:worker/respond`.
pub fn starts_workers(modules: &IndexMap<ModuleSource, TirModule>) -> bool {
    kept_respond(modules).is_some()
}

/// Export `core:worker/respond` where the program starts a worker. Its body,
/// and the entries it answers with, wait for monomorphization:
/// [`synthesize_worker_entries`].
pub fn synthesize_worker_export(project: &mut Package) {
    let Some((worker, respond)) = kept_respond(&project.tir_modules) else {
        return;
    };
    let origin = (worker, respond.borrow().name.clone());
    project.interface_exports = worker_exports(&project.cm_interface_registry)
        .into_iter()
        .map(|export| WorldExportInfo {
            reexport_origin: Some(origin.clone()),
            ..export
        })
        .collect();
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

/// The kind of entry a value of type `ty` would be, effects aside.
fn kind_of(type_table: &TypeTable, message: TypeId, ty: TypeId) -> Option<EntryKind> {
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
    if (*param, *return_type) == (message, message) {
        return Some(EntryKind::Message);
    }
    let (ok, err) = type_table.as_result(*return_type)?;
    Some(EntryKind::Typed([*param, ok, err]))
}

/// A function declaration a worker may run: `name` in `module`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct WorkerEntry {
    module: ModuleSource,
    name: String,
}

/// The effects a value of the function type `ty` may perform.
fn effects_of(type_table: &TypeTable, ty: TypeId) -> &[EffectRef] {
    let ResolvedType::Function { effects, .. } = type_table.get(ty) else {
        unreachable!("an entry is a function");
    };
    effects
}

/// The types the program starts workers at, read off the instances of
/// `entry_index`.
struct EntryKinds<'a> {
    type_table: &'a TypeTable,
    message: TypeId,
    started: Vec<TypeId>,
}

impl EntryKinds<'_> {
    /// Whether a value of type `ty` can be handed on as a value of the entry
    /// type `started`: of its kind, and performing none of the effects it does
    /// not admit.
    fn admits(&self, started: TypeId, ty: TypeId) -> bool {
        let admitted = effects_of(self.type_table, started);
        kind_of(self.type_table, self.message, started)
            == kind_of(self.type_table, self.message, ty)
            && effects_of(self.type_table, ty)
                .iter()
                .all(|effect| admitted.contains(effect))
    }

    /// The entry the function value `expr` is, where a worker can start on it,
    /// of the kind its type has.
    fn entry(&self, expr: &TirExpr) -> Option<(WorkerEntry, EntryKind)> {
        let TirExprKind::FuncRef {
            module_source,
            name,
            type_args,
            ..
        } = &expr.kind
        else {
            return None;
        };
        let kind = kind_of(self.type_table, self.message, expr.type_id).filter(|_| {
            type_args.is_empty()
                && self
                    .started
                    .iter()
                    .any(|&started| self.admits(started, expr.type_id))
        })?;
        let entry = WorkerEntry {
            module: (**module_source).clone(),
            name: name.clone(),
        };
        Some((entry, kind))
    }
}

/// Every entry, with its kind and the type of the first value taken of it.
struct EntryCollector<'a, 'b> {
    kinds: &'b EntryKinds<'a>,
    entries: IndexMap<WorkerEntry, (EntryKind, TypeId)>,
}

impl TirRefVisitor for EntryCollector<'_, '_> {
    fn visit_expr(&mut self, expr: &TirExpr) {
        if let Some((entry, kind)) = self.kinds.entry(expr) {
            self.entries.entry(entry).or_insert((kind, expr.type_id));
        }
        self.walk_expr(expr);
    }
}

/// Reads each entry's value out of its global.
struct EntryRewriter<'a, 'b> {
    kinds: &'b EntryKinds<'a>,
    entries: &'b IndexMap<WorkerEntry, (EntryKind, TypeId)>,
    worker: &'b ModuleSource,
}

impl TirMutVisitor for EntryRewriter<'_, '_> {
    fn visit_expr(&mut self, expr: &mut TirExpr) {
        if let Some((entry, _)) = self.kinds.entry(expr) {
            let index = self
                .entries
                .get_index_of(&entry)
                .expect("the collector found every entry");
            expr.kind = TirExprKind::GlobalVarGet {
                module_source: self.worker.clone(),
                name: worker_entry_global(index),
            };
            return;
        }
        self.walk_expr(expr);
    }
}

/// The monomorphized functions declared as `item`.
fn instances(flat: &FlatPackage, item: CompilerItem) -> Vec<Rc<RefCell<TirFunction>>> {
    flat.functions
        .iter()
        .filter(|f| {
            let f = f.borrow();
            f.compiler_item == Some(item)
                && f.type_params.is_empty()
                && f.impl_type_params.is_empty()
        })
        .cloned()
        .collect()
}

/// Give each entry its global, read every value of it from there, and write
/// every instance of `entry_index`, and `respond`.
pub fn synthesize_worker_entries(flat: &mut FlatPackage) {
    let entry_indexes = instances(flat, CompilerItem::WorkerEntryIndex);
    let responds = instances(flat, CompilerItem::WorkerRespond);
    let [respond] = responds.as_slice() else {
        assert!(
            responds.is_empty() && entry_indexes.is_empty(),
            "a program that starts a worker exports one `respond`"
        );
        return;
    };
    if entry_indexes.is_empty() {
        return;
    }
    let respond = Rc::clone(respond);
    let type_table_rc = Rc::clone(&flat.type_table);
    let type_table = type_table_rc.borrow();
    let message = respond.borrow().params[1].type_id;
    let started: Vec<TypeId> = entry_indexes
        .iter()
        .map(|func| func.borrow().params[0].type_id)
        .collect();
    for &ty in &started {
        assert!(
            kind_of(&type_table, message, ty).is_some(),
            "`spawn` and `spawn_typed` hand `entry_index` an entry's type"
        );
    }
    let kinds = EntryKinds {
        type_table: &type_table,
        message,
        started,
    };

    let mut collector = EntryCollector {
        kinds: &kinds,
        entries: IndexMap::default(),
    };
    for func in &flat.functions {
        if let Some(body) = &func.borrow().body {
            collector.visit_block(body);
        }
    }
    let entries = collector.entries;
    let worker = respond.borrow().module_source.clone();
    assert!(worker.is_core_worker(), "link names `respond`'s module");

    let mut rewriter = EntryRewriter {
        kinds: &kinds,
        entries: &entries,
        worker: &worker,
    };
    for func in &flat.functions {
        if let Some(body) = &mut func.borrow_mut().body {
            rewriter.visit_block(body);
        }
    }

    let span = synth_span();
    for (index, (entry, &(_, ty))) in entries.iter().enumerate() {
        let name = worker_entry_global(index);
        let value = TirExpr::new(
            TirExprKind::func_ref(entry.module.clone(), entry.name.clone(), Vec::new(), None),
            ty,
            span,
        );
        flat.functions
            .push(Rc::new(RefCell::new(TirFunction::synthesized(
                worker.clone(),
                global_init_function(&name),
                ty,
                initializer_body(value, span),
                LocalFrame::default(),
                span,
            ))));
        flat.globals.push(TirGlobal {
            name,
            ty,
            init: GlobalInit::Deferred(placeholder_value(ty, &type_table, span)),
            param: None,
            wado_mutable: false,
            visibility: Visibility::Private,
            module_source: worker.clone(),
            span,
            role: GlobalRole::Persistent,
        });
    }

    let values = EntryValues {
        worker: &worker,
        entries: &entries,
    };
    for func in &entry_indexes {
        write_entry_index(func, &values, &type_table);
    }
    let respond_typed: Vec<RespondTyped> = instances(flat, CompilerItem::MessageRespondTyped)
        .iter()
        .map(|func| {
            let func = func.borrow();
            RespondTyped {
                entry_ty: func.params[1].type_id,
                func: FunctionRef::from_resolved(&func, func.module_source.clone()),
            }
        })
        .collect();
    write_respond(&respond, &values, &respond_typed, &kinds);
}

/// An instance of `respond_typed`, and the type of the entry it takes.
struct RespondTyped {
    entry_ty: TypeId,
    func: FunctionRef,
}

/// The entries, each with the type of its value, which its global holds.
struct EntryValues<'a> {
    worker: &'a ModuleSource,
    entries: &'a IndexMap<WorkerEntry, (EntryKind, TypeId)>,
}

impl EntryValues<'_> {
    /// The value of the entry at `index`, read from its global.
    fn value(&self, index: usize) -> TirExpr {
        let (_, &(_, ty)) = self.entries.get_index(index).expect("an entry's index");
        TirExpr::new(
            TirExprKind::GlobalVarGet {
                module_source: self.worker.clone(),
                name: worker_entry_global(index),
            },
            ty,
            synth_span(),
        )
    }
}

/// `entry_index(entry)`: the index of the entry `entry` is one value of.
fn write_entry_index(
    func: &Rc<RefCell<TirFunction>>,
    values: &EntryValues<'_>,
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
/// entry answers through a `respond_typed` instance whose entry type admits
/// it, as the instance of `spawn_typed` at the type it was started at keeps.
fn write_respond(
    respond: &Rc<RefCell<TirFunction>>,
    values: &EntryValues<'_>,
    respond_typed: &[RespondTyped],
    kinds: &EntryKinds<'_>,
) {
    let mut func = respond.borrow_mut();
    let (index_ty, message) = (func.params[0].type_id, func.params[1].type_id);
    let request = || local_ref(1, "request", message);
    let stmts = values
        .entries
        .iter()
        .enumerate()
        .map(|(index, (entry, &(kind, ty)))| {
            let is_it = binary(
                TirBinaryOp::Eq,
                local_ref(0, "index", index_ty),
                u32_literal(index),
                TypeTable::BOOL,
            );
            let answered = match kind {
                EntryKind::Message => {
                    entry_call(&entry.name, vec![request()], message, entry.module.clone())
                }
                EntryKind::Typed(_) => {
                    let typed = respond_typed
                        .iter()
                        .find(|typed| kinds.admits(typed.entry_ty, ty))
                        .expect("`spawn_typed` keeps `respond_typed` at its entry's types");
                    TirExpr::new(
                        TirExprKind::Call {
                            func: Box::new(typed.func.clone()),
                            type_args: Vec::new(),
                            args: CallArgs::free(vec![
                                CallArg::new(request(), false),
                                CallArg::new(values.value(index), false),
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
