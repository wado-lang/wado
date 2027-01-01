//! The rewrite pointing each call of a CM import at its adapter.
//!
//! The import's declaration alone types the adapter, which every call shares.
//! A call may spell a newtype where the declaration names its base (`Headers`
//! for `Fields`); erasure makes the two one type.

use std::cell::RefCell;
use std::rc::Rc;

use crate::call_args::CallArgs;
use crate::component_model::{CmFunctionInfo, CmInterfaceRegistry, cm_payload_function_key};
use crate::defs::DefId;
use crate::hashmap::{IndexMap, IndexSet};
use crate::intrinsic::Intrinsic;
use crate::module_source::ModuleSource;
use crate::name::DeclaredHead;
use crate::package::Package;
use crate::tir::{
<<<<<<< HEAD
    CallArg, FunctionRef, TemplateId, TirBlock, TirExpr, TirExprKind, TirFunction, deref_to_layers,
||||||| f216053bd99
    CallArg, FunctionRef, TemplateId, TirBlock, TirExpr, TirExprKind, TirFunction, TirModule,
    deref_to_layers,
=======
    CallArg, FunctionRef, TemplateId, TirBlock, TirExpr, TirExprKind, TirFunction, TirModule,
    deref_to_held,
>>>>>>> origin/main
};
use crate::tir_visitor::{TirMutVisitor, TirRefVisitor};
use crate::type_table::TypeTable;

use crate::synthesis::common::{builtin_call, cast, option_none};

use super::callback_export::Callbacks;
use super::entry_type_table;
use super::import_adapter::is_gc_passthrough_param;
use super::types::{cm_type_to_type_id, flatten_param_type, is_wasm_flat_type};

pub(super) fn rewrite_calls_in_block(
    block: &mut TirBlock,
    adapters: &IndexMap<String, Rc<RefCell<TirFunction>>>,
    call_sites: &CmCallSites,
    type_table: &Rc<RefCell<TypeTable>>,
    callbacks: &mut Callbacks,
) {
    CallRewriteWalker {
        adapters,
        call_sites,
        type_table,
        callbacks,
    }
    .visit_block(block);
}

/// Points every call of a CM import at its adapter.
struct CallRewriteWalker<'a> {
    adapters: &'a IndexMap<String, Rc<RefCell<TirFunction>>>,
    call_sites: &'a CmCallSites<'a>,
    type_table: &'a Rc<RefCell<TypeTable>>,
    /// The type of every closure an import takes, which the host calls back.
    callbacks: &'a mut Callbacks,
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
    fn rewrite_expr(&mut self, expr: &mut TirExpr) {
        let Some((key, kind)) = self
            .call_sites
            .key_of(expr)
            .filter(|(key, _)| self.adapters.contains_key(key))
        else {
            self.walk_expr(expr);
            return;
        };
        let adapter = &self.adapters[&key];
        let func_info = self
            .call_sites
            .registry
            .get_function(&key)
            .expect("an adapter exists only for a registered CM function");
        let mut args: Vec<CallArg> = take_call_args(expr)
            .into_iter()
            .map(|arg| CallArg {
                expr: extern_handle_by_value(arg.expr, &self.type_table.borrow()),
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
        self.retarget_to_adapter(expr, adapter, args);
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
                &mut self.type_table.borrow_mut(),
                self.call_sites.registry,
            );
            // A diverging argument never reaches the call.
            if !self.type_table.borrow().is_never(arg.type_id) {
                self.callbacks.insert((arg.type_id, extern_object));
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
            self.call_sites.registry,
        )
        .into_iter()
        .map(|(param_idx, CallArg { expr: arg, .. })| {
            let adapter_type = adapter.params[param_idx].type_id;
            let arg = if matches!(arg.kind, TirExprKind::Null) {
                // The source null's inner type may be unknown.
                option_none(adapter_type, self.type_table.borrow().compiler_items())
            } else if is_wasm_flat_type(adapter_type) {
                cast(&self.type_table.borrow(), arg, adapter_type)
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
enum CmCallKind {
    Function,
    Method,
}

/// Which CM function a call binds, found from the declaration it calls and
/// never from its spelling: two interfaces may share a name.
pub(in crate::synthesis) struct CmCallSites<'a> {
    pub(super) registry: &'a CmInterfaceRegistry,
    /// The key each operation of an interface or resource binds.
    operation_keys: IndexMap<DefId, String>,
    /// The interfaces and resources whose operations bind each key.
    owners: IndexMap<String, IndexSet<DeclaredHead>>,
    /// The key each bodyless world-import function binds.
    world_imports: IndexMap<DefId, String>,
    /// The module declaring what each key binds.
    homes: IndexMap<String, ModuleSource>,
}

impl<'a> CmCallSites<'a> {
    pub(in crate::synthesis) fn new(registry: &'a CmInterfaceRegistry, project: &Package) -> Self {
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
            registry,
            operation_keys,
            owners,
            world_imports,
            homes,
        }
    }

    /// The interfaces and resources whose operations bind `key`: none for a
    /// world import, which belongs to no interface.
    pub(super) fn owners(&self, key: &str) -> impl Iterator<Item = &DeclaredHead> {
        self.owners.get(key).into_iter().flatten()
    }

    /// The module the binding of `key` belongs to, with every function
    /// synthesized beside it.
    pub(in crate::synthesis) fn home(&self, key: &str) -> &ModuleSource {
        &self.homes[key]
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

pub(super) fn collect_effect_calls_in_block(
    block: &TirBlock,
    effects: &mut IndexSet<String>,
    call_sites: &CmCallSites,
) {
    EffectCallCollector {
        effects,
        call_sites,
    }
    .visit_block(block);
}

/// Records the registry key of every CM import call, for
/// [`super::generate_adapters`] to synthesize an adapter for each.
struct EffectCallCollector<'a> {
    effects: &'a mut IndexSet<String>,
    call_sites: &'a CmCallSites<'a>,
}

impl TirRefVisitor for EffectCallCollector<'_> {
    fn visit_expr(&mut self, expr: &TirExpr) {
        if let Some((key, _)) = self.call_sites.key_of(expr)
            && self.call_sites.registry.get_function(&key).is_some()
        {
            self.effects.insert(key);
        }
        self.walk_expr(expr);
    }
}
