//! The rewrite pointing each call of a CM import at its adapter.
//!
//! The import's declaration alone types the adapter, which every call shares.
//! A call may spell a newtype where the declaration names its base (`Headers`
//! for `Fields`); erasure makes the two one type.

use std::cell::RefCell;
use std::iter;
use std::rc::Rc;

use crate::call_args::CallArgs;
use crate::component_model::{CmFunctionInfo, CmInterfaceRegistry, cm_payload_function_key};
use crate::defs::DefId;
use crate::flat_package::FlatPackage;
use crate::hashmap::{IndexMap, IndexSet};
use crate::intrinsic::Intrinsic;
use crate::module_source::ModuleSource;
use crate::name::{DeclaredHead, FunctionId};
use crate::package::Package;
use crate::tir::{
    CallArg, EffectRef, FunctionRef, TemplateId, TirExpr, TirExprKind, TirFunction, deref_to_held,
};
use crate::tir_visitor::TirMutVisitor;
use crate::type_table::TypeTable;

use crate::synthesis::common::{builtin_call, cast, option_none};

use super::callback_export::{HostCalls, synthesize_host_exports};
use super::entry_type_table;
use super::import_adapter::{AdapterArtifacts, is_gc_passthrough_param, synthesize_adapter};
use super::types::{cm_type_to_type_id, flatten_param_type, is_wasm_flat_type};

/// The adapters of the CM imports the program calls, each synthesized where
/// the first call of its import is found.
#[derive(Default)]
pub struct ImportBinder {
    adapters: IndexMap<String, Rc<RefCell<TirFunction>>>,
}

impl ImportBinder {
    /// Point each call of a CM import in the functions of `flat` from `from` on
    /// at its adapter, the ones ahead of it bound already. Appends the adapters
    /// this needs, and the exports through which the host reaches the closures
    /// and the handles those calls pass it.
    pub fn bind(&mut self, flat: &mut FlatPackage, from: usize) {
        let mut walker = CallRewriteWalker {
            adapters: &mut self.adapters,
            flat,
            synthesized: Vec::new(),
            host_calls: HostCalls::default(),
        };
        for func in &flat.functions[from..] {
            if let Some(body) = &mut func.borrow_mut().body {
                walker.visit_block(body);
            }
        }
        let CallRewriteWalker {
            synthesized,
            host_calls,
            ..
        } = walker;
        flat.functions.extend(synthesized);
        synthesize_host_exports(flat, &host_calls);
    }
}

/// Points every call of a CM import at its adapter.
struct CallRewriteWalker<'a> {
    adapters: &'a mut IndexMap<String, Rc<RefCell<TirFunction>>>,
    flat: &'a FlatPackage,
    /// The adapters synthesized for these calls, with the functions beside them.
    synthesized: Vec<Rc<RefCell<TirFunction>>>,
    host_calls: HostCalls,
}

impl TirMutVisitor for CallRewriteWalker<'_> {
    fn visit_expr(&mut self, expr: &mut TirExpr) {
        self.rewrite_expr(expr);
    }
}

/// `arg` read through each reference to an extern handle it is. An adapter
/// takes the handle, and a reference to one is a cell holding it.
fn extern_handle_by_value(arg: TirExpr, type_table: &TypeTable) -> TirExpr {
    if type_table.is_extern_handle(type_table.peel_refs(arg.type_id)) {
        deref_to_held(arg, type_table)
    } else {
        arg
    }
}

/// The args from WASI param `param_offset` on that reach an adapter param, each
/// with its adapter param index. A param flattening to nothing has none.
fn adapter_params_of<A>(
    func_info: &CmFunctionInfo,
    args: impl ExactSizeIterator<Item = A>,
    param_offset: usize,
    registry: &CmInterfaceRegistry,
) -> Vec<(usize, A)> {
    let wasi_params = &func_info.params[param_offset..];
    assert_eq!(
        args.len(),
        wasi_params.len(),
        "a CM import call passes one arg per WASI param"
    );
    let mut next_param = param_offset;
    wasi_params
        .iter()
        .zip(args)
        .filter_map(|((_, _, param_type), arg)| {
            let slots = flatten_param_type(param_type, registry).len();
            if slots == 0 {
                return None;
            }
            assert!(
                slots == 1 || is_gc_passthrough_param(param_type, registry),
                "a direct CM import param takes one flat slot, got {param_type:?}"
            );
            next_param += 1;
            Some((next_param - 1, arg))
        })
        .collect()
}

impl CallRewriteWalker<'_> {
    /// The adapter of `func_info`, which `key` names.
    fn adapter_of(&mut self, key: &str, func_info: &CmFunctionInfo) -> Rc<RefCell<TirFunction>> {
        if let Some(adapter) = self.adapters.get(key) {
            return Rc::clone(adapter);
        }
        let flat = self.flat;
        let registry = &flat.cm_interface_registry;
        self.host_calls.extern_slots |= registry.crosses_extern_handle_in_slot(func_info);
        // An operation on `E`, effect or resource alike, requires `with E`, for
        // each `E` binding the function; a world function belongs to no
        // interface and requires nothing.
        let effects: Vec<EffectRef> = (flat.cm_call_sites.owners(key))
            .map(|owner| EffectRef::Concrete(owner.clone()))
            .collect();
        assert!(
            effects.is_empty() == func_info.interface().is_none(),
            "an interface function's effect is declared"
        );
        let home = flat.cm_call_sites.home(key);
        let AdapterArtifacts { adapter, auxiliary } = synthesize_adapter(
            func_info,
            registry,
            &flat.type_table,
            &flat.interner,
            effects,
            home,
        );
        for func in iter::once(&adapter).chain(&auxiliary) {
            func.borrow_mut().module_source = home.clone();
            self.synthesized.push(Rc::clone(func));
        }
        self.adapters.insert(key.to_string(), Rc::clone(&adapter));
        adapter
    }

    fn rewrite_expr(&mut self, expr: &mut TirExpr) {
        let flat = self.flat;
        let Some((key, kind, func_info)) = flat.cm_call_sites.import_of(expr, flat) else {
            self.walk_expr(expr);
            return;
        };
        let adapter = self.adapter_of(&key, func_info);
        let mut args: Vec<CallArg> = take_call_args(expr)
            .into_iter()
            .map(|arg| CallArg {
                expr: extern_handle_by_value(arg.expr, &flat.type_table.borrow()),
                ..arg
            })
            .collect();
        let receiver = matches!(kind, CmCallKind::Method).then(|| args.remove(0));
        let param_offset = usize::from(receiver.is_some());
        self.externalize_callbacks(
            func_info,
            args.iter_mut().map(|a| &mut a.expr),
            param_offset,
        );
        let adapted = self.adapt_args(&adapter.borrow(), func_info, args, param_offset);
        let args = receiver.into_iter().chain(adapted).collect();
        self.retarget_to_adapter(expr, &adapter, args);
    }

    /// Replace each closure `func_info` takes with the extern handle it
    /// crosses as. `args` starts at parameter `param_offset`.
    fn externalize_callbacks<'e>(
        &mut self,
        func_info: &CmFunctionInfo,
        args: impl Iterator<Item = &'e mut TirExpr>,
        param_offset: usize,
    ) {
        for (i, arg) in args.enumerate() {
            let param = i + param_offset;
            if func_info.callback_at(param).is_none() {
                continue;
            }
            let extern_object = cm_type_to_type_id(
                &func_info.params[param].2,
                &mut self.flat.type_table.borrow_mut(),
                &self.flat.cm_interface_registry,
            );
            // A diverging argument never reaches the call.
            if !self.flat.type_table.borrow().is_never(arg.type_id) {
                let callbacks = &mut self.host_calls.callbacks;
                callbacks.insert((arg.type_id, extern_object));
            }
            let closure = arg.take();
            *arg = builtin_call(Intrinsic::ClosureAsExtern, vec![closure], extern_object);
        }
    }

    /// Call-site args in the adapter's param shape, from WASI param
    /// `param_offset` on: one a flat param takes is cast to it.
    fn adapt_args(
        &self,
        adapter: &TirFunction,
        func_info: &CmFunctionInfo,
        args: Vec<CallArg>,
        param_offset: usize,
    ) -> Vec<CallArg> {
        adapter_params_of(
            func_info,
            args.into_iter(),
            param_offset,
            &self.flat.cm_interface_registry,
        )
        .into_iter()
        .map(|(param_idx, CallArg { expr: arg, .. })| {
            let adapter_type = adapter.params[param_idx].type_id;
            let arg = if matches!(arg.kind, TirExprKind::Null) {
                // The source null's inner type may be unknown.
                option_none(adapter_type, self.flat.type_table.borrow().compiler_items())
            } else if is_wasm_flat_type(adapter_type) {
                cast(&self.flat.type_table.borrow(), arg, adapter_type)
            } else {
                arg
            };
            CallArg::new(arg, false)
        })
        .collect()
    }

    /// Replace `expr` with a call of `adapter` on `args`, then rewrite inside them.
    fn retarget_to_adapter(
        &mut self,
        expr: &mut TirExpr,
        adapter: &RefCell<TirFunction>,
        mut args: Vec<CallArg>,
    ) {
        let func = {
            let adapter = adapter.borrow();
            Box::new(FunctionRef::from_resolved(
                &adapter,
                adapter.module_source.clone(),
            ))
        };
        for arg in &mut args {
            self.visit_expr(&mut arg.expr);
        }
        expr.kind = TirExprKind::Call {
            func,
            args: CallArgs::free(args),
            type_args: vec![],
        };
    }
}

fn take_call_args(expr: &mut TirExpr) -> Vec<CallArg> {
    let TirExprKind::Call { args, .. } = &mut expr.kind else {
        unreachable!("only a call is retargeted to an adapter");
    };
    std::mem::take(args).into_vec()
}

/// Whether a CM import call passes its receiver apart from the args it
/// lowers: a resource method called through one does.
pub(crate) enum CmCallKind {
    Function,
    Method,
}

/// Which CM function a call binds, found from the declaration it calls and
/// never from its spelling: two interfaces may share a name.
#[derive(Debug, Default)]
pub struct CmCallSites {
    /// The key each operation of an interface or resource binds.
    operation_keys: IndexMap<DefId, String>,
    /// The interfaces and resources whose operations bind each key.
    owners: IndexMap<String, IndexSet<DeclaredHead>>,
    /// The key each bodyless world-import function binds.
    world_imports: IndexMap<DefId, String>,
    /// The module declaring what each key binds.
    homes: IndexMap<String, ModuleSource>,
}

impl CmCallSites {
    pub(in crate::synthesis) fn new(project: &Package) -> Self {
        let registry = &project.cm_interface_registry;
        let type_table = entry_type_table(project);
        let type_table = type_table.borrow();
        let defs = type_table.defs();
        let mut operation_keys = IndexMap::default();
        let mut owners: IndexMap<String, IndexSet<DeclaredHead>> = IndexMap::default();
        let declarations = project.tir_modules.values().flat_map(|module| {
            let effects = module.effects.iter().map(|e| (&e.head, &e.operations));
            effects.chain(module.resources.iter().map(|r| (&r.head, &r.operations)))
        });
        for (head, operations) in declarations {
            let owner = defs.ast_id(head.def());
            for op in operations {
                let Some(key) = registry.operation_key(owner, op.cm_name.as_deref(), &op.name)
                else {
                    continue;
                };
                owners.entry(key.clone()).or_default().insert(head.clone());
                operation_keys.insert(op.def, key);
            }
        }
        let world_imports = defs
            .iter()
            .filter_map(|def| Some((def, registry.world_import_key(defs.ast_id(def))?.to_owned())))
            .collect::<IndexMap<DefId, String>>();
        let mut homes: IndexMap<String, ModuleSource> = IndexMap::default();
        let declared = (owners.iter())
            .flat_map(|(key, heads)| heads.iter().map(move |head| (key, head.def())))
            .chain(world_imports.iter().map(|(&def, key)| (key, def)));
        for (key, def) in declared {
            let module = defs.module(def);
            // A program may bind an operation the stdlib binds too, which moves
            // no function the stdlib calls.
            let home = (homes.entry(key.clone())).or_insert_with(|| module.clone());
            if home.is_program() && !module.is_program() {
                *home = module.clone();
            }
        }
        Self {
            operation_keys,
            owners,
            world_imports,
            homes,
        }
    }

    /// The interfaces and resources whose operations bind `key`: none for a
    /// world import, which belongs to no interface.
    fn owners(&self, key: &str) -> impl Iterator<Item = &DeclaredHead> {
        self.owners.get(key).into_iter().flatten()
    }

    /// The module the binding of `key` belongs to, with every function
    /// synthesized beside it.
    pub(in crate::synthesis) fn home(&self, key: &str) -> &ModuleSource {
        &self.homes[key]
    }

    /// The adapter of `import`, which `key` names.
    pub(crate) fn adapter_id(&self, key: &str, import: &CmFunctionInfo) -> FunctionId {
        FunctionId::new(self.home(key).clone(), import.binding_name())
    }

    /// The CM import `expr` calls and its key, where the registry of `flat`
    /// holds one.
    pub(crate) fn import_of<'f>(
        &self,
        expr: &TirExpr,
        flat: &'f FlatPackage,
    ) -> Option<(String, CmCallKind, &'f CmFunctionInfo)> {
        let (key, kind) = self.key_of(expr)?;
        let func_info = flat.cm_interface_registry.get_function(&key)?;
        Some((key, kind, func_info))
    }

    /// The key of the CM function `expr` calls, bound or not.
    fn key_of(&self, expr: &TirExpr) -> Option<(String, CmCallKind)> {
        let TirExprKind::Call { func, .. } = &expr.kind else {
            return None;
        };
        let template = func.template.as_ref();
        if let Some(key) = template
            .and_then(TemplateId::def)
            .and_then(|def| self.world_imports.get(&def))
        {
            return Some((key.clone(), CmCallKind::Function));
        }
        if let Some(op) = template.and_then(TemplateId::operation) {
            let key = self.operation_keys.get(&op)?;
            return Some((key.clone(), CmCallKind::Function));
        }
        let info = func.method_info.as_ref()?;
        let key = cm_payload_function_key(info.cm_name.as_deref()?, &info.method_name)?;
        let kind = match expr.kind.as_method_call() {
            Some(_) => CmCallKind::Method,
            None => CmCallKind::Function,
        };
        Some((key, kind))
    }
}
