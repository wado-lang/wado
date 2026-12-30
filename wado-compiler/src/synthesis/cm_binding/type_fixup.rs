//! The rewrite pointing each call of a CM import at its adapter, retyped to
//! the call site.

use std::cell::RefCell;
use std::rc::Rc;

use crate::ast::Type;
use crate::call_args::CallArgs;
use crate::component_model::{CmFunctionInfo, CmInterfaceRegistry, cm_payload_function_key};
use crate::defs::{DefId, DefTable};
use crate::hashmap::{IndexMap, IndexSet};
use crate::intrinsic::Intrinsic;
use crate::module_source::ModuleSource;
use crate::name::DeclaredHead;
use crate::tir::{
    CallArg, FunctionRef, ResolvedType, TemplateId, TirBlock, TirExpr, TirExprKind, TirFunction,
    TirLocal, TirModule, TirStmt, TirStmtKind, TypeId,
};
use crate::tir_visitor::{TirMutVisitor, TirRefVisitor};
use crate::type_table::TypeTable;

use crate::synthesis::common::{builtin_call, cast, deref_expr, option_none};

use super::callback_export::Callbacks;
use super::import_adapter::is_gc_passthrough_param;
use super::types::{cm_type_to_type_id, flatten_param_type, is_wasm_flat_type};

/// Give the return value the caller's type, in place of the `TypeTable::I32`
/// the binding was built with.
fn fixup_return_type_in_body(adapter: &mut TirFunction, old_type: TypeId, new_type: TypeId) {
    if let Some(body) = &mut adapter.body {
        let from = raw_call_stmt_index(body);
        fixup_types_in_stmts(
            &mut body.stmts[from..],
            old_type,
            new_type,
            &mut adapter.locals,
        );
    }
}

/// Where the adapter's `CmRawCall` sits, or 0 where it makes none. A statement
/// before it lowers a parameter, so it never holds the result.
fn raw_call_stmt_index(body: &TirBlock) -> usize {
    struct FindRawCall {
        found: bool,
    }
    impl TirRefVisitor for FindRawCall {
        fn visit_expr(&mut self, expr: &TirExpr) {
            if matches!(expr.kind, TirExprKind::CmRawCall { .. }) {
                self.found = true;
            }
            self.walk_expr(expr);
        }
    }
    body.stmts
        .iter()
        .position(|stmt| {
            let mut finder = FindRawCall { found: false };
            finder.visit_stmt(stmt);
            finder.found
        })
        .unwrap_or(0)
}

/// Replace `old_type`, and the `TypeTable::I32` the binding used as its
/// placeholder, with `new_type` across returns, lets, and expressions.
fn fixup_types_in_stmts(
    stmts: &mut [TirStmt],
    old_type: TypeId,
    new_type: TypeId,
    locals: &mut [TirLocal],
) {
    for stmt in stmts {
        match &mut stmt.kind {
            TirStmtKind::Return {
                value: Some(ret_expr),
            } => {
                fixup_expr_type(ret_expr, old_type, new_type);
            }
            TirStmtKind::If {
                then_block,
                else_block,
                ..
            } => {
                fixup_types_in_stmts(&mut then_block.stmts, old_type, new_type, locals);
                if let Some(blk) = else_block {
                    fixup_types_in_stmts(&mut blk.stmts, old_type, new_type, locals);
                }
            }
            TirStmtKind::Loop { body } => {
                fixup_types_in_stmts(&mut body.stmts, old_type, new_type, locals);
            }
            TirStmtKind::Let {
                value,
                local_index,
                type_id,
                ..
            } => {
                let idx = *local_index;
                if let Some(value) = value {
                    fixup_adapter_let(value, idx, old_type, new_type, type_id, locals);
                }
            }
            TirStmtKind::Expr(expr) => {
                fixup_adapter_expr(expr, old_type, new_type);
            }
            _ => {}
        }
    }
}

/// Retype a Let holding an adapter intermediate: a method-call result, the
/// `ref.null` or `None` a lifted result starts from, or the raw call's own
/// value, bound so the argument frees can follow it.
fn fixup_adapter_let(
    expr: &mut TirExpr,
    local_index: u32,
    old_type: TypeId,
    new_type: TypeId,
    let_type_id: &mut TypeId,
    locals: &mut [TirLocal],
) {
    let should_fix = expr.type_id == TypeTable::I32 || expr.type_id == old_type;
    let holds_intermediate = match &expr.kind {
        TirExprKind::Call { func, .. } => func.method_info.is_some(),
        TirExprKind::Null
        | TirExprKind::VariantConstruct { .. }
        | TirExprKind::CmRawCall { .. } => true,
        _ => false,
    };
    if !(should_fix && holds_intermediate) {
        return;
    }
    fixup_variant_construct(expr, old_type, new_type);
    expr.type_id = new_type;
    *let_type_id = new_type;
    locals[local_index as usize].type_id = new_type;
}

/// Fix up an expression statement (e.g., Assign with `VariantConstruct`).
fn fixup_adapter_expr(expr: &mut TirExpr, old_type: TypeId, new_type: TypeId) {
    if let TirExprKind::Assign { target, value } = &mut expr.kind {
        fixup_variant_construct(value, old_type, new_type);
        if target.type_id == TypeTable::I32 || target.type_id == old_type {
            target.type_id = new_type;
        }
    }
}

/// Fix up `VariantConstruct` expressions to use the real type.
fn fixup_variant_construct(expr: &mut TirExpr, old_type: TypeId, new_type: TypeId) {
    if let TirExprKind::VariantConstruct { variant_type, .. } = &mut expr.kind {
        if *variant_type == TypeTable::I32 || *variant_type == old_type {
            *variant_type = new_type;
        }
        if expr.type_id == TypeTable::I32 || expr.type_id == old_type {
            expr.type_id = new_type;
        }
    }
}

/// Retype a returned value, and the variant it constructs.
fn fixup_expr_type(expr: &mut TirExpr, old_type: TypeId, new_type: TypeId) {
    if expr.type_id == old_type || expr.type_id == TypeTable::I32 {
        expr.type_id = new_type;
    }
    fixup_variant_construct(expr, old_type, new_type);
}

pub(super) fn rewrite_calls_in_block(
    block: &mut TirBlock,
    adapters: &IndexMap<String, Rc<RefCell<TirFunction>>>,
    entry_source: &ModuleSource,
    call_sites: &CmCallSites,
    type_table: &Rc<RefCell<TypeTable>>,
    applied_returns: &mut IndexMap<usize, TypeId>,
    callbacks: &mut Callbacks,
) {
    CallRewriteWalker {
        adapters,
        entry_source,
        call_sites,
        type_table,
        applied_returns,
        callbacks,
    }
    .visit_block(block);
}

/// Points every call of a CM import at its adapter, retyped to the call site.
/// `applied_returns` records each adapter's retyped return across all sites.
struct CallRewriteWalker<'a> {
    adapters: &'a IndexMap<String, Rc<RefCell<TirFunction>>>,
    entry_source: &'a ModuleSource,
    call_sites: &'a CmCallSites<'a>,
    type_table: &'a Rc<RefCell<TypeTable>>,
    applied_returns: &'a mut IndexMap<usize, TypeId>,
    /// The type of every closure an import takes, which the host calls back.
    callbacks: &'a mut Callbacks,
}

impl TirMutVisitor for CallRewriteWalker<'_> {
    fn visit_expr(&mut self, expr: &mut TirExpr) {
        self.rewrite_expr(expr);
    }
}

/// Retype a shared adapter's return from a call site. Call sites that disagree
/// are an ICE.
fn fixup_adapter_return_from_call_site(
    adapter: &mut TirFunction,
    adapter_key: usize,
    call_site_type: TypeId,
    type_table: &RefCell<TypeTable>,
    applied_returns: &mut IndexMap<usize, TypeId>,
) {
    let call_site_type = with_resources_unwrapped(call_site_type, &mut type_table.borrow_mut());
    if let Some(prev) = record_applied_return(applied_returns, adapter_key, call_site_type) {
        let tt = type_table.borrow();
        panic!(
            "call sites disagree on the return type of shared CM binding `{}`: \
             `{}` vs `{}`; one binding cannot satisfy both",
            adapter.name,
            tt.name(prev),
            tt.name(call_site_type)
        );
    }
    if adapter.return_type == call_site_type {
        return;
    }
    let old_return_type = adapter.return_type;
    adapter.return_type = call_site_type;
    fixup_return_type_in_body(adapter, old_return_type, call_site_type);
}

/// `ty` with each newtype over a CM resource in it (`type Trailers = Fields`)
/// read as that resource, whose binding it shares.
fn with_resources_unwrapped(ty: TypeId, type_table: &mut TypeTable) -> TypeId {
    fn collect(ty: TypeId, type_table: &TypeTable, unwrapped: &mut IndexMap<TypeId, TypeId>) {
        let head = type_table.representation_head(ty);
        if head != ty && type_table.is_resource_type(head) {
            unwrapped.insert(ty, head);
            return;
        }
        type_table.any_constituent(ty, &mut |held| {
            collect(held, type_table, unwrapped);
            false
        });
    }
    let mut unwrapped = IndexMap::default();
    collect(ty, type_table, &mut unwrapped);
    type_table.replace_subterms(ty, &unwrapped)
}

/// Record `call_site_type` as the applied return for `adapter_key`, or answer
/// the different type already recorded, leaving it in place.
fn record_applied_return(
    applied_returns: &mut IndexMap<usize, TypeId>,
    adapter_key: usize,
    call_site_type: TypeId,
) -> Option<TypeId> {
    match applied_returns.get(&adapter_key) {
        Some(&prev) if prev != call_site_type => Some(prev),
        _ => {
            applied_returns.insert(adapter_key, call_site_type);
            None
        }
    }
}

/// `arg` read through each reference to an extern handle it is. An adapter
/// takes the handle, and a reference to one is a cell holding it.
fn extern_handle_by_value(mut arg: TirExpr, type_table: &TypeTable) -> TirExpr {
    if !type_table.is_extern_handle(type_table.peel_spelled_refs(arg.type_id)) {
        return arg;
    }
    while let ResolvedType::Ref(inner) | ResolvedType::MutRef(inner) = type_table.get(arg.type_id) {
        let span = arg.span;
        arg = deref_expr(arg, *inner, span);
    }
    arg
}

/// Retype one adapter param and its local from a call-site arg, except a flat
/// one, whose arg is cast instead.
fn fixup_adapter_param_from_call_site(
    adapter: &mut TirFunction,
    param_idx: usize,
    arg_type: TypeId,
    is_gc_passthrough: bool,
) {
    let param = &mut adapter.params[param_idx];
    if param.type_id == arg_type {
        return;
    }
    if !is_gc_passthrough && is_wasm_flat_type(param.type_id) {
        return;
    }
    let local_idx = param.local_index as usize;
    param.type_id = arg_type;
    adapter.locals[local_idx].type_id = arg_type;
}

/// The args from WASI param `param_offset` on that reach an adapter param, each
/// with its adapter param index and WASI type. A param flattening to nothing has none.
fn adapter_params_of<'f, A>(
    func_info: &'f CmFunctionInfo,
    args: impl ExactSizeIterator<Item = A>,
    param_offset: usize,
    registry: &CmInterfaceRegistry,
) -> Vec<(usize, &'f Type, A)> {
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
            Some((next_param - 1, param_type, arg))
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
        let args = {
            // The adapter's name is a non-injective `interface_method` join.
            let adapter_key = Rc::as_ptr(adapter) as usize;
            let mut adapter = adapter.borrow_mut();
            fixup_adapter_return_from_call_site(
                &mut adapter,
                adapter_key,
                expr.type_id,
                self.type_table,
                self.applied_returns,
            );
            if let Some(receiver) = &receiver {
                fixup_adapter_param_from_call_site(&mut adapter, 0, receiver.expr.type_id, true);
            }
            let adapted = self.adapt_args(&mut adapter, func_info, args, param_offset);
            receiver.into_iter().chain(adapted).collect()
        };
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
    /// `param_offset` on: a GC param retyped to its arg, a flat one's arg cast.
    fn adapt_args(
        &self,
        adapter: &mut TirFunction,
        func_info: &CmFunctionInfo,
        args: Vec<CallArg>,
        param_offset: usize,
    ) -> Vec<CallArg> {
        let registry = self.call_sites.registry;
        adapter_params_of(func_info, args.into_iter(), param_offset, registry)
            .into_iter()
            .map(|(param_idx, param_type, CallArg { expr: arg, .. })| {
                let is_gc_passthrough = is_gc_passthrough_param(param_type, registry);
                let arg = if is_gc_passthrough && matches!(arg.kind, TirExprKind::Null) {
                    // The source null's inner type may be unknown; the registry's is not.
                    let mut tt = self.type_table.borrow_mut();
                    let option_type_id = cm_type_to_type_id(param_type, &mut tt, registry);
                    option_none(option_type_id, tt.compiler_items())
                } else {
                    arg
                };
                fixup_adapter_param_from_call_site(
                    adapter,
                    param_idx,
                    arg.type_id,
                    is_gc_passthrough,
                );
                let param_type = adapter.params[param_idx].type_id;
                let arg = cast(&self.type_table.borrow(), arg, param_type);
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
        let func = Box::new(FunctionRef::from_resolved(
            &adapter.borrow(),
            self.entry_source.clone(),
        ));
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
pub(super) struct CmCallSites<'a> {
    pub(super) registry: &'a CmInterfaceRegistry,
    /// The key each operation of an interface or resource binds.
    operation_keys: IndexMap<DefId, String>,
    /// The interfaces and resources whose operations bind each key.
    owners: IndexMap<String, IndexSet<DeclaredHead>>,
    /// The key each bodyless world-import function binds.
    world_imports: IndexMap<DefId, String>,
}

impl<'a> CmCallSites<'a> {
    pub(super) fn new(
        registry: &'a CmInterfaceRegistry,
        modules: &IndexMap<ModuleSource, TirModule>,
        defs: &DefTable,
    ) -> Self {
        let mut operation_keys = IndexMap::default();
        let mut owners: IndexMap<String, IndexSet<DeclaredHead>> = IndexMap::default();
        let declarations = modules.values().flat_map(|module| {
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
            .collect();
        Self {
            registry,
            operation_keys,
            owners,
            world_imports,
        }
    }

    /// The interfaces and resources whose operations bind `key`: none for a
    /// world import, which belongs to no interface.
    pub(super) fn owners(&self, key: &str) -> impl Iterator<Item = &DeclaredHead> {
        self.owners.get(key).into_iter().flatten()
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

#[cfg(test)]
mod tests {
    use super::record_applied_return;
    use crate::hashmap::IndexMap;
    use crate::tir::TypeId;

    fn record(m: &mut IndexMap<usize, TypeId>, key: usize, ty: u32) -> Option<TypeId> {
        record_applied_return(m, key, TypeId(ty))
    }

    #[test]
    fn record_applied_return_first_and_matching_are_ok() {
        let mut m: IndexMap<usize, TypeId> = IndexMap::default();
        assert_eq!(record(&mut m, 1, 10), None);
        // Same key, same type re-records without conflict.
        assert_eq!(record(&mut m, 1, 10), None);
        // A distinct adapter key is independent.
        assert_eq!(record(&mut m, 2, 20), None);
    }

    #[test]
    fn record_applied_return_detects_conflict() {
        let mut m: IndexMap<usize, TypeId> = IndexMap::default();
        assert_eq!(record(&mut m, 1, 10), None);
        // Same key, different type → the earlier type is reported and the map
        // is left unchanged so the caller can ICE with both names.
        assert_eq!(record(&mut m, 1, 21), Some(TypeId(10)));
        assert_eq!(m.get(&1), Some(&TypeId(10)));
    }
}
