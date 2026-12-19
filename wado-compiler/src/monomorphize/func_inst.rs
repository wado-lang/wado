//! Function instantiation: creating concrete functions from generic definitions,
//! collecting instantiation sites, variadic expansion, and method call resolution.

use std::cell::RefCell;
use std::mem;
use std::sync::Arc;

use crate::compiler_item::CompilerItem;
use crate::defs::DefId;
use crate::elaborator::trait_env::{BlanketImpl, BlanketReceiver, TraitEnv};
use crate::elaborator::{ImplAsk, ImplReach, InstanceBody, InstanceImpl, InstanceOrder};
use crate::hashmap::{IndexMap, IndexSet};
use crate::module_source::ModuleSource;
use crate::name::{
    FqTypeName, LocalMethodName, Projected, Receiver, RefKind, minted_name, minted_what,
};
use crate::tir::{
    CallArg, FunctionKind, FunctionRef, InstantiationKey, LetStorage, MonomorphInfo, ResolvedType,
    RowVar, ShapeSubstitution, StructDef, TemplateId, TemplateShape, TirBinaryOp, TirBlock,
    TirExpr, TirExprKind, TirFunction, TirLocal, TirModule, TirParam, TirPattern, TirStmt,
    TirStmtKind, TirUnaryOp, TypeArgMap, TypeId, TypeParamId, deref_to_layers, field_access,
    hold_hole, impl_args_in_slot_order, impl_slot_end, transpose_tuple_expr,
};
use crate::tir_place::{Step, base_through, step};
use crate::tir_visitor::{TirMutVisitor, TirRefVisitor};
use crate::trait_solver::args_per_param;
use crate::type_table::{AnonStructId, TypeTable};

use super::call_instance::{named_at_trait_args, open_slots};
use super::state::{Monomorphizer, OutrankedCall};
use super::{Templates, Unrewritten, module_source_for_trait_impl};
use crate::name::FqTraitName;
use crate::synthesis::common::bare_cast;
use crate::synthesis::template::{
    answering_block_module, blanket_impl_args, blanket_is_reflect_keyed, has_reflect_kind,
    method_template_at, ranked_ref_blanket, ranked_value_blanket, ref_blanket_instance,
    trait_call_template, written_impl_at, written_newtype_link,
};
use crate::tir;
use crate::token::Span;

/// Lower the comparison operators left on non-primitive types in what is
/// `unrewritten`.
pub(super) fn lower_comparisons_in_module(
    module: &mut TirModule,
    unrewritten: Unrewritten,
    trait_env: &Arc<TraitEnv>,
) {
    let type_table_rc = module.type_table.clone();

    struct ComparisonLowerer<'a> {
        trait_env: &'a Arc<TraitEnv>,
        type_table: &'a std::rc::Rc<std::cell::RefCell<TypeTable>>,
    }

    impl TirMutVisitor for ComparisonLowerer<'_> {
        fn visit_expr(&mut self, expr: &mut TirExpr) {
            self.walk_expr(expr);

            if let TirExprKind::Binary { op, left, right } = &mut expr.kind
                && matches!(
                    *op,
                    TirBinaryOp::Eq
                        | TirBinaryOp::NotEq
                        | TirBinaryOp::Lt
                        | TirBinaryOp::Gt
                        | TirBinaryOp::LtEq
                        | TirBinaryOp::GtEq
                )
                && let Some(new_kind) = try_lower_comparison(
                    self.trait_env,
                    expr.span,
                    *op,
                    left,
                    right,
                    &mut self.type_table.borrow_mut(),
                )
            {
                expr.kind = new_kind;
            }
        }
    }

    let mut lowerer = ComparisonLowerer {
        trait_env,
        type_table: &type_table_rc,
    };

    for func_rc in unrewritten.functions(module) {
        let mut func = func_rc.borrow_mut();
        if let Some(mut body) = func.body.take() {
            lowerer.visit_block(&mut body);
            func.body = Some(body);
        }
    }

    for global in unrewritten.globals_mut(module) {
        lowerer.visit_expr(global.init.slot_expr_mut());
    }
}

/// What an instance is named and filed under, which the caller of
/// [`Monomorphizer::instantiate_with`] settles.
pub(super) struct InstanceIdentity {
    name: String,
    module_source: ModuleSource,
    monomorph_info: Option<MonomorphInfo>,
    method_info: Option<LocalMethodName>,
}

/// The post-substitution values `resolve_method_call_substitution` computes
/// before it branches on the receiver kind, handed to the per-kind resolver.
struct SubstitutedCall {
    /// The post-substitution method info (concrete receiver name).
    info: LocalMethodName,
    /// Its mangled name.
    mangled: String,
    /// The pre-substitution mangled name, still the blanket-template key for a
    /// bare-`T` blanket dispatch.
    original_name: String,
    /// Substituted impl type args, in param-index order.
    type_args: Vec<TypeId>,
    /// Substituted method-level type args, in declaration order. Non-empty for
    /// a method carrying type params of its own (`serialize<S: Serializer>`).
    method_type_args: Vec<TypeId>,
    /// The call's current module source, used as the fallback home.
    module_source: ModuleSource,
}

/// The method type arguments `func` recorded, already in the instance's frame
/// (`substitute_types_in_expr` substitutes them before any arm reads them).
fn recorded_method_type_args(func: &FunctionRef) -> Vec<TypeId> {
    func.monomorph_info
        .iter()
        .flat_map(|m| m.method_type_args.iter().copied())
        .collect()
}

/// The mangled name of the template `blanket` provides for `method`: a
/// blanket's body is keyed by its receiver *parameter*, never by the type that
/// dispatches to it.
fn blanket_template_name(
    blanket: &BlanketImpl,
    method: &LocalMethodName,
    type_table: &TypeTable,
) -> String {
    LocalMethodName::new(
        blanket.receiver_binder(type_table.defs()),
        method.trait_name.clone(),
        method.method_name.clone(),
    )
    .to_mangled_name()
}

/// The call `method` of `trait_name` names through the universal `&T`
/// blanket, before its pointee keys it.
fn ref_blanket_generic(
    ref_kind: RefKind,
    trait_name: &FqTraitName,
    method: &LocalMethodName,
) -> LocalMethodName {
    LocalMethodName::new_ref(
        ref_kind,
        Some(trait_name.clone()),
        method.method_name.clone(),
    )
}

/// Collects function instantiation sites by traversing TIR with `TirRefVisitor`.
///
/// Replaces the manual recursive traversal in `collect_func_instantiation_sites_in_*`
/// with visitor-based traversal. The visitor's `walk_expr`/`walk_stmt` handles
/// recursion into all TIR node kinds automatically, so only call
/// need custom handling.
pub(super) struct InstantiationCollector<'a> {
    pub mono: &'a mut Monomorphizer,
    pub generic_functions: &'a Templates,
    pub type_table: &'a mut TypeTable,
    /// The template whose body is walked, which queues only the calls its
    /// type arguments close and records each as one of its
    /// [`closed_selections`](super::state::FuncInstState::closed_selections).
    pub template: Option<&'a TemplateId>,
}

impl TirRefVisitor for InstantiationCollector<'_> {
    fn visit_expr(&mut self, expr: &TirExpr) {
        if let Some(key) = self
            .mono
            .call_instance(expr, self.generic_functions, self.type_table)
            && (self.template.is_none() || is_closed(&key, self.type_table))
        {
            let mangled = self
                .mono
                .instance_name(&key, self.generic_functions, self.type_table);
            let selection = self.template.map(|template| (template, key.clone()));
            self.mono.try_queue_function(key, mangled, self.type_table);
            if let Some((template, key)) = selection {
                // An equal key queued earlier named the instance.
                let name = (self.mono.lookup_function_instantiation(&key))
                    .expect("a queued instance is named")
                    .clone();
                (self.mono.functions.closed_selections)
                    .entry(template.clone())
                    .or_default()
                    .insert((key.module_source, name));
            }
        }
        self.walk_expr(expr);
    }
}

/// Whether `key` names one instance whatever its caller's parameters are: no
/// type or effect parameter in any of its arguments.
fn is_closed(key: &InstantiationKey, type_table: &TypeTable) -> bool {
    let closed = |arg: TypeId| {
        let mut effects = IndexSet::default();
        type_table.effect_params_in(arg, &mut effects);
        type_table.is_concrete(arg) && effects.is_empty()
    };
    (key.impl_type_args.iter().chain(&key.method_type_args)).all(|&arg| closed(arg))
        && (key.effect_args.iter().flatten()).all(|effect| effect.as_param().is_none())
}

struct LocalIndexRewriter {
    old_idx: u32,
    new_idx: u32,
}

/// Retypes every use of one unrolled binding to its concrete element type,
/// including the `&`/`&mut` wrapper a method receiver takes — dispatch resolves
/// off the receiver's type, so pinning it is what keeps a nested unroll from
/// retargeting the call. Closures keep their own local namespace, so their
/// bodies are left alone.
struct BindingTypePinner<'a> {
    binding_local: u32,
    elem_type: TypeId,
    type_table: &'a mut TypeTable,
}

impl TirMutVisitor for BindingTypePinner<'_> {
    fn visit_expr(&mut self, expr: &mut TirExpr) {
        match &expr.kind {
            TirExprKind::Local { index, .. } if *index == self.binding_local => {
                expr.type_id = self.elem_type;
            }
            TirExprKind::Closure { .. } => return,
            _ => {}
        }
        self.walk_expr(expr);

        if let TirExprKind::Unary { op, expr: inner } = &expr.kind
            && matches!(op, TirUnaryOp::Ref | TirUnaryOp::MutRef)
            && expr_projects_local(inner, self.binding_local)
        {
            expr.type_id = match op {
                TirUnaryOp::MutRef => self.type_table.make_mut_ref(self.elem_type),
                _ => self.type_table.make_ref(self.elem_type),
            };
        }
    }
}

/// Folds `t[i]` — a pack-typed tuple subscripted by a variadic
/// `.enumerate()` index — into the unrolled element's field access.
/// The index is a compile-time constant by construction, so the read and the
/// write (`slots[i] = v`, an `Assign` over the same node) both land on a
/// concrete tuple field (WEP 2026-03-14).
struct EnumerateSubscriptRewriter<'a> {
    index_local: u32,
    element: u32,
    type_table: &'a TypeTable,
}

impl TirMutVisitor for EnumerateSubscriptRewriter<'_> {
    fn visit_expr(&mut self, expr: &mut TirExpr) {
        self.walk_expr(expr);
        let TirExprKind::Index { expr: base, index } = &mut expr.kind else {
            return;
        };
        if !matches!(&index.kind, TirExprKind::Local { index, .. } if *index == self.index_local) {
            return;
        }
        // Only a tuple has a compile-time field at this index. A `List` read
        // keyed by the same local is an ordinary runtime index and must lower
        // as one.
        if self.type_table.as_tuple_through_ref(base.type_id).is_none() {
            return;
        }
        let element = field_access(
            (**base).clone(),
            self.element,
            self.element.to_string(),
            expr.type_id,
            expr.span,
            self.type_table,
        );
        expr.rewrite(element);
    }
}

impl TirMutVisitor for LocalIndexRewriter {
    fn visit_expr(&mut self, expr: &mut TirExpr) {
        match &mut expr.kind {
            TirExprKind::Local { index, .. } if *index == self.old_idx => {
                *index = self.new_idx;
            }
            TirExprKind::Closure { captures, .. } => {
                // A capture reading a parent local names the *parent* frame, so
                // it is rewritten like any other such reference (this is
                // what makes a for-of binding captured by a closure follow the
                // per-iteration rename). The closure *body*, by contrast, uses
                // its own local-index namespace and reaches the parent only
                // through these captures, so it must NOT be descended into —
                // doing so would rewrite a closure-scoped local that happens to
                // share `old_idx`.
                for cap in captures {
                    cap.source = cap.source.map_local(|index| {
                        if index == self.old_idx {
                            self.new_idx
                        } else {
                            index
                        }
                    });
                }
                return;
            }
            _ => {}
        }
        self.walk_expr(expr);
    }

    fn visit_stmt(&mut self, stmt: &mut TirStmt) {
        if let TirStmtKind::Let { local_index, .. } = &mut stmt.kind
            && *local_index == self.old_idx
        {
            *local_index = self.new_idx;
        }
        self.walk_stmt(stmt);
    }

    fn visit_pattern(&mut self, pattern: &mut TirPattern) {
        if let Some(local_index) = pattern.declared_local_index_mut()
            && *local_index == self.old_idx
        {
            *local_index = self.new_idx;
        }
        self.walk_pattern(pattern);
    }
}

/// Collects every local index a `let` or pattern binding introduces in the
/// *current function's* frame, so variadic for-of expansion knows which body
/// locals to retype or reallocate per cloned iteration. Stops at `Closure`
/// boundaries: those allocate in a separate index namespace, and collecting them
/// would let the reallocation loop corrupt closure-scoped slots.
struct LocalCollector {
    locals: Vec<u32>,
}

impl TirRefVisitor for LocalCollector {
    fn visit_expr(&mut self, expr: &TirExpr) {
        if matches!(&expr.kind, TirExprKind::Closure { .. }) {
            return;
        }
        self.walk_expr(expr);
    }

    fn visit_stmt(&mut self, stmt: &TirStmt) {
        if let TirStmtKind::Let { local_index, .. } = &stmt.kind {
            self.locals.push(*local_index);
        }
        self.walk_stmt(stmt);
    }

    fn visit_pattern(&mut self, pattern: &TirPattern) {
        if let Some((local_index, _)) = pattern.declared_local() {
            self.locals.push(local_index);
        }
        self.walk_pattern(pattern);
    }
}

fn locals_defined_in_expr(expr: &TirExpr) -> Vec<u32> {
    let mut collector = LocalCollector { locals: Vec::new() };
    collector.visit_expr(expr);
    collector.locals
}

fn locals_defined_in_block(block: &TirBlock) -> Vec<u32> {
    let mut collector = LocalCollector { locals: Vec::new() };
    collector.visit_block(block);
    collector.locals
}

/// Settle the slots still typed by a walk's element. Unrolling declares each
/// element's slots at that element's type, so such a slot takes the type its
/// `let` declares, and one nothing declares is a template no element took (an
/// unroll's binding, or a body over an empty pack) and becomes `()`.
fn settle_walk_template_locals(body: &TirBlock, locals: &mut [TirLocal], type_table: &TypeTable) {
    for (index, local) in locals.iter_mut().enumerate() {
        if type_table.mentions_pack_element(local.type_id) {
            local.type_id = local_type_in_block(body, index as u32).unwrap_or(TypeTable::UNIT);
            assert!(
                !type_table.mentions_pack_element(local.type_id),
                "unrolling declares every element's slots at a concrete type"
            );
        }
    }
}

/// Finds the declared type of a specific local index by scanning the `let`
/// statement or pattern binding that introduces it. A local is defined exactly
/// once, so the first match is the answer. Stops at `Closure` boundaries for
/// the same reason as [`LocalCollector`] — a closure-scoped local could share a
/// numeric index with the current frame's local and return the wrong type.
struct LocalTypeFinder {
    target: u32,
    found: Option<TypeId>,
}

impl TirRefVisitor for LocalTypeFinder {
    fn visit_expr(&mut self, expr: &TirExpr) {
        if self.found.is_some() || matches!(&expr.kind, TirExprKind::Closure { .. }) {
            return;
        }
        self.walk_expr(expr);
    }

    fn visit_stmt(&mut self, stmt: &TirStmt) {
        if let TirStmtKind::Let {
            local_index,
            type_id,
            ..
        } = &stmt.kind
            && *local_index == self.target
            && self.found.is_none()
        {
            self.found = Some(*type_id);
        }
        self.walk_stmt(stmt);
    }

    fn visit_pattern(&mut self, pattern: &TirPattern) {
        if let Some((local_index, type_id)) = pattern.declared_local()
            && local_index == self.target
            && self.found.is_none()
        {
            self.found = Some(type_id);
        }
        self.walk_pattern(pattern);
    }
}

fn local_type_in_expr(expr: &TirExpr, local_idx: u32) -> Option<TypeId> {
    let mut finder = LocalTypeFinder {
        target: local_idx,
        found: None,
    };
    finder.visit_expr(expr);
    finder.found
}

fn local_type_in_block(block: &TirBlock, local_idx: u32) -> Option<TypeId> {
    let mut finder = LocalTypeFinder {
        target: local_idx,
        found: None,
    };
    finder.visit_block(block);
    finder.found
}

/// Whether `expr` denotes local `local_index`, or a projection out of it.
///
/// Narrower than [`expr_reads_local`] on purpose: only these shapes make
/// `&expr` a reference *to the binding*, which is what pins a nested unroll's
/// receiver type. Merely reading the binding yields something else.
fn expr_projects_local(expr: &TirExpr, local_index: u32) -> bool {
    if let Some((step, base)) = step(expr) {
        return step != Step::Payload && expr_projects_local(base, local_index);
    }
    match &expr.kind {
        TirExprKind::Local { index, .. } => *index == local_index,
        TirExprKind::StructLiteral { fields, .. } => fields
            .iter()
            .any(|f| expr_projects_local(&f.value, local_index)),
        _ => false,
    }
}

/// Whether `expr` reads local `index` anywhere inside it.
struct LocalReadFinder {
    index: u32,
    found: bool,
}

impl TirRefVisitor for LocalReadFinder {
    fn visit_expr(&mut self, expr: &TirExpr) {
        if matches!(expr.kind, TirExprKind::Local { index, .. } if index == self.index) {
            self.found = true;
        }
        self.walk_expr(expr);
    }
}

fn expr_reads_local(expr: &TirExpr, index: u32) -> bool {
    let mut finder = LocalReadFinder {
        index,
        found: false,
    };
    finder.visit_expr(expr);
    finder.found
}

/// Give each element of an expanded `TypePackExpansion` its own locals.
///
/// Expanding `[..T::method()?]` clones the call per pack member, so every clone
/// carries the same local indices under a different element type. The first
/// element keeps the template's slots, retyped from its own bindings; later
/// elements move to fresh ones. Closures allocate in their own index namespace,
/// so their bodies are left alone.
struct PackExpansionLocalSplitter<'a> {
    local_count: &'a mut u32,
    locals: &'a mut Vec<TirLocal>,
}

impl PackExpansionLocalSplitter<'_> {
    fn split(&mut self, elements: &mut [TirExpr]) {
        let mut first_seen: IndexSet<u32> = IndexSet::default();
        for element in elements.iter_mut() {
            // An or-pattern binds the same slot in each alternative; that repeat
            // is not a collision between elements, so collapse it first.
            let defined: IndexSet<u32> = locals_defined_in_expr(element).into_iter().collect();
            for old_idx in defined {
                if first_seen.insert(old_idx) {
                    // Keeps the slot, but takes the binding's own type: pack
                    // substitution left the frame entry generic.
                    if let Some(concrete) = local_type_in_expr(element, old_idx)
                        && let Some(entry) = self.locals.get_mut(old_idx as usize)
                    {
                        entry.type_id = concrete;
                    }
                    continue;
                }
                let new_idx = *self.local_count;
                *self.local_count += 1;
                let local_type = local_type_in_expr(element, old_idx).unwrap_or_else(|| {
                    self.locals
                        .get(old_idx as usize)
                        .map_or(TypeTable::UNIT, |l| l.type_id)
                });
                self.locals
                    .push(TirLocal::synth(new_idx, local_type, false));
                LocalIndexRewriter { old_idx, new_idx }.visit_expr(element);
            }
        }
    }
}

impl TirMutVisitor for PackExpansionLocalSplitter<'_> {
    fn visit_expr(&mut self, expr: &mut TirExpr) {
        if matches!(expr.kind, TirExprKind::Closure { .. }) {
            return;
        }
        // Inner expansions first: an element's own copies of a nested one are
        // told apart there, and the fresh slots that leaves are then unique to
        // the element this level splits.
        self.walk_expr(expr);
        if let TirExprKind::TupleLiteral { elements } = &mut expr.kind {
            self.split(elements);
        }
    }
}

/// The type slots a `return` value carries in the current frame: the value's
/// own `type_id`, and a `VariantConstruct`'s `variant_type` plus its payload
/// chain. Closure bodies are their own frame.
///
/// Exactly the slots that must name the *enclosing* function's return type.
/// Everything else in an expanded `[..T::method()?]` element is per-element, a
/// call argument included: `return Result::Err(From::from(e))` returns the full
/// pack, but `e` is this element's error.
struct ReturnTypeSlots<F> {
    on_slot: F,
}

impl<F: FnMut(&mut TypeId)> ReturnTypeSlots<F> {
    fn new(on_slot: F) -> Self {
        Self { on_slot }
    }

    fn slots_of(&mut self, value: &mut TirExpr) {
        (self.on_slot)(&mut value.type_id);
        if let TirExprKind::VariantConstruct {
            variant_type,
            payload,
            ..
        } = &mut value.kind
        {
            (self.on_slot)(variant_type);
            if let Some(payload) = payload {
                self.slots_of(payload);
            }
        }
    }
}

impl<F: FnMut(&mut TypeId)> TirMutVisitor for ReturnTypeSlots<F> {
    fn visit_expr(&mut self, expr: &mut TirExpr) {
        if matches!(expr.kind, TirExprKind::Closure { .. }) {
            return;
        }
        self.walk_expr(expr);
    }

    fn visit_stmt(&mut self, stmt: &mut TirStmt) {
        if let TirStmtKind::Return { value: Some(value) } = &mut stmt.kind {
            self.slots_of(value);
        }
        self.walk_stmt(stmt);
    }
}

/// Fill in method-level `type_args` left empty because `T` came from a
/// `TypePack` element and only turns concrete after variadic expansion. Both
/// gates matter: the argument must read the loop binding — the one shape the
/// elaborator could not pin — and the callee must declare a method type param,
/// or the instance is named after an ordinary parameter's type instead.
struct MethodTypeArgInferer<'a> {
    type_table: &'a TypeTable,
    binding_local: u32,
    templates: &'a Templates,
}

impl MethodTypeArgInferer<'_> {
    /// Whether the callee declares a method-level type param. Only generic
    /// functions are registered as templates, so a miss is a definite "no".
    fn callee_is_method_generic(&self, func: &FunctionRef) -> bool {
        func.template
            .as_ref()
            .and_then(|id| self.templates.get(id))
            .is_some_and(|t| t.borrow().has_real_type_params())
    }
}

impl TirMutVisitor for MethodTypeArgInferer<'_> {
    fn visit_expr(&mut self, expr: &mut TirExpr) {
        if matches!(&expr.kind, TirExprKind::Closure { .. }) {
            return;
        }
        // Recurse first so nested calls are handled bottom-up, matching the
        // original walk order.
        self.walk_expr(expr);
        let TirExprKind::Call {
            func,
            type_args,
            args,
        } = &mut expr.kind
        else {
            return;
        };
        let (Some(receiver), args) = args.split() else {
            return;
        };
        let receiver = &receiver.expr;
        // Only methods with empty `type_args` and an empty `method_type_args`
        // need inference (the latter signals method-level type params inferred
        // from arguments rather than pinned by turbofish).
        if !type_args.is_empty() {
            return;
        }
        let Some(info) = &func.method_info else {
            return;
        };
        if !info.method_type_args.is_empty() {
            return;
        }
        let Some(first_arg) = args.first() else {
            return;
        };
        if !expr_reads_local(&first_arg.expr, self.binding_local) {
            return;
        }
        if !self.callee_is_method_generic(func) {
            return;
        }
        // Infer T from the first non-self argument's inner type. For
        // `element<T: Serialize>(&mut self, value: &T)` the first arg is `&T`,
        // so unwrap references to reach T.
        let arg_type = self.type_table.peel_refs(first_arg.expr.type_id);
        // Only set if `arg_type` is concrete (not a type param) and is not
        // already an impl-level type arg of the receiver (e.g. `List<String>`'s
        // `String`), which would double-count during instantiation.
        let is_concrete = !matches!(
            self.type_table.get(arg_type),
            ResolvedType::TypeParam { .. } | ResolvedType::TypePack { .. } | ResolvedType::Unknown
        );
        let receiver_impl_type_args = self
            .type_table
            .nominal_type_args(self.type_table.peel_refs(receiver.type_id))
            .unwrap_or_default();
        let is_impl_type_arg = receiver_impl_type_args.contains(&arg_type);
        if is_concrete && !is_impl_type_arg {
            type_args.push(arg_type);
        }
    }
}

impl Monomorphizer {
    /// Collect function instantiation sites from call expressions, skipping the
    /// `scanned` leading functions a previous run left rewritten.
    pub fn collect_function_instantiation_sites(
        &mut self,
        module: &TirModule,
        generic_functions: &Templates,
        unrewritten: Unrewritten,
    ) {
        let mut type_table = module.type_table.borrow_mut();
        for func_rc in unrewritten.functions(module) {
            self.collect_sites_in(&func_rc.borrow(), generic_functions, &mut type_table);
        }
        let mut collector = InstantiationCollector {
            mono: self,
            generic_functions,
            type_table: &mut type_table,
            template: None,
        };

        for global in unrewritten.globals(module) {
            collector.visit_expr(global.init.slot_expr());
        }
    }

    /// Queue what the reached `func` instantiates. A template's open calls are
    /// scanned once it is instantiated; its closed ones now, whether or not
    /// anything does.
    pub(super) fn collect_sites_in(
        &mut self,
        func: &TirFunction,
        generic_functions: &Templates,
        type_table: &mut TypeTable,
    ) {
        let template = func.as_template();
        if let Some(id) = &template {
            self.functions.reached_templates.insert(id.clone());
        }
        let Some(body) = &func.body else {
            return;
        };
        InstantiationCollector {
            mono: self,
            generic_functions,
            type_table,
            template: template.as_ref(),
        }
        .visit_block(body);
    }

    /// The template a call of `info` on the concrete `receiver` instantiates: a
    /// written block or blanket, else the derived body beside the receiver's head.
    pub(super) fn dispatch_template(
        &self,
        info: &LocalMethodName,
        receiver: TypeId,
        home: &ModuleSource,
        type_table: &TypeTable,
    ) -> Option<TemplateId> {
        method_template_at(&self.functions.trait_env, info, receiver, type_table).or_else(|| {
            info.trait_decl()?;
            let module = info.fq_base_struct_name().module().unwrap_or(home).clone();
            Some(TemplateId::derived(module, info))
        })
    }

    /// [`Self::dispatch_template`], or `blanket`'s method where one serves the call.
    fn served_template(
        &self,
        blanket: Option<&BlanketImpl>,
        info: &LocalMethodName,
        receiver: TypeId,
        home: &ModuleSource,
        type_table: &TypeTable,
    ) -> Option<TemplateId> {
        match blanket {
            Some(b) => self.functions.trait_env.call_template(b.def, info),
            None => self.dispatch_template(info, receiver, home, type_table),
        }
    }

    /// The template a static call on a generic block's head reaches at
    /// `head_args`: a block written for that instantiation wins over `written`.
    fn static_template_at(
        &self,
        written: Option<TemplateId>,
        info: &LocalMethodName,
        head_args: &[TypeId],
        type_table: &mut TypeTable,
    ) -> Option<TemplateId> {
        let Some(block) = written.as_ref().and_then(TemplateId::block) else {
            return written;
        };
        type_table
            .impl_target_at(block, head_args)
            .and_then(|receiver| {
                method_template_at(&self.functions.trait_env, info, receiver, type_table)
            })
            .or(written)
    }

    /// The value blanket a generic body checked `call` against, which an impl
    /// written for an instance outranks.
    fn checked_blanket(&self, call: &FunctionRef) -> Option<DefId> {
        call.template
            .as_ref()
            .and_then(TemplateId::block)
            .filter(|&block| self.functions.trait_env.blanket_of_block(block).is_some())
    }

    /// Record `call` where an impl other than the blanket `checked_against`
    /// answers it now, with the types the body gave it: the `args` it passes,
    /// as the callee's last parameters, and what it `returns`.
    fn note_outranked(
        &self,
        checked_against: Option<DefId>,
        call: &FunctionRef,
        args: impl Iterator<Item = TypeId>,
        returns: TypeId,
        span: Span,
    ) {
        let Some(blanket) = checked_against else {
            return;
        };
        if call.template.as_ref().and_then(TemplateId::block) == Some(blanket) {
            return;
        }
        self.outranked_calls.borrow_mut().push(OutrankedCall {
            module_source: self
                .instantiating_module
                .clone()
                .expect("a call is substituted inside an instance"),
            span,
            callee: call.clone(),
            args: args.collect(),
            returns,
        });
    }

    /// Point `call` at the instance `info` names, its block's arguments
    /// `impl_type_args` and its own `method_type_args`, both at this instance.
    fn rename_to_instance(
        &self,
        call: &mut FunctionRef,
        info: LocalMethodName,
        impl_type_args: Vec<TypeId>,
        method_type_args: Vec<TypeId>,
        type_table: &mut TypeTable,
    ) {
        let template =
            self.static_template_at(call.template.take(), &info, &impl_type_args, type_table);
        let module_source = template
            .as_ref()
            .map_or(call.module_source.clone(), |t| t.home(type_table.defs()));
        *call = FunctionRef {
            module_source,
            name: info.to_mangled_name(),
            template,
            monomorph_info: Some(MonomorphInfo {
                generic_name: mem::take(&mut call.name),
                impl_type_args,
                method_type_args,
                is_blanket: false,
            }),
            method_info: Some(info),
        };
    }

    /// The concrete type a `T^Trait::method` receiver dispatches on: what
    /// `substitution` fills the slot the call recorded with, or what a
    /// projection receiver (`T::Item`) binds at the instance. A receiver
    /// `substitution` does not fill is left for the substitution that does,
    /// and a blanket's receiver for its `MonomorphInfo`, which carries it.
    fn receiver_substitution_tid(
        &self,
        info: &LocalMethodName,
        substitution: &TypeArgMap,
        type_table: &mut TypeTable,
    ) -> Option<TypeId> {
        if !info.is_type_param_receiver {
            return None;
        }
        if info.receiver_param.is_some() {
            return self.receiver_param_answer(info, substitution);
        }
        let receiver = info.fq_struct_name();
        receiver.projected()?;
        let bound = |binder: &FqTypeName| self.named_answer(substitution, binder);
        Self::type_at_instance(&receiver, &bound, type_table)
    }

    /// What `substitution` fills the slot the call receiving `info` recorded
    /// with.
    fn receiver_param_answer(
        &self,
        info: &LocalMethodName,
        substitution: &TypeArgMap,
    ) -> Option<TypeId> {
        substitution.get(&info.receiver_param?).copied()
    }

    /// What `substitution` fills the current frame's parameter `binder` with.
    fn named_answer(&self, substitution: &TypeArgMap, binder: &FqTypeName) -> Option<TypeId> {
        substitution
            .get(self.current_param_substitution_key.get(binder)?)
            .copied()
    }

    /// Resolve a `T^Trait::method` static call's dispatch receiver, in order:
    /// the receiver's own impl, the newtype or reference link it inherits one
    /// from, a value blanket serving it — never inherited — then the base.
    fn type_param_dispatch_tid(
        &self,
        tid: TypeId,
        info: &LocalMethodName,
        type_table: &TypeTable,
    ) -> TypeId {
        let base = match type_table.get(tid) {
            // What the newtype inherits impls from, which for a newtype over a
            // `flags` type is that declaration — `representation_head` would
            // carry on to `u32`, the representation, whose impls are a
            // different set and which carries no `ReflectFlags` at all.
            ResolvedType::Newtype { .. } => type_table.reflect_structure_head(tid),
            ResolvedType::Ref(inner) | ResolvedType::MutRef(inner) => *inner,
            _ => return tid,
        };
        if base == tid {
            return tid;
        }
        let Some(trait_name) = &info.trait_name else {
            return tid;
        };
        // Identity is the one fact a newtype does not inherit (WEP 2026-06-13):
        // the root and the newtype kind are synthesized per newtype and carry
        // no AST header, so the checks below would peel past them and a
        // derivation would answer with the base's name. Every other trait does
        // inherit, and peeling is how it is reached. The root's wire-name
        // policy is not identity but a fact about the members, which a newtype
        // inherits too.
        if type_table.reflect_kind(tid) == Some(CompilerItem::ReflectNewtype)
            && let Some(declared) = trait_name.canonical()
            && let Some(reflect_trait) = type_table.compiler_items().trait_among(
                declared,
                &[CompilerItem::Reflect, CompilerItem::ReflectNewtype],
            )
        {
            let asks_policy = reflect_trait == CompilerItem::Reflect
                && info.method_name
                    == type_table
                        .compiler_items()
                        .method_name(CompilerItem::ReflectWireNamePolicy);
            return if asks_policy {
                type_table.wire_policy_subject(tid)
            } else {
                tid
            };
        }
        let trait_env = &self.functions.trait_env;
        if written_impl_at(trait_env, trait_name, tid, type_table) {
            return tid;
        }
        if let Some(link) = written_newtype_link(trait_env, trait_name, tid, type_table) {
            return link;
        }
        if ranked_value_blanket(trait_env, trait_name, tid, type_table).is_some() {
            return tid;
        }
        base
    }

    /// Where the impl serving `tid` lives. A newtype that wrote its own homes
    /// it in its own module; only an inherited impl lives with the base, which
    /// is the convention [`module_source_for_trait_impl`] peels to.
    fn impl_module_of_receiver(
        &self,
        type_table: &TypeTable,
        tid: TypeId,
        info: &LocalMethodName,
    ) -> Option<ModuleSource> {
        let link = info.trait_name.as_ref().and_then(|trait_name| {
            written_newtype_link(&self.functions.trait_env, trait_name, tid, type_table)
        });
        match link {
            Some(link) => type_table.nominal_head(link).map(|(_, m)| m),
            None => module_source_for_trait_impl(type_table, tid),
        }
    }

    /// Whether an operator on `id` lowers to a scalar instruction rather than
    /// the trait call monomorphization produced. A primitive *is* the
    /// instruction; a type that merely erases to one keeps its own impl.
    fn operator_lowers_to_scalar(
        &self,
        type_table: &TypeTable,
        id: TypeId,
        trait_name: Option<&FqTraitName>,
    ) -> bool {
        if !type_table.is_scalar_primitive_like(id) {
            return false;
        }
        if matches!(type_table.get(id), ResolvedType::Primitive(_)) {
            return true;
        }
        let Some(trait_name) = trait_name else {
            return true;
        };
        // `enum` and `flags` erase to a scalar without being a newtype link,
        // and an impl a link below the receiver wrote is still inherited.
        // Relowering over either takes the primitive's instruction instead.
        let trait_env = &self.functions.trait_env;
        !written_impl_at(trait_env, trait_name, id, type_table)
            && written_newtype_link(trait_env, trait_name, id, type_table).is_none()
    }

    /// `a.cmp(&b) == Ordering::Less` and its five siblings, on a receiver whose
    /// `<` is an instruction, as that instruction: `a < b`. A generic `a < b`
    /// reaches here as this shape, since a `T: Ord` body can only call `cmp`,
    /// and the call leaves an `Ordering` the optimizer must thread back to a
    /// `bool` before a guard over it reads as a comparison.
    fn fold_scalar_ord_cmp(
        &self,
        op: TirBinaryOp,
        left: &TirExpr,
        right: &TirExpr,
        type_table: &TypeTable,
    ) -> Option<TirExprKind> {
        let (func, args, enum_type, case_index) = match (&left.kind, &right.kind) {
            (
                TirExprKind::Call { func, args, .. },
                TirExprKind::EnumConstruct {
                    enum_type,
                    case_index,
                    ..
                },
            )
            | (
                TirExprKind::EnumConstruct {
                    enum_type,
                    case_index,
                    ..
                },
                TirExprKind::Call { func, args, .. },
            ) => (func, args, enum_type, case_index),
            _ => return None,
        };
        let ordering = type_table.compiler_item_def(CompilerItem::Ordering)?;
        if !matches!(type_table.get(*enum_type), ResolvedType::Enum { def } if *def == ordering) {
            return None;
        }
        let info = func.method_info.as_ref()?;
        let trait_name = info.trait_name.as_ref()?;
        let item = type_table
            .compiler_items()
            .trait_item_of_decl(type_table.defs().ast_id(trait_name.canonical()?));
        if item != Some(CompilerItem::Ord) || info.method_name != "cmp" {
            return None;
        }
        let (Some(receiver), [other]) = args.split() else {
            return None;
        };
        let receiver_type = type_table.peel_refs(receiver.expr.type_id);
        if !self.operator_lowers_to_scalar(type_table, receiver_type, Some(trait_name)) {
            return None;
        }
        let items = type_table.compiler_items();
        let less = items.require_enum_case(CompilerItem::OrderingLess).3;
        let greater = items.require_enum_case(CompilerItem::OrderingGreater).3;
        let op = match (op, *case_index) {
            (TirBinaryOp::Eq, i) if i == less => TirBinaryOp::Lt,
            (TirBinaryOp::Eq, i) if i == greater => TirBinaryOp::Gt,
            (TirBinaryOp::Eq, _) => TirBinaryOp::Eq,
            (TirBinaryOp::NotEq, i) if i == less => TirBinaryOp::GtEq,
            (TirBinaryOp::NotEq, i) if i == greater => TirBinaryOp::LtEq,
            (TirBinaryOp::NotEq, _) => TirBinaryOp::NotEq,
            _ => return None,
        };
        Some(TirExprKind::Binary {
            op,
            left: Box::new(unref_operand(&receiver.expr, type_table)),
            right: Box::new(unref_operand(&other.expr, type_table)),
        })
    }

    /// What synthesis gave open shape `origin` — its associated types and
    /// methods — instantiated at the closed shape the substitution recorded at
    /// `index` among `shape`'s makes from it. A method `shape` already has,
    /// from its own literal or another origin, is not made twice.
    pub(super) fn instantiate_shape_substitution(
        &mut self,
        shape: AnonStructId,
        index: usize,
        type_table: &mut TypeTable,
    ) -> Vec<TirFunction> {
        let ShapeSubstitution { origin, params } =
            type_table.shape_substitution(shape, index).clone();
        let concrete = type_table.make_struct(StructDef::Anon(shape));
        type_table.answer_members_of(concrete);
        let Some(methods) = self.structs.shape_methods.get(&origin).cloned() else {
            return Vec::new();
        };
        let param_key_by_binder = type_table.anon_shape_type_params(origin);
        let subject = type_table.fq_struct_head(StructDef::Anon(shape));
        let mut instances = Vec::new();
        for method in &methods {
            let method = method.borrow();
            let info = method
                .method_info
                .as_ref()
                .expect("a shape's synthesized method names its receiver")
                .at_owner(&subject);
            let name = info.to_mangled_name();
            if !self
                .functions
                .concrete_names
                .entry(method.module_source.clone())
                .or_default()
                .insert(name.clone())
            {
                continue;
            }
            let identity = InstanceIdentity {
                name,
                module_source: method.module_source.clone(),
                monomorph_info: None,
                method_info: Some(info),
            };
            instances.push(self.instantiate_with(
                &method,
                &params,
                param_key_by_binder.clone(),
                identity,
                type_table,
            ));
        }
        instances
    }

    /// Instantiate a generic function with concrete type arguments
    ///
    /// Note: `instantiate_function` is separate from `instantiate_method`
    pub fn instantiate_function(
        &mut self,
        generic: &TirFunction,
        key: &InstantiationKey,
        type_table: &mut TypeTable,
    ) -> Option<TirFunction> {
        let mangled_name = self.lookup_function_instantiation(key)?.clone();
<<<<<<< HEAD

        let mut substitution = TypeArgMap::default();

        // Read the shape off the declaration, never off `key`:
        // `InstantiationKey` leaves `method_info` out of its equality and hash,
        // so two keys differing only there share one entry.
        let receiver = generic.method_info.as_ref().map(|info| &info.receiver);
        let one_arg_per_param = receiver.is_some_and(Receiver::is_declared_type);
        let keyed_by_positions = one_arg_per_param || receiver.is_some_and(Receiver::is_function);
        // A declared or function target's key is its positions, read
        // structurally: a slot nested in one (`T` in `Pair<List<T>, i32>`) is
        // no key position. A block whose trait reference sets a slot is keyed
        // by every slot.
        if keyed_by_positions
            && !generic.impl_type_params.is_empty()
            && let Some(block) = generic.impl_origin
            && !type_table.impl_trait_sets_params(block)
        {
            substitution =
                type_table
                    .solver()
                    .impl_slots(type_table, None, block, &key.impl_type_args);
        } else {
            // A key in slot order holds one argument per parameter, a pack's
            // run as one tuple, and none for a pack whose run is empty: the
            // receiver places no slot of `impl<..T> Tr<[..T]> for Host`. Any
            // other is the impl's arguments written flat, a pack taking the run
            // its neighbours leave over and a projected pack answered whole, at
            // one position. Positions are indices.
            let pack = (generic.impl_type_params.iter())
                .find(|p| p.is_pack && !p.projected)
                .map(|p| p.id.index as usize);
            let per_param = args_per_param(
                &key.impl_type_args,
                generic.impl_type_params.len(),
                pack.filter(|_| !one_arg_per_param),
                |run| type_table.make_tuple(run),
            );
            for param in &generic.impl_type_params {
                let at = param.id.index as usize;
                let arg = match per_param.get(at) {
                    Some(&Some(arg)) => arg,
                    _ if pack == Some(at) => type_table.make_tuple(Vec::new()),
                    _ => continue,
                };
                substitution.insert(param.id, arg);
            }
        }
        for param in &generic.impl_type_params {
            assert!(
                substitution.contains_key(&param.id),
                "instance `{mangled_name}` leaves impl parameter `{}` ({:?}) unbound: {:?}",
                param.name,
                param.id,
                key.impl_type_args,
            );
        }

        let own = generic.type_params.iter().map(|param| param.id);
        substitution.extend(own.zip(key.method_type_args.iter().copied()));
||||||| 1df3b9a9f32

        let mut substitution = TypeArgMap::default();

        // Read the shape off the declaration, never off `key`:
        // `InstantiationKey` leaves `method_info` out of its equality and hash,
        // so two keys differing only there share one entry.
        let receiver = generic.method_info.as_ref().map(|info| &info.receiver);
        let one_arg_per_param = receiver.is_some_and(Receiver::is_declared_type);
        let keyed_by_positions = one_arg_per_param || receiver.is_some_and(Receiver::is_function);
        // A declared or function target's key is its positions, read
        // structurally: a slot nested in one (`T` in `Pair<List<T>, i32>`) is
        // no key position. A block whose trait reference sets a slot is keyed
        // by every slot.
        if keyed_by_positions
            && !generic.impl_type_params.is_empty()
            && let Some(block) = generic.impl_origin
            && !type_table.impl_trait_sets_params(block)
        {
            substitution =
                type_table
                    .solver()
                    .impl_slots(type_table, None, block, &key.impl_type_args);
        }
        let non_pack_impl_params_count = generic
            .impl_type_params
            .iter()
            .filter(|p| !p.is_pack)
            .count();
        for param in &generic.impl_type_params {
            let id = param.id;
            if substitution.contains_key(&id) {
                continue;
            }
            if param.is_pack && !param.projected {
                let before = id.index as usize;
                let pack_type = if one_arg_per_param {
                    key.impl_type_args
                        .get(before)
                        .copied()
                        .unwrap_or_else(|| type_table.make_tuple(vec![]))
                } else {
                    let pack_args_count = key
                        .impl_type_args
                        .len()
                        .saturating_sub(non_pack_impl_params_count);
                    let pack_args: Vec<TypeId> = key
                        .impl_type_args
                        .iter()
                        .skip(before)
                        .take(pack_args_count)
                        .copied()
                        .collect();
                    type_table.make_tuple(pack_args)
                };
                substitution.insert(id, pack_type);
            } else if let Some(&arg) = key.impl_type_args.get(id.index as usize) {
                substitution.insert(id, arg);
            }
        }
        for param in &generic.impl_type_params {
            assert!(
                substitution.contains_key(&param.id),
                "instance `{mangled_name}` leaves impl parameter `{}` ({:?}) unbound: {:?}",
                param.name,
                param.id,
                key.impl_type_args,
            );
        }

        let own = generic.type_params.iter().map(|param| param.id);
        substitution.extend(own.zip(key.method_type_args.iter().copied()));
=======
        let substitution = instance_substitution(generic, key, type_table).unwrap_or_else(|| {
            panic!(
                "instance `{mangled_name}` leaves an impl parameter unbound: {:?}",
                key.impl_type_args
            )
        });
>>>>>>> origin/main

        let param_key_by_binder: IndexMap<FqTypeName, TypeParamId> = generic
            .impl_type_params
            .iter()
            .chain(&generic.type_params)
            .map(|param| {
                let declared = type_table.make_declared_param(
                    param.id.owner,
                    param.name.clone(),
                    param.id.index,
                    param.is_pack,
                );
                (type_table.fq_type_name(declared), param.id)
            })
            .collect();

        // Mangle through `mangle_type_arg_for_generic` so the definition-side
        // struct name matches what call-site rewrites produce. With
        // `mangle_type_name` the definition said `Node<String>` and the call
        // site `Node<core:prelude/string.wado/String>`; the inliner then lost
        // the self-call link and `-O3` recursed into a stack overflow.
        let method_info = generic.method_info.as_ref().map(|info| {
            let impl_type_arg_names: Vec<FqTypeName> = key
                .impl_type_args
                .iter()
                .map(|&t| type_table.fq_type_name(t))
                .collect();
            let method_type_arg_names: Vec<FqTypeName> = key
                .method_type_args
                .iter()
                .map(|&t| type_table.fq_type_name(t))
                .collect();
            // A blanket impl's receiver IS one of its type params (e.g.
            // "I"): substitute the concrete name instead of appending args.
            let is_blanket = info
                .receiver()
                .is_declared_binder_of(generic.impl_type_params.iter().map(|p| p.name.as_str()));
            if let Some(named) = named_at_trait_args(generic, &key.impl_type_args, type_table) {
                LocalMethodName {
                    method_type_args: method_type_arg_names,
                    ..named
                }
            } else if is_blanket && !impl_type_arg_names.is_empty() {
                info.at_owner(&impl_type_arg_names[0])
            } else {
                info.with_type_args(&impl_type_arg_names, &method_type_arg_names)
            }
        });
        let identity = InstanceIdentity {
            name: mangled_name,
            module_source: key.module_source.clone(),
            monomorph_info: Some(MonomorphInfo {
                generic_name: generic.name.clone(),
                impl_type_args: key.impl_type_args.clone(),
                method_type_args: key.method_type_args.clone(),
                is_blanket: false,
            }),
            method_info,
        };
        self.current_effect_rows = match generic.impl_origin {
            Some(block) if !generic.impl_effect_params.is_empty() => {
                type_table.impl_effect_binding(block, &key.impl_type_args)
            }
            _ => IndexMap::default(),
        };
        assert_eq!(
            generic.effect_params.len(),
            key.effect_args.len(),
            "an instance binds each of its template's own effect parameters"
        );
        self.current_effect_rows.extend(
            generic
                .effect_params
                .iter()
                .zip(&key.effect_args)
                .map(|(param, row)| (RowVar::Param(param.binder), row.clone())),
        );
        let instance = self.instantiate_with(
            generic,
            &substitution,
            param_key_by_binder,
            identity,
            type_table,
        );
        self.current_effect_rows = IndexMap::default();
        Some(instance)
    }

    /// `generic` with `substitution` applied throughout, under the identity the
    /// caller gives the instance. `param_key_by_binder` resolves a
    /// `T^Trait::method` receiver to its slot by the parameter's binder.
    fn instantiate_with(
        &mut self,
        generic: &TirFunction,
        substitution: &TypeArgMap,
        param_key_by_binder: IndexMap<FqTypeName, TypeParamId>,
        identity: InstanceIdentity,
        type_table: &mut TypeTable,
    ) -> TirFunction {
        // Claims are per instantiation: this function gets its own `locals`
        // table, so no slot it unrolls into is shared with another's.
        self.unrolled_local_claims.borrow_mut().clear();
        self.current_param_substitution_key = param_key_by_binder;
        self.instantiating_module = Some(generic.module_source.clone());

        // Substitute types in parameters
        let params: Vec<TirParam> = generic
            .params
            .iter()
            .map(|param| TirParam {
                name: param.name.clone(),
                type_id: self.substitute_type(param.type_id, substitution, type_table),
                local_index: param.local_index,
                is_mut: param.is_mut,
                span: param.span,
            })
            .collect();

        // Substitute return type
        let return_type = self.substitute_type(generic.return_type, substitution, type_table);

        // Substitute types in `locals`
        let mut locals: Vec<TirLocal> = generic
            .locals
            .iter()
            .map(|local| TirLocal {
                name: local.name.clone(),
                type_id: self.substitute_type(local.type_id, substitution, type_table),
                is_mut: local.is_mut,
                span: local.span,
            })
            .collect();

        // Clone and substitute types in body
        let mut local_count = generic.local_count;
        self.current_impl_type_params = generic.impl_type_params.iter().map(|p| p.id).collect();
        self.current_impl_receiver = generic
            .method_info
            .as_ref()
            .map(LocalMethodName::fq_base_struct_name);
        let mut address_taken_locals = generic.address_taken_locals.clone();
        let body = generic.body.as_ref().map(|b| {
            let mut new_body = b.clone();
            self.substitute_types_in_block(
                &mut new_body,
                substitution,
                type_table,
                &mut local_count,
                &mut locals,
            );
            // Fixup TypePackExpansion: allocate separate locals for each expanded element
            PackExpansionLocalSplitter {
                local_count: &mut local_count,
                locals: &mut locals,
            }
            .visit_block(&mut new_body);
            HoleHolder {
                tt: type_table,
                address_taken: &mut address_taken_locals,
            }
            .visit_block(&mut new_body);
            settle_walk_template_locals(&new_body, &mut locals, type_table);
            new_body
        });

        TirFunction {
            module_source: identity.module_source,
            def_id: generic.def_id,
            is_async: generic.is_async,
            name: identity.name,
            visibility: generic.visibility,
            is_export: generic.is_export, // Inherit from generic
            type_params: vec![],          // Concrete function has no type params
            impl_type_params: vec![],     // Already monomorphized, no impl type params
            effect_params: Vec::new(),
            impl_effect_params: Vec::new(),
            impl_origin: None,
            monomorph_info: identity.monomorph_info,
            method_info: identity.method_info,
            params,
            return_type,
            task_return_type: None,
            effects: generic.effects.clone(),
            immediates: generic.immediates.clone(),
            declared: generic.declared.clone(),
            body,
            span: generic.span,
            local_count,
            locals,
            address_taken_locals,
            // Scratch local fields - computed by lower phase (after monomorphization)
            is_cm_binding: false,
            is_dispatch_wrapper: false,
            is_cm_export: false,
            inline_hint: generic.inline_hint,
            compiler_item: generic.compiler_item,
            optimizer_callee: generic.optimizer_callee.clone(),
            export_name: generic.export_name.clone(),
            allocator_tag: generic.allocator_tag.clone(),
            kind: instance_kind(&generic.kind),

            return_abi: tir::ReturnAbi::default(),
        }
    }

    /// Substitute type parameters in a block
    pub fn substitute_types_in_block(
        &self,
        block: &mut TirBlock,
        substitution: &TypeArgMap,
        type_table: &mut TypeTable,
        local_count: &mut u32,
        locals: &mut Vec<TirLocal>,
    ) {
        let has_variadic = block
            .stmts
            .iter()
            .any(|s| matches!(&s.kind, TirStmtKind::VariadicForOf { .. }));
        if has_variadic {
            let old_stmts = std::mem::take(&mut block.stmts);
            for mut stmt in old_stmts {
                if let TirStmtKind::VariadicForOf { .. } = &stmt.kind {
                    block.stmts.push(self.expand_variadic_for_of(
                        &mut stmt,
                        substitution,
                        type_table,
                        local_count,
                        locals,
                    ));
                } else {
                    self.substitute_types_in_stmt(
                        &mut stmt,
                        substitution,
                        type_table,
                        local_count,
                        locals,
                    );
                    block.stmts.push(stmt);
                }
            }
        } else {
            for stmt in &mut block.stmts {
                self.substitute_types_in_stmt(stmt, substitution, type_table, local_count, locals);
            }
        }
    }

    fn substitute_types_in_stmt(
        &self,
        stmt: &mut TirStmt,
        substitution: &TypeArgMap,
        type_table: &mut TypeTable,
        local_count: &mut u32,
        locals: &mut Vec<TirLocal>,
    ) {
        match &mut stmt.kind {
            TirStmtKind::Let { value, type_id, .. } => {
                *type_id = self.substitute_type(*type_id, substitution, type_table);
                if let Some(value) = value {
                    self.substitute_types_in_expr(
                        value,
                        substitution,
                        type_table,
                        local_count,
                        locals,
                    );
                }
            }
            TirStmtKind::Expr(expr) => {
                self.substitute_types_in_expr(expr, substitution, type_table, local_count, locals);
            }
            TirStmtKind::Return { value } => {
                if let Some(expr) = value {
                    self.substitute_types_in_expr(
                        expr,
                        substitution,
                        type_table,
                        local_count,
                        locals,
                    );
                }
            }
            TirStmtKind::If {
                condition,
                then_block,
                else_block,
            } => {
                self.substitute_types_in_expr(
                    condition,
                    substitution,
                    type_table,
                    local_count,
                    locals,
                );
                self.substitute_types_in_block(
                    then_block,
                    substitution,
                    type_table,
                    local_count,
                    locals,
                );
                if let Some(else_blk) = else_block {
                    self.substitute_types_in_block(
                        else_blk,
                        substitution,
                        type_table,
                        local_count,
                        locals,
                    );
                }
            }
            TirStmtKind::Loop { body } => {
                self.substitute_types_in_block(body, substitution, type_table, local_count, locals);
            }
            TirStmtKind::Break { value, .. } => {
                if let Some(v) = value {
                    self.substitute_types_in_expr(v, substitution, type_table, local_count, locals);
                }
            }
            TirStmtKind::Continue => {}
            TirStmtKind::LabeledBlock { block, .. } => {
                self.substitute_types_in_block(
                    block,
                    substitution,
                    type_table,
                    local_count,
                    locals,
                );
            }
            TirStmtKind::LetDestructure { pattern, value, .. } => {
                self.substitute_types_in_pattern(pattern, substitution, type_table);
                self.substitute_types_in_expr(value, substitution, type_table, local_count, locals);
            }
            TirStmtKind::TaskReturn { .. } => {
                unreachable!("TaskReturn should be eliminated by synthesis before this phase")
            }
            TirStmtKind::VariadicForOf { .. } => {
                unreachable!("VariadicForOf should be expanded in substitute_types_in_block")
            }
        }
    }

    /// `T::from(x)` at an instance where `T` and `x`'s type convert with no
    /// impl body behind them, [`TypeTable::converts_without_impl`]: the
    /// instance is `x`, cast to `T`. `expr`'s own type is already substituted,
    /// and it is `T`.
    fn cast_for_implicit_from(
        &self,
        expr: &TirExpr,
        substitution: &TypeArgMap,
        type_table: &mut TypeTable,
        local_count: &mut u32,
        locals: &mut Vec<TirLocal>,
    ) -> Option<TirExpr> {
        let TirExprKind::Call { func, args, .. } = &expr.kind else {
            return None;
        };
        let info = func.method_info.as_ref()?;
        if !info.is_type_param_receiver
            || info.method_name != "from"
            || info.trait_name.as_ref()?.head_only()
                != type_table.compiler_trait_fq(CompilerItem::From)
        {
            return None;
        }
        let (None, [arg]) = args.split() else {
            return None;
        };
        let target = expr.type_id;
        let source = self.substitute_type(arg.expr.type_id, substitution, type_table);
        if !type_table.converts_without_impl(target, source) {
            return None;
        }
        let mut value = arg.expr.clone();
        self.substitute_types_in_expr(&mut value, substitution, type_table, local_count, locals);
        Some(bare_cast(type_table, value, target, expr.span))
    }

    fn substitute_types_in_expr(
        &self,
        expr: &mut TirExpr,
        substitution: &TypeArgMap,
        type_table: &mut TypeTable,
        local_count: &mut u32,
        locals: &mut Vec<TirLocal>,
    ) {
        // Substitute the expression's own type
        expr.type_id = self.substitute_type(expr.type_id, substitution, type_table);

        if let Some(converted) =
            self.cast_for_implicit_from(expr, substitution, type_table, local_count, locals)
        {
            expr.rewrite(converted);
            return;
        }

        if matches!(expr.kind, TirExprKind::VariadicTupleComprehension { .. }) {
            self.expand_tuple_comprehension(expr, substitution, type_table, local_count, locals);
            return;
        }

        if let TirExprKind::Call {
            func, type_args, ..
        } = &expr.kind
            && func.is_builtin_named("replaced_on_assign")
        {
            let [held] = type_args[..] else {
                unreachable!("`replaced_on_assign` takes one type argument")
            };
            let held = self.substitute_type(held, substitution, type_table);
            if !type_table.contains_type_param(held) {
                let answer = type_table.is_boxed_reference_target(held);
                expr.rewrite(TirExpr::new(
                    TirExprKind::BoolLiteral(answer),
                    TypeTable::BOOL,
                    expr.span,
                ));
                return;
            }
        }

        // What the call recorded about its instance is written in this
        // template's frame, whether or not the callee's name mentions it.
        if let TirExprKind::Call { func, .. } = &mut expr.kind
            && let Some(recorded) = func.monomorph_info.as_mut()
        {
            for arg in recorded
                .impl_type_args
                .iter_mut()
                .chain(&mut recorded.method_type_args)
            {
                *arg = self.substitute_type(*arg, substitution, type_table);
            }
        }

        let (returns, span) = (expr.type_id, expr.span);
        match &mut expr.kind {
            TirExprKind::VariadicTupleComprehension { .. } => unreachable!("expanded above"),
            TirExprKind::Call {
                func: call_func,
                type_args,
                args,
            } if args.receiver().is_none() => {
                for type_arg in type_args.iter_mut() {
                    *type_arg = self.substitute_type(*type_arg, substitution, type_table);
                }
                let checked_against = self.checked_blanket(call_func);
                // A static method call carries method_info; substitute the type
                // args embedded in its mangled name too.
                let is_static_method = call_func.method_info.is_some();
                if is_static_method
                    && !substitution.is_empty()
                    && let Some(info) = call_func.method_info.clone()
                {
                    let info = self.trait_named_at_instance(info, substitution, type_table);
                    let old_func_name = call_func.name.clone();

                    // The callee's own monomorph_info, substituted above, is the
                    // single source of truth for its type args. The outer
                    // substitution's entries are the outer function's type
                    // params, not the callee's.
                    let (sub_impl_type_args, sub_method_type_args) = if let FunctionRef {
                        monomorph_info: Some(mi),
                        ..
                    } = &**call_func
                    {
                        (mi.impl_type_args.clone(), mi.method_type_args.clone())
                    } else if !self.current_impl_type_params.is_empty()
                        && info.struct_type_args.is_empty()
                        && self.current_impl_receiver.as_ref() == Some(&info.fq_base_struct_name())
                    {
                        // The callee has no monomorph_info, but the outer function
                        // has impl-level type params AND the callee's struct matches
                        // the outer impl's struct (e.g., we're inside
                        // `impl<K,V> TreeMap<K,V>` and calling `TreeMap::new()`).
                        // The elaborator didn't annotate the bare struct reference with
                        // type args, so we derive them from the outer substitution's
                        // impl-level entries.
                        let impl_args: Vec<TypeId> = self
                            .current_impl_type_params
                            .iter()
                            .map(|param| substitution[param])
                            .collect();
                        (impl_args, vec![])
                    } else {
                        (vec![], vec![])
                    };

                    // Build the new method info with substituted type names.
                    let mut new_info = if info.is_type_param_receiver {
                        // The struct name is a type parameter (e.g., T^Ord::cmp).
                        match self.receiver_substitution_tid(&info, substitution, type_table) {
                            Some(concrete_tid) => {
                                let dispatch_tid =
                                    self.type_param_dispatch_tid(concrete_tid, &info, type_table);
                                self.named_at_link(&info, concrete_tid, dispatch_tid, type_table)
                            }
                            None => info.clone(),
                        }
                    } else {
                        // Apply the callee's own substituted type args.
                        // Type args feeding into MethodInfo names use the
                        // qualified mangle so call sites match the
                        // function-definition naming produced by the
                        // `method_instantiation_name*` helpers.
                        let impl_names: Vec<FqTypeName> = sub_impl_type_args
                            .iter()
                            .map(|&tid| type_table.fq_type_name(tid))
                            .collect();
                        let method_names: Vec<FqTypeName> = sub_method_type_args
                            .iter()
                            .map(|&tid| type_table.fq_type_name(tid))
                            .collect();
                        if impl_names.is_empty() && method_names.is_empty() {
                            info.clone()
                        } else {
                            info.with_type_args(&impl_names, &method_names)
                        }
                    };
                    new_info.trait_type_args =
                        self.trait_args_at_instance(&info, substitution, type_table);
                    // A type-param receiver's name takes its method type args
                    // substituted too (R → FixedReader in a default trait method
                    // body calling Self::read::<R>(r)):
                    // at_owner replaces only the receiver.
                    if info.is_type_param_receiver && !sub_method_type_args.is_empty() {
                        new_info.method_type_args = sub_method_type_args
                            .iter()
                            .map(|&tid| type_table.fq_type_name(tid))
                            .collect();
                    }
                    if info.is_type_param_receiver {
                        new_info = self.named_by_impl(new_info);
                    }
                    let new_func_name = new_info.to_mangled_name();

                    // Each branch is gated on its own precondition, not on
                    // whether the mangled name changed. A type-param receiver
                    // needs queueing exactly when it resolved concretely — the
                    // name stays `S^…` for a user struct named `S`, and skipping
                    // it there leaves the instance unresolved at WIR build.
                    let receiver_tid = self
                        .receiver_substitution_tid(&info, substitution, type_table)
                        .map(|tid| self.type_param_dispatch_tid(tid, &info, type_table));
                    let receiver_is_concrete = receiver_tid.is_some_and(|tid| {
                        !matches!(
                            type_table.get(tid),
                            ResolvedType::TypeParam { .. } | ResolvedType::TypePack { .. }
                        )
                    });

                    if info.is_type_param_receiver {
                        if receiver_is_concrete {
                            let concrete_type_id = receiver_tid
                                .expect("receiver_is_concrete implies a resolved receiver");
                            let receiver_module = self.impl_module_of_receiver(
                                type_table,
                                concrete_type_id,
                                &new_info,
                            );
                            // Consult `concrete_impl_module_for` only: letting a
                            // generic `impl<T> Trait for Foo<T>` in would route
                            // `&List<i32>^Inspect` to List's impl instead of the
                            // ref blanket's, dropping the leading `&` at codegen.
                            // A generic impl lives in the receiver's own module.
                            let generic_or_concrete =
                                self.functions.generic_or_concrete_impl_module(
                                    &new_info,
                                    receiver_module.as_ref(),
                                    concrete_type_id,
                                    type_table,
                                );
                            let blanket = if generic_or_concrete.is_none() {
                                new_info.trait_name.as_ref().and_then(|tn| {
                                    ranked_value_blanket(
                                        &self.functions.trait_env,
                                        tn,
                                        concrete_type_id,
                                        type_table,
                                    )
                                    .cloned()
                                })
                            } else {
                                None
                            };
                            let blanket_module = blanket.as_ref().map(|b| b.module.clone());
                            let concrete_impl_module = self
                                .functions
                                .impl_module(&new_info, receiver_module.as_ref());
                            // The block the order selects names its own
                            // module, a block on a reference (`impl<T> Tr for
                            // &Holder<T>`) included, which no receiver indexes.
                            let concrete_module = new_info
                                .trait_name
                                .as_ref()
                                .and_then(|tn| {
                                    answering_block_module(
                                        &self.functions.trait_env,
                                        tn,
                                        concrete_type_id,
                                        type_table,
                                    )
                                })
                                .or(concrete_impl_module)
                                .or(blanket_module)
                                .or(receiver_module);
                            let method_type_arg_tids = sub_method_type_args;
                            // Generics have a defined home module by construction:
                            // either the trait-impl block's module, or — for
                            // auto-derived impls — the receiver type's module
                            // (`module_source_for_trait_impl`). Crash here rather
                            // than fall back to the call-site module; a failure
                            // means a missing prelude definition or an unhandled
                            // `ResolvedType` arm in `module_source_for_trait_impl`.
                            let resolved_module = concrete_module.unwrap_or_else(|| {
                                panic!(
                                    "no home module for generic dispatch `{}` \
                                         (concrete type id {:?}); add the missing impl \
                                         to the prelude, or extend \
                                         `module_source_for_trait_impl` for the receiver's \
                                         `ResolvedType` arm",
                                    new_info.to_mangled_name(),
                                    concrete_type_id,
                                )
                            });
                            let template = self.served_template(
                                blanket.as_ref(),
                                &new_info,
                                concrete_type_id,
                                &resolved_module,
                                type_table,
                            );
                            let impl_type_arg_tids = type_table
                                .generic_type_args(concrete_type_id)
                                .unwrap_or_default();
                            // A generic-instance receiver
                            // (`List<i32>^Default::default`) must queue its impl
                            // instantiation even with no method type args of its
                            // own — they are impl-level. A non-generic receiver
                            // (`i32^Default::default`) is a direct function,
                            // unless it dispatches through a blanket impl (see
                            // below).
                            let blanket_generic_name = blanket
                                .as_ref()
                                .map(|b| blanket_template_name(b, &new_info, type_table));
                            // The receiver, then whatever the blanket's bounds
                            // project off it. Keying by the receiver alone left
                            // a blanket reached from inside another instance's
                            // body — every link past the first of a newtype
                            // chain — with its other parameters unbound.
                            let blanket_impl_args = blanket.as_ref().and_then(|b| {
                                blanket_impl_args(
                                    &self.functions.trait_env,
                                    b,
                                    concrete_type_id,
                                    &new_info.trait_type_args,
                                    type_table,
                                )
                            });
                            let new_monomorph = if let Some(generic_name) = blanket_generic_name {
                                Some(MonomorphInfo {
                                    generic_name,
                                    impl_type_args: blanket_impl_args
                                        .unwrap_or_else(|| vec![concrete_type_id]),
                                    method_type_args: method_type_arg_tids,
                                    is_blanket: true,
                                })
                            } else if method_type_arg_tids.is_empty()
                                && impl_type_arg_tids.is_empty()
                            {
                                None
                            } else {
                                let base_info = LocalMethodName::new(
                                    new_info.fq_base_struct_name(),
                                    new_info.trait_name.clone(),
                                    new_info.method_name.clone(),
                                );
                                let generic_name = base_info.to_mangled_name();
                                Some(MonomorphInfo {
                                    generic_name,
                                    impl_type_args: impl_type_arg_tids,
                                    method_type_args: method_type_arg_tids,
                                    is_blanket: false,
                                })
                            };
                            let resolved_module = template
                                .as_ref()
                                .map_or(resolved_module, |t| t.home(type_table.defs()));
                            let trait_slots = template.as_ref().and_then(|template| {
                                self.trait_bound_slots(
                                    template,
                                    concrete_type_id,
                                    &new_info.trait_type_args,
                                    type_table,
                                )
                            });
                            let new_monomorph = match trait_slots {
                                Some(impl_type_args) => Some(MonomorphInfo {
                                    generic_name: old_func_name,
                                    impl_type_args,
                                    method_type_args: new_monomorph
                                        .map(|m| m.method_type_args)
                                        .unwrap_or_default(),
                                    is_blanket: false,
                                }),
                                None => new_monomorph,
                            };
                            **call_func = FunctionRef {
                                module_source: resolved_module,
                                name: new_func_name,
                                template,
                                monomorph_info: new_monomorph,
                                method_info: Some(new_info),
                            };
                        }
                    } else if new_func_name != old_func_name {
                        self.rename_to_instance(
                            call_func,
                            new_info,
                            sub_impl_type_args,
                            sub_method_type_args,
                            type_table,
                        );
                    }
                }
                for arg in &mut *args {
                    self.substitute_types_in_expr(
                        &mut arg.expr,
                        substitution,
                        type_table,
                        local_count,
                        locals,
                    );
                }
                self.note_outranked(
                    checked_against,
                    call_func,
                    args.iter().map(|arg| arg.expr.type_id),
                    returns,
                    span,
                );
            }
            TirExprKind::Call {
                func: method_func,
                type_args,
                args,
            } => {
                let (receiver, args) = args.split_mut();
                let receiver = &mut receiver.expect("the arm above takes a free call").expr;
                let written_layers = type_table.ref_depth(receiver.type_id);
                self.substitute_types_in_expr(
                    receiver,
                    substitution,
                    type_table,
                    local_count,
                    locals,
                );
                for type_arg in type_args.iter_mut() {
                    *type_arg = self.substitute_type(*type_arg, substitution, type_table);
                }
                for arg in &mut *args {
                    self.substitute_types_in_expr(
                        &mut arg.expr,
                        substitution,
                        type_table,
                        local_count,
                        locals,
                    );
                }

                // Capture trait info before substitution clears is_type_param_receiver
                let type_param_trait_info = method_func.method_info.as_ref().and_then(|i| {
                    if i.is_type_param_receiver {
                        let at_instance =
                            self.trait_named_at_instance(i.clone(), substitution, type_table);
                        Some((at_instance.trait_name, i.method_name.clone()))
                    } else {
                        None
                    }
                });

                let checked_against = self.checked_blanket(method_func);
                self.resolve_method_call_substitution(
                    method_func,
                    receiver.type_id,
                    substitution,
                    type_table,
                );
                self.note_outranked(
                    checked_against,
                    method_func,
                    args.iter().map(|arg| arg.expr.type_id),
                    returns,
                    span,
                );
                // A type parameter bound to a reference dispatches to its
                // pointee's impl, which takes the receiver with the layers the
                // generic body wrote over the parameter, not the reference's too.
                // A cell is a `Self` of its own, so its layers stay.
                if type_param_trait_info.is_some()
                    && method_func
                        .method_info
                        .as_ref()
                        .is_some_and(|info| info.ref_receiver().is_none())
                {
                    let substituted = receiver.take();
                    let own = type_table.ref_depth(type_table.peel_refs(substituted.type_id));
                    *receiver = deref_to_layers(substituted, written_layers + own, type_table);
                }

                // Primitives use direct Wasm instructions, not trait methods.
                // Convert back to a binary op when monomorphization concretized to a primitive.
                if let Some((trait_name_before, method_name_before)) = type_param_trait_info {
                    let recv_inner = type_table.peel_refs(receiver.type_id);
                    let trait_decl = trait_name_before.as_ref().and_then(FqTraitName::canonical);
                    // Which operator this is, by declaration: a user trait
                    // spelled `Neg` supplies no instruction of its own.
                    let item = trait_decl.and_then(|decl| {
                        type_table
                            .compiler_items()
                            .trait_item_of_decl(type_table.defs().ast_id(decl))
                    });
                    // The op decides first: a trait method that is no operator
                    // — `Display::to_string`, `Iterator::next` — must not pay
                    // for the receiver's impl-index query.
                    let unary = trait_method_to_unary_op(item, &method_name_before);
                    let binary = trait_method_to_binary_op(item, &method_name_before);
                    let lowers_to_scalar = (unary.is_some() || binary.is_some())
                        && self.operator_lowers_to_scalar(
                            type_table,
                            recv_inner,
                            trait_name_before.as_ref(),
                        );
                    if let Some(unary_op) = unary
                        && lowers_to_scalar
                    {
                        let operand = unref_operand(receiver, type_table);
                        expr.type_id = operand.type_id;
                        expr.kind = TirExprKind::Unary {
                            op: unary_op,
                            expr: Box::new(operand),
                        };
                    } else if let Some(binary_op) = binary
                        && lowers_to_scalar
                    {
                        let left = unref_operand(receiver, type_table);
                        let Some(arg) = args.first() else {
                            unreachable!("a binary-op trait method always takes one argument")
                        };
                        let right = unref_operand(&arg.expr, type_table);
                        let result_type =
                            if matches!(binary_op, TirBinaryOp::Eq | TirBinaryOp::NotEq) {
                                TypeTable::BOOL
                            } else {
                                left.type_id
                            };
                        expr.kind = TirExprKind::Binary {
                            op: binary_op,
                            left: Box::new(left),
                            right: Box::new(right),
                        };
                        expr.type_id = result_type;
                    }
                }
            }
            TirExprKind::CmRawCall { args, .. } => {
                for arg in args {
                    self.substitute_types_in_expr(
                        arg,
                        substitution,
                        type_table,
                        local_count,
                        locals,
                    );
                }
            }
            TirExprKind::Binary { op, left, right } => {
                self.substitute_types_in_expr(left, substitution, type_table, local_count, locals);
                self.substitute_types_in_expr(right, substitution, type_table, local_count, locals);
                // After type substitution, comparison operators on non-primitive
                // types must be lowered to Eq::eq / Ord::cmp method calls.
                if matches!(
                    *op,
                    TirBinaryOp::Eq
                        | TirBinaryOp::NotEq
                        | TirBinaryOp::Lt
                        | TirBinaryOp::Gt
                        | TirBinaryOp::LtEq
                        | TirBinaryOp::GtEq
                ) && let Some(new_kind) = try_lower_comparison(
                    &self.functions.trait_env,
                    expr.span,
                    *op,
                    left,
                    right,
                    type_table,
                ) {
                    expr.kind = new_kind;
                } else if let Some(new_kind) =
                    self.fold_scalar_ord_cmp(*op, left, right, type_table)
                {
                    expr.kind = new_kind;
                }
            }
            TirExprKind::Unary { expr: inner, .. } => {
                self.substitute_types_in_expr(inner, substitution, type_table, local_count, locals);
            }
            TirExprKind::Block(block) => {
                self.substitute_types_in_block(
                    block,
                    substitution,
                    type_table,
                    local_count,
                    locals,
                );
            }
            TirExprKind::If {
                condition,
                then_branch,
                else_branch,
            } => {
                self.substitute_types_in_expr(
                    condition,
                    substitution,
                    type_table,
                    local_count,
                    locals,
                );
                self.substitute_types_in_block(
                    then_branch,
                    substitution,
                    type_table,
                    local_count,
                    locals,
                );
                if let Some(else_blk) = else_branch {
                    self.substitute_types_in_block(
                        else_blk,
                        substitution,
                        type_table,
                        local_count,
                        locals,
                    );
                }
            }
            TirExprKind::ArrayLiteral { elements } => {
                // Homogeneous and spread-free: an array literal's elements are
                // plain expressions, so there is no second expansion pass.
                for elem in elements.iter_mut() {
                    self.substitute_types_in_expr(
                        elem,
                        substitution,
                        type_table,
                        local_count,
                        locals,
                    );
                }
            }
            TirExprKind::TupleLiteral { elements } => {
                // First pass: substitute types in all elements (skip TypePackExpansion —
                // those are expanded with per-element substitution in the second pass)
                for elem in elements.iter_mut() {
                    if !matches!(elem.kind, TirExprKind::TypePackExpansion { .. }) {
                        self.substitute_types_in_expr(
                            elem,
                            substitution,
                            type_table,
                            local_count,
                            locals,
                        );
                    }
                }
                // Second pass: expand TupleSpread and TypePackExpansion nodes
                let has_expansion = elements.iter().any(|e| {
                    matches!(
                        e.kind,
                        TirExprKind::TupleSpread { .. } | TirExprKind::TypePackExpansion { .. }
                    )
                });
                if has_expansion {
                    let old_elements = std::mem::take(elements);
                    for elem in old_elements {
                        if let TirExprKind::TupleSpread { ref expr } = elem.kind {
                            if let Some(inner_elems) = type_table.as_tuple(expr.type_id) {
                                for (i, &elem_type) in inner_elems.iter().enumerate() {
                                    elements.push(field_access(
                                        (**expr).clone(),
                                        i as u32,
                                        i.to_string(),
                                        elem_type,
                                        elem.span,
                                        type_table,
                                    ));
                                }
                            } else {
                                // Single-type spread (not a tuple), keep as-is
                                elements.push(*expr.clone());
                            }
                        } else if let TirExprKind::TypePackExpansion {
                            ref call_expr,
                            pack_type_id,
                            ..
                        } = elem.kind
                        {
                            // Expand type pack: for each concrete type in the pack,
                            // clone the expression and substitute with per-element types.
                            let pack = type_table.declared_param(pack_type_id);
                            let concrete_pack =
                                self.substitute_type(pack_type_id, substitution, type_table);
                            let pack_elems = type_table.elem_types_or_self(concrete_pack);
                            for &elem_type in &pack_elems {
                                let mut elem_call = call_expr.as_ref().clone();
                                // A `return` here exits the *enclosing* function,
                                // whose return type names the whole pack, so
                                // resolve those slots under the outer
                                // substitution — the per-element pass below then
                                // has nothing left to rewrite on them.
                                ReturnTypeSlots::new(|slot: &mut TypeId| {
                                    *slot = self.substitute_type(*slot, substitution, type_table);
                                    assert!(
                                        !type_table.mentions_param(*slot, pack),
                                        "return slot still names pack {pack:?}"
                                    );
                                })
                                .visit_expr(&mut elem_call);
                                // Per-element substitution: pack → single element type.
                                // This correctly rewrites the static call (T::method → i32::method)
                                // and the expression's own type (TypePack → i32).
                                let mut elem_sub = substitution.clone();
                                elem_sub.insert(pack, elem_type);
                                self.substitute_types_in_expr(
                                    &mut elem_call,
                                    &elem_sub,
                                    type_table,
                                    local_count,
                                    locals,
                                );
                                elements.push(elem_call);
                            }
                        } else {
                            elements.push(elem);
                        }
                    }
                    // Rebuild the tuple type from expanded element types.
                    let new_elem_types: Vec<TypeId> = elements.iter().map(|e| e.type_id).collect();
                    expr.type_id = type_table.make_tuple(new_elem_types);
                }
            }
            TirExprKind::Assign { target, value } => {
                self.substitute_types_in_expr(
                    target,
                    substitution,
                    type_table,
                    local_count,
                    locals,
                );
                self.substitute_types_in_expr(value, substitution, type_table, local_count, locals);
            }
            TirExprKind::Convert {
                expr: inner,
                target_type,
            } => {
                *target_type = self.substitute_type(*target_type, substitution, type_table);
                self.substitute_types_in_expr(inner, substitution, type_table, local_count, locals);
            }
            TirExprKind::FieldAccess { expr: inner, .. }
            | TirExprKind::Move { expr: inner }
            | TirExprKind::Reinterpret { expr: inner }
            | TirExprKind::Widen { value: inner } => {
                self.substitute_types_in_expr(inner, substitution, type_table, local_count, locals);
            }
            TirExprKind::ListViewOf { .. } => {
                unreachable!("synthesis::list_view expands every conversion")
            }
            TirExprKind::TupleSpread { expr: inner } => {
                self.substitute_types_in_expr(inner, substitution, type_table, local_count, locals);
            }
            TirExprKind::TupleLen { expr: len_inner } => {
                self.substitute_types_in_expr(
                    len_inner,
                    substitution,
                    type_table,
                    local_count,
                    locals,
                );
                // After substitution the tuple arity is concrete; fold to a
                // literal. The receiver may be behind a `&`/`&mut` (e.g. a
                // `self: &[..T]` impl), so peel refs before reading the arity.
                let peeled = type_table.peel_refs(len_inner.type_id);
                if let Some(elems) = type_table.as_tuple(peeled) {
                    let len = elems.len() as u64;
                    expr.kind = TirExprKind::IntLiteral {
                        value: len,
                        repr: len.to_string(),
                    };
                    expr.type_id = TypeTable::I32;
                }
            }
            TirExprKind::TupleZip { expr: zip_inner } => {
                self.substitute_types_in_expr(
                    zip_inner,
                    substitution,
                    type_table,
                    local_count,
                    locals,
                );
                let inner_expr = zip_inner.as_ref().clone();
                let transposed = transpose_tuple_expr(&inner_expr, expr.span, type_table);
                expr.kind = transposed.kind;
                expr.type_id = transposed.type_id;
            }
            TirExprKind::TypePackExpansion {
                call_expr,
                pack_type_id,
                ..
            } => {
                // Don't substitute inside call_expr here — it's expanded in TupleLiteral.
                // But do substitute the pack_type_id so we can look it up later.
                *pack_type_id = self.substitute_type(*pack_type_id, substitution, type_table);
                // Note: call_expr substitution happens during TupleLiteral expansion
                // with per-element substitutions. We still need to handle it if somehow
                // encountered outside TupleLiteral context.
                self.substitute_types_in_expr(
                    call_expr,
                    substitution,
                    type_table,
                    local_count,
                    locals,
                );
            }
            TirExprKind::Index { expr: array, index } => {
                self.substitute_types_in_expr(array, substitution, type_table, local_count, locals);
                self.substitute_types_in_expr(index, substitution, type_table, local_count, locals);
            }
            TirExprKind::Match {
                expr: scrutinee,
                arms,
            } => {
                self.substitute_types_in_expr(
                    scrutinee,
                    substitution,
                    type_table,
                    local_count,
                    locals,
                );
                for arm in arms {
                    self.substitute_types_in_pattern(&mut arm.pattern, substitution, type_table);
                    if let Some(guard) = &mut arm.guard {
                        self.substitute_types_in_expr(
                            guard,
                            substitution,
                            type_table,
                            local_count,
                            locals,
                        );
                    }
                    self.substitute_types_in_expr(
                        &mut arm.body,
                        substitution,
                        type_table,
                        local_count,
                        locals,
                    );
                }
            }
            TirExprKind::Closure {
                params,
                body,
                captures,
                body_locals,
                ..
            } => {
                for cap in captures {
                    cap.type_id = self.substitute_type(cap.type_id, substitution, type_table);
                }
                for local in params.iter_mut().chain(body_locals.iter_mut()) {
                    local.type_id = self.substitute_type(local.type_id, substitution, type_table);
                }
                // A closure numbers its locals in a frame of its own, so an
                // unroll in its body allocates and claims slots there.
                let mut frame: Vec<TirLocal> =
                    params.iter().chain(body_locals.iter()).cloned().collect();
                let mut frame_count = frame.len() as u32;
                let outer_claims = self.unrolled_local_claims.take();
                self.substitute_types_in_expr(
                    body,
                    substitution,
                    type_table,
                    &mut frame_count,
                    &mut frame,
                );
                *self.unrolled_local_claims.borrow_mut() = outer_claims;
                assert_eq!(
                    frame.len() as u32,
                    frame_count,
                    "a frame holds every local it allocates"
                );
                *body_locals = frame.split_off(params.len());
            }
            TirExprKind::StructLiteral {
                struct_type,
                struct_name,
                fields,
            } => {
                // First substitute field expressions (which will update expr.type_id)
                for field in fields {
                    self.substitute_types_in_expr(
                        &mut field.value,
                        substitution,
                        type_table,
                        local_count,
                        locals,
                    );
                }

                // Then substitute struct_type
                *struct_type = self.substitute_type(*struct_type, substitution, type_table);

                // Important: expr.type_id has already been substituted at the top
                // of this function. Use it to get the correct struct type and name
                // This handles the case where struct_type is a plain Struct but expr.type_id
                // has been properly substituted to the monomorphized version
                if expr.type_id != *struct_type {
                    *struct_type = expr.type_id;
                }

                if let ResolvedType::Struct { def, type_args } = type_table.get(*struct_type) {
                    *struct_name = type_table.struct_mangled_name(*def, type_args);
                }
            }
            TirExprKind::IndirectCall { callee, args } => {
                self.substitute_types_in_expr(
                    callee,
                    substitution,
                    type_table,
                    local_count,
                    locals,
                );
                for arg in args {
                    self.substitute_types_in_expr(
                        arg,
                        substitution,
                        type_table,
                        local_count,
                        locals,
                    );
                }
            }
            TirExprKind::VariantConstruct {
                variant_type,
                payload,
                ..
            } => {
                *variant_type = self.substitute_type(*variant_type, substitution, type_table);
                let original_payload_type = payload.as_ref().map(|p| p.type_id);
                if let Some(payload_expr) = payload {
                    self.substitute_types_in_expr(
                        payload_expr,
                        substitution,
                        type_table,
                        local_count,
                        locals,
                    );
                }
                // After substitution, if variant_type is still a bare Variant (from
                // generic library code), instantiate it with the payload type as
                // its argument (e.g., Option + &mut Node<String> → Option<&mut Node<String>>).
                // Only promote if the payload type was actually changed by substitution,
                // indicating the variant is generic. Non-generic variants like
                // `Shape { Circle(f64), Point }` have concrete payload types that aren't
                // affected by substitution and must keep no arguments.
                if let ResolvedType::Variant { def, type_args } =
                    type_table.get(*variant_type).clone()
                    && type_args.is_empty()
                    && let Some(payload_expr) = payload
                    && original_payload_type.is_some_and(|orig| orig != payload_expr.type_id)
                {
                    // The bare variant already names its declaration, so the
                    // instance is interned against that one — `Option` included.
                    let new_id = type_table.make_generic_instance(def, vec![payload_expr.type_id]);
                    *variant_type = new_id;
                    expr.type_id = new_id;
                }
                // Unit cases (None) will be handled by the translator's fallback
            }
            TirExprKind::LabeledBlock { block, .. } => {
                self.substitute_types_in_block(
                    block,
                    substitution,
                    type_table,
                    local_count,
                    locals,
                );
            }
            TirExprKind::GlobalVarSet { value, .. } => {
                self.substitute_types_in_expr(value, substitution, type_table, local_count, locals);
            }
            TirExprKind::VariantTag { expr } => {
                self.substitute_types_in_expr(expr, substitution, type_table, local_count, locals);
            }
            TirExprKind::VariantTest { expr, .. } => {
                self.substitute_types_in_expr(expr, substitution, type_table, local_count, locals);
            }
            TirExprKind::VariantPayload {
                expr, payload_type, ..
            } => {
                self.substitute_types_in_expr(expr, substitution, type_table, local_count, locals);
                *payload_type = self.substitute_type(*payload_type, substitution, type_table);
            }
            // A `FuncRef` carries `type_args` when the reference was pinned
            // by turbofish or expected-type inference. When the enclosing
            // function is itself generic, those args may contain `TypeParam`
            // ids that still need substitution before the monomorph collector
            // can queue the right instance.
            TirExprKind::FuncRef { type_args, .. } => {
                for arg in type_args.iter_mut() {
                    *arg = self.substitute_type(*arg, substitution, type_table);
                }
            }
            // Literals and other simple expressions
            TirExprKind::IntLiteral { .. }
            | TirExprKind::FloatLiteral { .. }
            | TirExprKind::BoolLiteral(_)
            | TirExprKind::CharLiteral(_)
            | TirExprKind::StringLiteral(_)
            | TirExprKind::BytesLiteral(_)
            | TirExprKind::Null
            | TirExprKind::Unit
            | TirExprKind::GlobalVarGet { .. }
            | TirExprKind::Capture { .. }
            | TirExprKind::EnumConstruct { .. }
            | TirExprKind::Local { .. } => {}
            TirExprKind::WithHandler { .. } => {
                unreachable!(
                    "WithHandler should be desugared by effect-dispatch synthesis before this phase"
                )
            }
        }
    }

    /// A type-param receiver whose param resolves to a *reference*
    /// (`..F::inspect()` on a `&List<i32>` struct field), or to a newtype over
    /// one, dispatches through the ref/mutref blanket
    /// (`impl<T: Inspect> Inspect for &T`), named by shape.
    /// The general path peels every ref off the auto-`&self`'d receiver, which
    /// would collapse `&List<i32>^Inspect` to `List<i32>::inspect` and drop the
    /// leading `&`. Resolve the param's own value (ref intact) and, if the order
    /// selects a `&T` blanket for it, route to that blanket in its own module
    /// and report `true`. Otherwise leave `method_func` untouched.
    fn try_ref_blanket_shortcut(
        &self,
        method_func: &mut FunctionRef,
        info: &LocalMethodName,
        substitution: &TypeArgMap,
        type_table: &mut TypeTable,
    ) -> bool {
        if !info.is_type_param_receiver {
            return false;
        }
        let Some(self_tid) = self.receiver_substitution_tid(info, substitution, type_table) else {
            return false;
        };
        let Some(trait_fq) = info.trait_name.as_ref() else {
            return false;
        };
        let Some((blanket, reference)) =
            ranked_ref_blanket(&self.functions.trait_env, trait_fq, self_tid, type_table)
        else {
            return false;
        };
        let (ref_kind, inner) = match type_table.get(reference) {
            ResolvedType::Ref(inner) => (RefKind::ImmutableReference, *inner),
            ResolvedType::MutRef(inner) => (RefKind::Mut, *inner),
            other => unreachable!("a blanket over a reference answers {other:?}"),
        };
        let method_type_args = recorded_method_type_args(method_func);
        let (ref_info, monomorph_info) = ref_blanket_instance(
            ref_blanket_generic(ref_kind, trait_fq, info),
            inner,
            self.trait_args_at_instance(info, substitution, type_table),
            method_type_args,
            type_table,
        );
        *method_func = FunctionRef {
            module_source: blanket.module.clone(),
            name: ref_info.to_mangled_name(),
            template: self.functions.trait_env.call_template(blanket.def, info),
            monomorph_info: Some(monomorph_info),
            method_info: Some(ref_info),
        };
        true
    }

    /// A call through a universal `&T` blanket at this instance: the `&` head
    /// stays, and the pointee it is named by is the one its recorded args name.
    fn substitute_ref_blanket_pointee(
        &self,
        method_func: &mut FunctionRef,
        info: &LocalMethodName,
        substitution: &TypeArgMap,
        type_table: &mut TypeTable,
    ) {
        let [pointee] = method_func
            .monomorph_info
            .as_ref()
            .expect("a `&T` blanket call records its pointee")
            .impl_type_args[..]
        else {
            panic!("a call written on a reference records one pointee");
        };
        let ref_kind = info
            .ref_receiver()
            .expect("a `&T` blanket call has a ref receiver");
        let trait_name = info
            .trait_name
            .as_ref()
            .expect("a `&T` blanket call names its trait");
        let method_type_args = recorded_method_type_args(method_func);
        let (ref_info, monomorph_info) = ref_blanket_instance(
            ref_blanket_generic(ref_kind, trait_name, info),
            pointee,
            self.trait_args_at_instance(info, substitution, type_table),
            method_type_args,
            type_table,
        );
        method_func.name = ref_info.to_mangled_name();
        method_func.monomorph_info = Some(monomorph_info);
        method_func.method_info = Some(ref_info);
    }

    /// The name with the template's type parameters replaced in the trait's
    /// arguments: `T^Add<T>::add` under `T = Meters` names `Add<Meters>`, and
    /// `T^Make<T::Base>::make` under `T = UserName` names `Make<String>`.
    ///
    /// Only a receiver the substitution answers carries its trait's arguments
    /// with it. An impl's own spelling is what defines it, whatever the caller's
    /// parameters are named.
    fn trait_named_at_instance(
        &self,
        info: LocalMethodName,
        substitution: &TypeArgMap,
        type_table: &mut TypeTable,
    ) -> LocalMethodName {
        let info = self.trait_rows_at_instance(info);
        if !info.is_type_param_receiver {
            return info;
        }
        let Some(trait_name) = info.trait_name.as_ref() else {
            return info;
        };
        if !trait_name.args_mention_binder() {
            return info;
        }
        let bound = |binder: &FqTypeName| self.named_answer(substitution, binder);
        let type_table = RefCell::new(type_table);
        let args: Vec<FqTypeName> = trait_name
            .args()
            .iter()
            .map(|arg| Self::trait_arg_at_instance(arg, &bound, &type_table))
            .collect();
        info.with_trait_type_args(&args)
    }

    /// `info` with each effect parameter its trait's arguments name replaced by
    /// the row the instance binds it to: `Tr<fn() with G>` under `G = Stdout`
    /// names `Tr<fn() with Stdout>`.
    fn trait_rows_at_instance(&self, info: LocalMethodName) -> LocalMethodName {
        let Some(trait_name) = info.trait_name.as_ref() else {
            return info;
        };
        if self.current_effect_rows.is_empty() {
            return info;
        }
        let at_instance = TypeTable::trait_at_rows(trait_name, &self.current_effect_rows);
        info.with_trait_type_args(at_instance.args())
    }

    /// One trait argument re-spelled at the instance, at every position a type
    /// stands in: `Make<List<T::Base>>` under `T = Bag` names `Make<List<String>>`.
    ///
    /// A position the frame does not bind stays as written: the instance is
    /// still inside a template, and the substitution that does bind it settles
    /// its name.
    /// `type_table` is lent to each node in turn, the rewrite holding no
    /// borrow of it across one.
    fn trait_arg_at_instance(
        arg: &FqTypeName,
        bound: &impl Fn(&FqTypeName) -> Option<TypeId>,
        type_table: &RefCell<&mut TypeTable>,
    ) -> FqTypeName {
        arg.rewrite(&|node| {
            // A family's projection is named at its arguments, which may be
            // any type, so it is spelled rather than looked up.
            if let Some(projected) = node.projected()
                && !node.args().is_empty()
            {
                let owning_trait = projected.owning_trait?;
                let family =
                    Self::family_at_instance(&projected, bound, &mut type_table.borrow_mut())?;
                let args: Vec<FqTypeName> = node
                    .args()
                    .iter()
                    .map(|arg| Self::trait_arg_at_instance(arg, bound, type_table))
                    .collect();
                return Some(type_table.borrow().family_name_at(
                    owning_trait,
                    projected.assoc,
                    family,
                    &args,
                ));
            }
            let answer = Self::type_at_instance(node, bound, &mut type_table.borrow_mut())?;
            Some(type_table.borrow().fq_type_name(answer))
        })
    }

    /// The type a name stands for at the instance: a binder the frame binds, or
    /// a projection off one — through any depth, since `C::Iter::Item` answers
    /// only once its own base does.
    fn type_at_instance(
        node: &FqTypeName,
        bound: &impl Fn(&FqTypeName) -> Option<TypeId>,
        type_table: &mut TypeTable,
    ) -> Option<TypeId> {
        if !node.args().is_empty() {
            return None;
        }
        if let Some(projected) = node.projected() {
            return Self::family_at_instance(&projected, bound, type_table);
        }
        bound(node)
    }

    /// What the projection `projected` binds at the instance, its own
    /// parameters still open: answered by the impl its trait is reached at.
    /// `None` for one written with no trait settled, which names no member.
    fn family_at_instance(
        projected: &Projected<'_>,
        bound: &impl Fn(&FqTypeName) -> Option<TypeId>,
        type_table: &mut TypeTable,
    ) -> Option<TypeId> {
        let owning_trait = projected.owning_trait?;
        let base_id = Self::type_at_instance(projected.base, bound, type_table)?;
        let trait_args: Option<Vec<TypeId>> = projected.trait_args.and_then(|args| {
            args.iter()
                .map(|arg| Self::type_at_instance(arg, bound, type_table))
                .collect()
        });
        type_table.answer_projection(
            base_id,
            &owning_trait,
            trait_args.as_deref(),
            projected.assoc,
            &[],
        )
    }

    /// The name with the trait's arguments cut back to what the answering impl
    /// writes. An instance minted under a longer name defines nothing.
    fn named_by_impl(&self, info: LocalMethodName) -> LocalMethodName {
        let shorter = || {
            let args = info.trait_name.as_ref()?.args();
            let kept = self.impl_written_trait_args(&info)?.len();
            (kept < args.len()).then(|| info.with_trait_type_args(&args[..kept]))
        };
        shorter().unwrap_or(info)
    }

    /// `info` named at `link`, the link of `receiver`'s newtype chain whose
    /// impl answers. An argument the call leaves to a `Self` default means
    /// `receiver` there, which the link's name alone would read as the link:
    /// `impl Tr<N> for Base` answers `N: Tr` and is named `Tr<N>`.
    fn named_at_link(
        &self,
        info: &LocalMethodName,
        receiver: TypeId,
        link: TypeId,
        type_table: &TypeTable,
    ) -> LocalMethodName {
        let at_link = info.at_owner(&type_table.fq_type_name(link));
        if link != receiver
            && let Some(trait_fq) = at_link.trait_name.as_ref()
            && let Some(trait_) = self.functions.trait_env.trait_def_of_fq(trait_fq)
            && let Some(filled) = self.functions.trait_env.args_with_defaults(
                trait_,
                trait_fq.args(),
                &type_table.fq_type_name(receiver),
            )
        {
            let spelled = at_link.with_trait_type_args(&filled);
            if self.impl_written_trait_args(&spelled).is_some() {
                return self.named_by_impl(spelled);
            }
        }
        self.named_by_impl(at_link)
    }

    /// The trait arguments the impl on `info`'s receiver answering its trait
    /// writes, its own parameters left standing.
    fn impl_written_trait_args(&self, info: &LocalMethodName) -> Option<&[FqTypeName]> {
        let trait_fq = info.trait_name.as_ref()?;
        let trait_ = self.functions.trait_env.trait_def_of_fq(trait_fq)?;
        self.functions
            .trait_env
            .impl_written_trait_args(info.receiver(), trait_, trait_fq.args())
    }

    /// The impl written on the reference a type-param receiver binds
    /// (`impl Show for &Wrap<T>` under `T = &Wrap<bool>`), where the order
    /// selects one: the call named as it names itself, and the template it
    /// instantiates. A reference to a newtype inherits the impl written on the
    /// same reference to a base down its chain, after the newtype's own level.
    fn ref_impl_at_instance(
        &self,
        info: &LocalMethodName,
        substitution: &TypeArgMap,
        type_table: &TypeTable,
    ) -> Option<(LocalMethodName, TemplateId)> {
        let bound = self.receiver_param_answer(info, substitution)?;
        let kind = RefKind::from_resolved(type_table.get(bound))?;
        let referent = type_table.peel_refs(bound);
        let trait_env = &self.functions.trait_env;
        let trait_fq = info.trait_name.as_ref()?;
        let trait_ = trait_env.trait_def_of_fq(trait_fq)?;
        let InstanceOrder::One(InstanceImpl {
            body: InstanceBody::Block(block),
            ..
        }) = type_table
            .solver()
            .instance_order(type_table, bound, trait_, trait_fq.args())?
        else {
            return None;
        };
        let on_ref = matches!(
            type_table.get(type_table.impl_target_whole(block)),
            ResolvedType::Ref(_) | ResolvedType::MutRef(_)
        );
        if !on_ref || trait_env.blanket_of_block(block).is_some() {
            return None;
        }
        let link = type_table.link_at_impl_target(block, referent);
        let at_bound = info.at_owner(&type_table.fq_type_name(link).with_reference(kind));
        let named = at_bound.with_trait_type_args(trait_env.spelled_trait_args(block, trait_));
        let template = trait_env
            .method_template(block, named.declared_method_name())?
            .called_by(&named);
        Some((named, template))
    }

    fn is_universal_ref_blanket_call(&self, func: &FunctionRef) -> bool {
        let Some(block) = func.template.as_ref().and_then(TemplateId::block) else {
            return false;
        };
        self.functions
            .trait_env
            .blanket_of_block(block)
            .is_some_and(|blanket| matches!(blanket.receiver, BlanketReceiver::Ref { .. }))
    }

    /// Resolve a method call in a generic body to its concrete target after
    /// substitution, delegating by receiver kind: a reference type-param to
    /// [`Self::try_ref_blanket_shortcut`], a type-param (`T^Ord::cmp` →
    /// `i32^Ord::cmp`) to [`Self::resolve_type_param_dispatch`], anything else
    /// (`List<T>::len` → `List<i32>::len`) to [`Self::resolve_generic_dispatch`].
    fn resolve_method_call_substitution(
        &self,
        method_func: &mut FunctionRef,
        receiver_type_id: TypeId,
        substitution: &TypeArgMap,
        type_table: &mut TypeTable,
    ) {
        if substitution.is_empty() {
            return;
        }
        let Some(info) = method_func.method_info.clone() else {
            return;
        };
        let info = self.trait_named_at_instance(info, substitution, type_table);

        // A block written for a projection (`impl<G, E> Tr<G> for G::Of<E>`)
        // is named by the slots the call recorded, which the receiver, once
        // substituted, no longer shows. Its receiver is left unmarked exactly
        // where the elaborator recorded every slot.
        if !info.is_type_param_receiver
            && let Some(block) = method_func.template.as_ref().and_then(TemplateId::block)
            && type_table.impl_targets_projection(block)
        {
            let mi = method_func
                .monomorph_info
                .as_ref()
                .expect("a call on a projection's block records its slots");
            let [impl_type_args, method_type_args] = [&mi.impl_type_args, &mi.method_type_args]
                .map(|args| {
                    args.iter()
                        .map(|&tid| self.substitute_type(tid, substitution, type_table))
                        .collect::<Vec<_>>()
                });
            let names = |args: &[TypeId]| -> Vec<FqTypeName> {
                args.iter()
                    .map(|&tid| type_table.fq_type_name(tid))
                    .collect()
            };
            let mut new_info =
                info.with_type_args(&names(&impl_type_args), &names(&method_type_args));
            new_info.trait_type_args = self.trait_args_at_instance(&info, substitution, type_table);
            self.rename_to_instance(
                method_func,
                new_info,
                impl_type_args,
                method_type_args,
                type_table,
            );
            return;
        }

        // An impl written for the reference itself outranks the `&T` blanket.
        let (ref_impl, ref_impl_template) = info
            .is_type_param_receiver
            .then(|| self.ref_impl_at_instance(&info, substitution, type_table))
            .flatten()
            .unzip();
        if ref_impl.is_none()
            && self.try_ref_blanket_shortcut(method_func, &info, substitution, type_table)
        {
            return;
        }
        if self.is_universal_ref_blanket_call(method_func) {
            self.substitute_ref_blanket_pointee(method_func, &info, substitution, type_table);
            return;
        }

        // Check if the struct actually needs type arg substitution.
        // Skip for non-generic structs (e.g., String::push_str from template strings)
        // that happen to appear inside a generic impl block.
        let has_explicit_type_params = info.struct_name() != info.base_struct_name();
        let receiver_is_generic = {
            let base = type_table.peel_refs(receiver_type_id);
            // Unwrap Newtype to check if the underlying base type is generic
            let effective = match type_table.get(base) {
                ResolvedType::Newtype { base_type, .. } => *base_type,
                _ => base,
            };
            match type_table.get(effective) {
                ResolvedType::Tuple(_)
                | ResolvedType::BuiltinArray(_)
                | ResolvedType::Struct { .. } => true,
                ResolvedType::Resource { type_args, .. }
                | ResolvedType::Variant { type_args, .. } => !type_args.is_empty(),
                _ => false,
            }
        };
        // Newtype-override guard: when the method already names a newtype with
        // its OWN impl of this trait (e.g. `ByteList^Serialize::serialize`) and
        // the receiver IS that newtype, keep the name as-is. The
        // `receiver_is_generic` path below would otherwise peel the newtype to
        // its erased base (`List<u8>`) and retarget at the inherited base impl.
        if self.receiver_keeps_newtype_own_impl(receiver_type_id, type_table, &info) {
            return;
        }

        let needs_struct_type_args =
            has_explicit_type_params || info.is_type_param_receiver || receiver_is_generic;

        let old_func_name = method_func.name.clone();
        let module_source = method_func.module_source.clone();

        // Build type args from substitution
        let mut sorted_entries: Vec<_> = substitution.iter().collect();
        sorted_entries.sort_by_key(|(idx, _)| **idx);
        let type_names: Vec<String> = sorted_entries
            .iter()
            .map(|(_, tid)| type_table.mangle_type_name(**tid))
            .collect();
        let type_args: Vec<TypeId> = sorted_entries.iter().map(|(_, tid)| **tid).collect();

        let sub_method_type_args = recorded_method_type_args(method_func);

        // Compute the new method info with concrete type names.
        // If the struct is a type param (e.g., T^Ord::cmp), substitute the struct
        // name directly instead of adding type args.
        let mut new_info = if let Some(ref_impl) = ref_impl {
            ref_impl
        } else if info.is_type_param_receiver && !type_names.is_empty() {
            // Use the (already-substituted) receiver type to find the concrete name.
            let inner = type_table.peel_refs(receiver_type_id);
            // The link of the receiver's chain the order selects names the
            // call: the receiver where its own written impl answers.
            let candidate = self.named_by_impl(info.at_owner(&type_table.fq_type_name(inner)));
            let written_at_receiver = info.trait_name.as_ref().is_some_and(|trait_name| {
                written_impl_at(&self.functions.trait_env, trait_name, inner, type_table)
            });
            if written_at_receiver || self.reflect_blanket_claims(&info, inner, type_table) {
                candidate
            } else if let Some(link) = info.trait_name.as_ref().and_then(|trait_name| {
                written_newtype_link(&self.functions.trait_env, trait_name, inner, type_table)
            }) {
                self.named_at_link(&info, inner, link, type_table)
            } else {
                // Newtypes must inherit the underlying head, else the trait_env
                // candidate lookup misses the per-type impl.
                let resolved_inner = type_table.representation_head(inner);
                self.named_at_link(&info, inner, resolved_inner, type_table)
            }
        } else if needs_struct_type_args {
            // Resolve through newtypes so the receiver matches the TraitEnv key
            // for the template's home module (issue #1110).
            let recv_inner = type_table.peel_refs(receiver_type_id);
            let resolved_recv = type_table.representation_head(recv_inner);
            let mut new_info = info.at_owner(&type_table.fq_type_name(resolved_recv));
            // For ref-type impls (e.g., impl IntoIterator for &List<T>), preserve
            // the ref receiver (`&` / `&mut`) so that the monomorphizer selects the
            // correct generic function template ("&List^IntoIterator::into_iter" instead
            // of "List^IntoIterator::into_iter").
            if info.is_ref_impl {
                new_info.receiver = info.receiver.clone();
            }
            new_info
        } else {
            info.clone()
        };
        if !sub_method_type_args.is_empty() {
            new_info.method_type_args = sub_method_type_args
                .iter()
                .map(|&tid| type_table.fq_type_name(tid))
                .collect();
        }
        new_info.trait_type_args = self.trait_args_at_instance(&info, substitution, type_table);
        let new_func_name = new_info.to_mangled_name();

        if new_func_name == old_func_name {
            // A slot the trait reference sets shows in no name, only in the
            // arguments the call recorded.
            if let Some(mi) = &mut method_func.monomorph_info {
                for arg in &mut mi.impl_type_args {
                    *arg = self.substitute_type(*arg, substitution, type_table);
                }
            }
            return;
        }

        let call = SubstitutedCall {
            info: new_info,
            mangled: new_func_name,
            original_name: old_func_name,
            type_args,
            method_type_args: sub_method_type_args,
            module_source,
        };
        if info.is_type_param_receiver {
            self.resolve_type_param_dispatch(
                method_func,
                receiver_type_id,
                ref_impl_template,
                type_table,
                call,
            );
        } else {
            self.resolve_generic_dispatch(method_func, receiver_type_id, type_table, call);
        }
    }

    /// The trait arguments `info`'s call names, at this instance.
    fn trait_args_at_instance(
        &self,
        info: &LocalMethodName,
        substitution: &TypeArgMap,
        type_table: &mut TypeTable,
    ) -> Vec<TypeId> {
        info.trait_type_args
            .iter()
            .map(|&tid| self.substitute_type(tid, substitution, type_table))
            .collect()
    }

    /// Every slot of `template`'s block at `receiver`, where its trait reference
    /// binds one the receiver does not show (`G` in `impl<G: Back> Shown<G> for
    /// i32`): read off `asked`, the arguments the bound dispatched through names
    /// at this instance. `None` where `receiver`, as the caller reads its impl
    /// arguments off it, shows every slot. A block written on a reference is
    /// matched at that reference to `receiver`'s referent, however many
    /// references the dispatch went through.
    fn trait_bound_slots(
        &self,
        template: &TemplateId,
        receiver: TypeId,
        asked: &[TypeId],
        type_table: &mut TypeTable,
    ) -> Option<Vec<TypeId>> {
        let block = template.block()?;
        let template = self.functions.templates.get(template)?.borrow();
        let receiver_args = type_table.generic_type_args(receiver).unwrap_or_default();
        let referent = type_table.peel_refs(receiver);
        let mut slots = open_slots(&template, &receiver_args, type_table)?;
        // A block on a reference is asked at that reference to the link of
        // the referent's newtype chain the block names.
        let link = type_table.link_at_impl_target(block, referent);
        let asked_receiver = match type_table.get(type_table.impl_target_whole(block)) {
            ResolvedType::Ref(_) => type_table.intern(ResolvedType::Ref(link)),
            ResolvedType::MutRef(_) => type_table.intern(ResolvedType::MutRef(link)),
            _ => referent,
        };
        let ask = ImplAsk::Whole {
            receiver: Some(asked_receiver),
            trait_args: asked,
        };
        let solver = type_table.solver();
        match solver.impl_binding_at(type_table, None, block, ask) {
            ImplReach::Binds(bound) => {
                for (slot, ty) in bound {
                    slots.entry(slot).or_insert(ty);
                }
            }
            ImplReach::Misses => unreachable!("the bound dispatched through this block"),
        }
        impl_args_in_slot_order(
            block,
            impl_slot_end(&template.impl_type_params),
            &slots,
            &receiver_args,
        )
    }

    /// Whether `receiver` derives `info`'s trait through a `Reflect*` blanket.
    ///
    /// A `flags` type erases to `u32` and an erased base carries no reflect
    /// kind, so peeling the receiver before the blanket lookup drops the
    /// derivation its declaration owns. A newtype over a non-reflect base keeps
    /// inheriting the base's impl.
    fn reflect_blanket_claims(
        &self,
        info: &LocalMethodName,
        receiver: TypeId,
        type_table: &TypeTable,
    ) -> bool {
        let Some(trait_name) = &info.trait_name else {
            return false;
        };
        if !has_reflect_kind(receiver, type_table) {
            return false;
        }
        ranked_value_blanket(&self.functions.trait_env, trait_name, receiver, type_table)
            .is_some_and(|blanket| blanket_is_reflect_keyed(&blanket.bounds, type_table))
    }

    /// Route a type-param receiver (`T^Trait::method`, resolved to a concrete
    /// type) to its impl: a concrete/generic per-type impl in the receiver's
    /// module, or — when the type has none — a blanket impl in the blanket's
    /// module. Only claims the blanket if the receiver satisfies its param
    /// bound, and keys the `ReflectStruct` struct blanket by `[T, Fields]`.
    /// `ref_impl` is the template of an impl written on the reference the
    /// receiver binds, which answers ahead of any lookup on the receiver.
    fn resolve_type_param_dispatch(
        &self,
        method_func: &mut FunctionRef,
        receiver_type_id: TypeId,
        ref_impl: Option<TemplateId>,
        type_table: &mut TypeTable,
        call: SubstitutedCall,
    ) {
        let SubstitutedCall {
            info: new_info,
            mangled: new_func_name,
            original_name: old_func_name,
            type_args,
            method_type_args,
            module_source,
        } = call;
        let receiver_module = {
            let inner = type_table.peel_refs(receiver_type_id);
            self.impl_module_of_receiver(type_table, inner, &new_info)
        };
        // Consult `concrete_impl_module_for` only: a broader `impl_module_for`
        // would route `&List<i32>^Inspect` to List's generic impl instead of the
        // ref blanket's, dropping the leading `&` at codegen. With no concrete
        // impl, a generic one lives in the receiver type's own module — how
        // newtype inheritance reuses it — and only a blanket in `blanket_impls`.
        let generic_or_concrete = self.functions.generic_or_concrete_impl_module(
            &new_info,
            receiver_module.as_ref(),
            receiver_type_id,
            type_table,
        );
        // Module and receiver param must be read off this same blanket: the
        // call-site type-param head matches only a direct `T::method` call.
        let blanket = if ref_impl.is_none() && generic_or_concrete.is_none() {
            let recv_inner = type_table.peel_refs(receiver_type_id);
            new_info.trait_name.as_ref().and_then(|tn| {
                ranked_value_blanket(&self.functions.trait_env, tn, recv_inner, type_table).cloned()
            })
        } else {
            None
        };
        let blanket_module = blanket.as_ref().map(|b| b.module.clone());
        let template = ref_impl.or_else(|| {
            self.served_template(
                blanket.as_ref(),
                &new_info,
                type_table.peel_refs(receiver_type_id),
                receiver_module.as_ref().unwrap_or(&module_source),
                type_table,
            )
        });
        let concrete_module = template
            .as_ref()
            .map(|template| template.home(type_table.defs()))
            .or(receiver_module);

        let receiver_has_type_args = {
            let inner = type_table.peel_refs(receiver_type_id);
            // Peel newtypes: `type FieldValue = List<u8>` inherits
            // List's generic-impl dispatch, so the call must not be
            // marked blanket even though FieldValue itself has no impl.
            let resolved = type_table.representation_head(inner);
            matches!(
                type_table.get(resolved),
                ResolvedType::Struct {
                    def: StructDef::Decl(_),
                    type_args: elems,
                } | ResolvedType::Variant { type_args: elems, .. }
                    | ResolvedType::Tuple(elems) if !elems.is_empty()
            ) || matches!(type_table.get(resolved), ResolvedType::BuiltinArray(_))
        };
        // A generic-instance receiver normally reaches a generic impl on its
        // own type, which the receiver scan instantiates. Reaching a blanket
        // instead means the type has no impl of its own, so nothing else queues
        // that instance.
        let served_by_receiver_scan = receiver_has_type_args && blanket_module.is_none();
        let trait_slots = template.as_ref().and_then(|template| {
            self.trait_bound_slots(
                template,
                type_table.peel_refs(receiver_type_id),
                &new_info.trait_type_args,
                type_table,
            )
        });
        let monomorph_info = if let Some(impl_type_args) = trait_slots {
            Some(MonomorphInfo {
                generic_name: old_func_name,
                impl_type_args,
                method_type_args,
                is_blanket: false,
            })
        } else if self.functions.has_impl(&new_info) || served_by_receiver_scan {
            None
        } else {
            // Blanket impl: an associated-type projection (`S::SeqSerializer^…`)
            // keeps `new_func_name`; every other blanket is keyed by its own
            // receiver param.
            let recv_inner = type_table.peel_refs(receiver_type_id);
            // A blanket `impl<T: Bound<Assoc = P>, P> Trait for T` is keyed by
            // `[T, T::Assoc, …]`, so its instance name matches the template's
            // arity. A plain one-arg blanket (`impl<I: Iterator> IntoIterator
            // for I`) projects nothing and stays keyed by the call-site args.
            let projected = blanket.as_ref().and_then(|b| {
                blanket_impl_args(
                    &self.functions.trait_env,
                    b,
                    recv_inner,
                    &new_info.trait_type_args,
                    type_table,
                )
            });
            let has_projected = projected.as_ref().is_some_and(|args| args.len() > 1);
            let blanket_name = if let Some(b) = blanket.as_ref() {
                blanket_template_name(b, &new_info, type_table)
            } else {
                old_func_name
            };
            let blanket_impl_args = match projected {
                Some(args) if has_projected => args,
                // A value blanket is keyed by the receiver it serves. The
                // enclosing function's arguments name that only where the
                // receiver is its first parameter, never for `X::Item`.
                _ if blanket.is_some() => vec![recv_inner],
                _ => type_args,
            };
            Some(MonomorphInfo {
                generic_name: blanket_name,
                impl_type_args: blanket_impl_args,
                // A pack-bound blanket's template is shared across every
                // (subject, method arg) pair, so its instance needs both. A
                // per-type impl already carries its method args in the mangled
                // name; keying on them too mints a second instance under it.
                method_type_args: if has_projected {
                    method_type_args
                } else {
                    Vec::new()
                },
                is_blanket: true,
            })
        };
        let home = concrete_module.unwrap_or_else(|| module_source.clone());
        *method_func = FunctionRef {
            module_source: home,
            name: new_func_name,
            template,
            monomorph_info,
            method_info: Some(new_info),
        };
    }

    /// Normal monomorphization for a concrete/generic receiver (`List<T>::len` →
    /// `List<i32>::len`): keep any existing blanket `monomorph_info`, and
    /// re-resolve the body's home module through `TraitEnv` for the
    /// post-substitution name.
    fn resolve_generic_dispatch(
        &self,
        method_func: &mut FunctionRef,
        receiver_type_id: TypeId,
        type_table: &mut TypeTable,
        call: SubstitutedCall,
    ) {
        let SubstitutedCall {
            info: new_info,
            mangled: new_func_name,
            original_name: old_func_name,
            type_args,
            method_type_args: _,
            module_source,
        } = call;
        let (existing_generic_name, existing_impl_ta, existing_method_ta, existing_is_blanket) =
            match method_func {
                FunctionRef {
                    monomorph_info: Some(mi),
                    ..
                } => (
                    Some(mi.generic_name.clone()),
                    Some(mi.impl_type_args.clone()),
                    Some(mi.method_type_args.clone()),
                    mi.is_blanket,
                ),
                _ => (None, None, None, false),
            };
        // The body was checked against a block reaching every instance its
        // parameters stood for; at this one a block written for it alone wins.
        let written = method_func.template.take();
        let template = self
            .dispatch_template(&new_info, receiver_type_id, &module_source, type_table)
            .or_else(|| written.clone());
        let same_block = template == written;
        let existing_is_blanket = existing_is_blanket && same_block;
        // The call's own impl args name its block's parameters; the enclosing
        // substitution names them only where the call has none of its own.
        let final_impl_ta = match existing_impl_ta {
            Some(args) if same_block => args,
            _ => type_args,
        };
        let final_method_ta = existing_method_ta.unwrap_or_default();
        let monomorph_info = Some(MonomorphInfo {
            generic_name: existing_generic_name.unwrap_or(old_func_name),
            impl_type_args: final_impl_ta,
            method_type_args: final_method_ta,
            is_blanket: existing_is_blanket,
        });
        let resolved_module = template
            .as_ref()
            .map_or(module_source, |template| template.home(type_table.defs()));
        *method_func = FunctionRef {
            module_source: resolved_module,
            name: new_func_name,
            template,
            monomorph_info,
            method_info: Some(new_info),
        };
    }

    /// Expand a `VariadicForOf` TIR node into concrete unrolled blocks.
    ///
    /// After type substitution resolves `TypePack` to a concrete tuple, this generates
    /// the same structure as the elaborator's `resolve_tuple_for_of`.
    fn expand_variadic_for_of(
        &self,
        stmt: &mut TirStmt,
        substitution: &TypeArgMap,
        type_table: &mut TypeTable,
        local_count: &mut u32,
        locals: &mut Vec<TirLocal>,
    ) -> TirStmt {
        let span = stmt.span;
        let TirStmtKind::VariadicForOf {
            iterable,
            binding_name,
            binding_local,
            is_mut,
            body,
            unique_id,
            by_ref,
            is_enumerate,
            walk,
            moves,
        } = &mut stmt.kind
        else {
            unreachable!()
        };
        let moves = *moves;
        let by_ref = *by_ref;
        let is_enumerate = *is_enumerate;
        let walk = *walk;

        // A mapped pack (`[..Case<T, P>]`) substitutes per element from the
        // source pack element `P_k`, not the mapped tuple element, so read its
        // index and mapped-ness off the pre-substitution type.
        let (iterable_pack, iterable_pack_mapped) = type_table
            .as_tuple_through_ref(iterable.type_id)
            .and_then(|(elems, _)| {
                elems.iter().find_map(|&e| match type_table.get(e) {
                    ResolvedType::TypePack {
                        id, mapped_elem, ..
                    } => Some((Some(*id), mapped_elem.is_some())),
                    _ => None,
                })
            })
            .unwrap_or((None, false));

        // Substitute types in the iterable to get the concrete tuple type
        self.substitute_types_in_expr(iterable, substitution, type_table, local_count, locals);

        // Get the concrete tuple elements. When iterating by reference the
        // iterable type is `&[concrete...]`; look through the wrapper.
        let iterable_type = iterable.type_id;
        let (elements, _) = type_table
            .as_tuple_through_ref(iterable_type)
            .unwrap_or_else(|| {
                panic!(
                    "VariadicForOf: expected concrete Tuple after substitution, got {:?}",
                    type_table.get(iterable_type)
                );
            });

        // The pack to override per element; fall back to a tuple-valued
        // substitution entry when the iterable carries none.
        let pack_index = iterable_pack.or_else(|| {
            substitution
                .iter()
                .find(|&(_, &tid)| tid == iterable_type || type_table.is_tuple(tid))
                .map(|(&param, _)| param)
        });

        // For a mapped pack the override values are the source elements `P_k`;
        // the mapped element `Case<V, P_k>` stays the binding type only.
        let mapped_source_elems: Option<Vec<TypeId>> = if iterable_pack_mapped {
            pack_index
                .and_then(|idx| self.pack_source_tuple(idx, substitution))
                .and_then(|t| type_table.as_tuple(t))
        } else {
            None
        };

        let uid = *unique_id;
        let temp_name = minted_name("tuple", uid);
        let binding_local_idx = *binding_local;
        let b_name = binding_name.clone();
        let b_mut = *is_mut;

        // `.enumerate()` binds `[i, v]`, so the index is the sub-binding
        // reading field 0 of the pair. A `t[i]` in the body folds against it
        // once the element position is known.
        let enumerate_index_local: Option<u32> = is_enumerate
            .then(|| {
                body.stmts.iter().find_map(|s| {
                    let TirStmtKind::Let {
                        local_index,
                        value: Some(value),
                        ..
                    } = &s.kind
                    else {
                        return None;
                    };
                    let TirExprKind::FieldAccess {
                        expr: inner,
                        field_index: 0,
                        ..
                    } = &value.kind
                    else {
                        return None;
                    };
                    matches!(&inner.kind, TirExprKind::Local { index, .. } if *index == binding_local_idx)
                        .then_some(*local_index)
                })
            })
            .flatten();

        // Allocate a dedicated temp local for the tuple (the original binding_local
        // will be reused per-iteration below with distinct types per element).
        //
        // The temp is private to this unroll and each of its fields is read by
        // exactly one iteration, so every element binding below moves its field
        // out (`LetStorage::Taken`) instead of deep-copying it.
        let temp_local_idx = *local_count;
        *local_count += 1;
        locals.push(TirLocal {
            name: temp_name.clone(),
            type_id: iterable_type,
            is_mut: false,
            span: Span::default(),
        });

        let destruct_count = Self::destructure_prefix_len(body, binding_local_idx);

        // A destructured `.enumerate()` binds the pair's fields, never the pair,
        // so they come from the index literal and the element directly — no pair,
        // and no value copy taken into it. `[i, _]` then reads nothing off the
        // temp, whose binding would deep-copy the whole tuple.
        let inline_enumerate_pair = is_enumerate && destruct_count > 0;
        let temp_read =
            !inline_enumerate_pair || Self::binds_element_field(&body.stmts[..destruct_count]);

        let mut outer_stmts = Vec::new();

        // let $tuple_N = iterable;
        if temp_read || !Self::is_pure_place(iterable) {
            outer_stmts.push(TirStmt::new(
                TirStmtKind::Let {
                    name: temp_name.clone(),
                    local_index: temp_local_idx,
                    is_mut: false,
                    type_id: iterable_type,
                    value: Some(TirExpr::clone(iterable)),
                    storage: LetStorage::Planned,
                },
                span,
            ));
        }

        // For each element, create: { let v = $tuple_N.i; body }
        for (i, &elem_type) in elements.iter().enumerate() {
            let mut iter_stmts = Vec::new();

            // Allocate a unique binding local per iteration (each element has a different type)
            let iter_binding = *local_count;
            *local_count += 1;

            let tuple_ref = TirExpr::new(
                TirExprKind::Local {
                    index: temp_local_idx,
                    name: temp_name.clone(),
                },
                iterable_type,
                span,
            );
            let field = field_access(
                tuple_ref,
                i as u32,
                i.to_string(),
                elem_type,
                span,
                type_table,
            );
            let field = if moves { field.moved() } else { field };
            // By reference (`for v of &[..T]`), the binding is `&T_k`: a
            // reference to a fresh copy of the field. Otherwise it is `T_k`.
            let (elem_bind_type, elem_bind_value) =
                type_table.tuple_element_binding(field, elem_type, by_ref, span);
            let index_literal = TirExpr::new(
                TirExprKind::IntLiteral {
                    value: i as u64,
                    repr: i.to_string(),
                },
                TypeTable::I32,
                span,
            );
            let bind_type = if is_enumerate {
                type_table.make_tuple(vec![TypeTable::I32, elem_bind_type])
            } else {
                elem_bind_type
            };
            locals.push(TirLocal {
                name: b_name.clone(),
                type_id: bind_type,
                is_mut: b_mut,
                span: Span::default(),
            });

            if !inline_enumerate_pair {
                let bind_value = if is_enumerate {
                    TirExpr::new(
                        TirExprKind::TupleLiteral {
                            elements: vec![index_literal.clone(), elem_bind_value.clone()],
                        },
                        bind_type,
                        span,
                    )
                } else {
                    elem_bind_value.clone()
                };
                iter_stmts.push(TirStmt::new(
                    TirStmtKind::Let {
                        name: b_name.clone(),
                        local_index: iter_binding,
                        is_mut: b_mut,
                        type_id: bind_type,
                        value: Some(bind_value),
                        storage: LetStorage::Taken,
                    },
                    span,
                ));
            }

            // Clone the body and substitute types with per-element substitution.
            // Override the TypePack → elem_type (instead of TypePack → tuple type)
            let mut elem_body = body.clone();
            if let Some(pack_idx) = pack_index {
                // The pack's own tuple, for types in the body that spell the
                // whole pack (`[..T]`) rather than the element the loop binds.
                let pack_tuple = self.pack_source_tuple(pack_idx, substitution);

                if destruct_count > 0 {
                    // Destructured zip patterns only arise from `for [a, b] of
                    // x.zip(y)`, whose iterable is a tuple *value*, never a
                    // reference — so `by_ref` and this branch are mutually
                    // exclusive. The branch rebuilds the destructure with
                    // non-reference field types, which would be wrong for a
                    // `&T_k` binding; assert the combination never reaches here.
                    // `.enumerate()` is exempt: its pair fields are read off
                    // `bind_type`, which already carries the `&`.
                    assert!(
                        !by_ref || is_enumerate,
                        "by-reference variadic for-of with a destructured zip binding is unsupported"
                    );
                    // For destructured zip patterns, substitute_type's Tuple splicing
                    // corrupts the pair type Tuple([TypePack, TypePack]) → Tuple([T0,T1,...,T0,T1,...]).
                    // Instead, generate fresh destructured Let stmts with correct field types
                    // from elem_type, and only substitute the remaining user body stmts.
                    //
                    // `.enumerate()`'s fields come from the synthesized pair.
                    let pair_fields = if is_enumerate {
                        type_table
                            .as_tuple(bind_type)
                            .unwrap_or_else(|| vec![TypeTable::I32, elem_type])
                    } else {
                        type_table.elem_types_or_self(elem_type)
                    };

                    // The body_pack_type is the individual field type (e.g., [i32, i32] → i32).
                    // For non-tuple field types this is just the field type itself.
                    //
                    // Under `.enumerate()` the binding is the mapped element,
                    // but the body's own pack positions still mean the source
                    // element — `[..Option<F>]` binds `Option<F_k>` and spells
                    // `F` as `F_k`.
                    let body_pack_type = if is_enumerate {
                        mapped_source_elems
                            .as_ref()
                            .and_then(|es| es.get(i).copied())
                            .unwrap_or(elem_type)
                    } else {
                        pair_fields[0]
                    };

                    // Replace the destructured stmts with fresh ones that have correct types.
                    let mut fresh_destruct_stmts = Vec::with_capacity(destruct_count);
                    let mut pinned: Vec<(u32, TypeId)> = Vec::new();
                    for (j, orig_stmt) in elem_body.stmts[..destruct_count].iter().enumerate() {
                        if let TirStmtKind::Let {
                            name,
                            local_index,
                            is_mut,
                            value: Some(orig_value),
                            ..
                        } = &orig_stmt.kind
                        {
                            // The field a sub-binding reads is its pattern
                            // position, which the template recorded; a wildcard
                            // makes it differ from its position in the list.
                            let field_index = match &orig_value.kind {
                                TirExprKind::FieldAccess { field_index, .. } => *field_index,
                                _ => j as u32,
                            };
                            let field_type = pair_fields
                                .get(field_index as usize)
                                .copied()
                                .unwrap_or(body_pack_type);
                            // The `locals` entry is left to
                            // `reconcile_unrolled_body_locals`: writing it here
                            // would let the last iteration's type clobber the
                            // slot the first one still holds.
                            let field_value = if inline_enumerate_pair {
                                if field_index == 0 {
                                    index_literal.clone()
                                } else {
                                    elem_bind_value.clone()
                                }
                            } else {
                                let binding_ref = TirExpr::new(
                                    TirExprKind::Local {
                                        index: binding_local_idx,
                                        name: b_name.clone(),
                                    },
                                    bind_type,
                                    span,
                                );
                                let name = field_index.to_string();
                                field_access(
                                    binding_ref,
                                    field_index,
                                    name,
                                    field_type,
                                    span,
                                    type_table,
                                )
                            };
                            pinned.push((*local_index, field_type));
                            fresh_destruct_stmts.push(TirStmt::new(
                                TirStmtKind::Let {
                                    name: name.clone(),
                                    local_index: *local_index,
                                    is_mut: *is_mut,
                                    type_id: field_type,
                                    value: Some(field_value),
                                    storage: LetStorage::Taken,
                                },
                                span,
                            ));
                        }
                    }

                    // Extract only the user body stmts (after destructuring)
                    let user_stmts: Vec<TirStmt> =
                        elem_body.stmts.drain(destruct_count..).collect();
                    let mut user_body = TirBlock::new(user_stmts, span);

                    // Decide this element's bindings before the body is
                    // substituted: a nested unroll over the same pack
                    // substitutes it again with *its* element, and a use of
                    // this binding would follow it.
                    for (local, ty) in &pinned {
                        self.pin_binding_types(&mut user_body, *local, *ty, type_table);
                    }

                    // Substitute user body with field type (not pair type)
                    let mut elem_substitution = substitution.clone();
                    elem_substitution.insert(pack_idx, body_pack_type);
                    elem_substitution.insert(pack_idx.walk_slot(walk), body_pack_type);
                    let displaced = pack_tuple.map(|t| self.bind_pack_splice(pack_idx, t));
                    self.substitute_types_in_block(
                        &mut user_body,
                        &elem_substitution,
                        type_table,
                        local_count,
                        locals,
                    );
                    if let Some(previous) = displaced {
                        self.restore_pack_splice(pack_idx, previous);
                    }

                    // Reassemble: fresh destructured stmts + substituted user body
                    elem_body.stmts = fresh_destruct_stmts;
                    elem_body.stmts.extend(user_body.stmts);
                } else {
                    let mut elem_substitution = substitution.clone();
                    let override_ty = mapped_source_elems
                        .as_ref()
                        .and_then(|es| es.get(i).copied())
                        .unwrap_or(elem_type);
                    elem_substitution.insert(pack_idx, override_ty);
                    elem_substitution.insert(pack_idx.walk_slot(walk), override_ty);
                    self.pin_binding_types(
                        &mut elem_body,
                        binding_local_idx,
                        bind_type,
                        type_table,
                    );
                    let displaced = pack_tuple.map(|t| self.bind_pack_splice(pack_idx, t));
                    self.substitute_types_in_block(
                        &mut elem_body,
                        &elem_substitution,
                        type_table,
                        local_count,
                        locals,
                    );
                    if let Some(previous) = displaced {
                        self.restore_pack_splice(pack_idx, previous);
                    }
                }
            } else {
                // Fallback: no TypePack index in the substitution. A
                // `VariadicForOf` is only built for a tuple that contains a
                // TypePack, so `pack_index` is `Some` whenever this node
                // exists; this arm is defensive. It rewrites the binding to
                // the bare `elem_type`, so a `&T_k` (by_ref) binding could not
                // be reconstructed here — assert the combination is unreachable.
                assert!(
                    !by_ref,
                    "by-reference variadic for-of reached the no-TypePack fallback"
                );
                // Substitute with original and rewrite manually
                self.substitute_types_in_block(
                    &mut elem_body,
                    substitution,
                    type_table,
                    local_count,
                    locals,
                );
                self.pin_binding_types(&mut elem_body, binding_local_idx, elem_type, type_table);
            }
            // Fold `t[i]` against this element's position before the body's
            // method calls are typed: the fold turns a tuple `Index` — which
            // has no lowering — into the element's field access.
            if let Some(index_local) = enumerate_index_local {
                EnumerateSubscriptRewriter {
                    index_local,
                    element: i as u32,
                    type_table,
                }
                .visit_block(&mut elem_body);
            }

            // Populate type_args on method-call nodes that have inferred generic params.
            // Inside variadic for-of, method calls like `seq.element(&v)` have empty type_args
            // because T was inferred from a TypePack at resolution time. Now that types are
            // concrete, fill in type_args so the monomorphizer can instantiate the generic method.
            self.infer_method_call_type_args(&mut elem_body, type_table, binding_local_idx);

            // Rewrite binding_local_idx → iter_binding in the body
            for s in &mut elem_body.stmts {
                Self::rewrite_local_index_in_stmt(s, binding_local_idx, iter_binding);
            }

            // Per iteration, after the index rewrite: every cloned iteration
            // substitutes against the same shared `locals` table.
            self.reconcile_unrolled_body_locals(&mut elem_body, local_count, locals);

            iter_stmts.extend(elem_body.stmts);

            let label = minted_name(&minted_what("tuple_iter", uid), i);
            outer_stmts.push(TirStmt::new(
                TirStmtKind::LabeledBlock {
                    label,
                    block: TirBlock::new(iter_stmts, span),
                },
                span,
            ));
        }

        let outer_label = minted_name("tuple_for_of", uid);
        TirStmt {
            source: stmt.source,
            ..TirStmt::new(
                TirStmtKind::LabeledBlock {
                    label: outer_label,
                    block: TirBlock::new(outer_stmts, span),
                },
                span,
            )
        }
    }

    /// Reconcile one unrolled iteration's locals against those already emitted,
    /// so heterogeneous elements never share a slot: the first iteration retypes
    /// the template's generic `let` to the concrete element type, later ones
    /// move to fresh locals. Retyping comes after reallocation, or a later
    /// element clobbers the type an earlier iteration still depends on.
    fn reconcile_unrolled_body_locals(
        &self,
        body: &mut TirBlock,
        local_count: &mut u32,
        locals: &mut Vec<TirLocal>,
    ) {
        // A single local can be collected more than once (an or-pattern binds
        // the same slot in each alternative); dedup so the first-seen /
        // collision bookkeeping below treats it once.
        let mut body_locals = locals_defined_in_block(body);
        body_locals.sort_unstable();
        body_locals.dedup();
        for body_local in body_locals {
            let concrete_type = local_type_in_block(body, body_local);
            if !self.claim_unrolled_local(body_local) {
                let new_idx = *local_count;
                *local_count += 1;
                let template = locals.get(body_local as usize);
                let body_local_type = concrete_type
                    .unwrap_or_else(|| template.map_or(TypeTable::UNIT, |l| l.type_id));
                let is_mut = template.is_some_and(|l| l.is_mut);
                locals.push(TirLocal::synth(new_idx, body_local_type, is_mut));
                for s in &mut body.stmts {
                    Self::rewrite_local_index_in_stmt(s, body_local, new_idx);
                }
            } else if let Some(ty) = concrete_type
                && let Some(slot) = locals.get_mut(body_local as usize)
            {
                slot.type_id = ty;
            }
        }
    }

    /// Whether a destructure template binds a field other than the
    /// `.enumerate()` index — i.e. whether the unroll reads the element at all.
    fn binds_element_field(destructure: &[TirStmt]) -> bool {
        destructure.iter().any(|s| {
            matches!(&s.kind, TirStmtKind::Let { value: Some(value), .. }
                if matches!(&value.kind, TirExprKind::FieldAccess { field_index, .. } if *field_index != 0))
        })
    }

    /// Whether evaluating `expr` is observable. Only a place rooted at a local
    /// qualifies, so dropping an unread iterable changes nothing.
    fn is_pure_place(expr: &TirExpr) -> bool {
        matches!(
            base_through(expr, |step| step == Step::Field || step.is_reference()).kind,
            TirExprKind::Local { .. }
        )
    }

    /// How many leading `let`s of an unroll body read a field of `binding` —
    /// the destructured sub-bindings a `for let [a, b] of …` pattern lowered to.
    fn destructure_prefix_len(body: &TirBlock, binding: u32) -> usize {
        body.stmts
            .iter()
            .take_while(|s| {
                if let TirStmtKind::Let {
                    value: Some(value), ..
                } = &s.kind
                    && let TirExprKind::FieldAccess { expr: inner, .. } = &value.kind
                    && let TirExprKind::Local { index, .. } = &inner.kind
                {
                    return *index == binding;
                }
                false
            })
            .count()
    }

    /// Unroll `[for let v of tuple { expr }]` into the tuple literal it denotes,
    /// once the pack is concrete (WEP 2026-03-14).
    ///
    /// The result is a labelled block holding the source tuple in a temp, so the
    /// iterable is evaluated once, and breaking with one element per source
    /// element — each itself a labelled block that binds the element and breaks
    /// with the body's value.
    fn expand_tuple_comprehension(
        &self,
        expr: &mut TirExpr,
        substitution: &TypeArgMap,
        type_table: &mut TypeTable,
        local_count: &mut u32,
        locals: &mut Vec<TirLocal>,
    ) {
        let span = expr.span;
        let result_type = expr.type_id;
        let TirExprKind::VariadicTupleComprehension {
            iterable,
            binding_name,
            binding_local,
            destructure,
            body,
            unique_id,
            is_enumerate,
            walk,
        } = &mut expr.kind
        else {
            unreachable!()
        };
        let is_enumerate = *is_enumerate;
        let walk = *walk;
        let uid = *unique_id;
        let binding_local_idx = *binding_local;
        let b_name = binding_name.clone();
        let template_destructure = destructure.clone();
        let template_body = body.clone();
        let inline_enumerate_pair = is_enumerate && !template_destructure.is_empty();
        let temp_read = !inline_enumerate_pair || Self::binds_element_field(&template_destructure);

        let (pack_index, pack_mapped) = type_table
            .as_tuple_through_ref(iterable.type_id)
            .and_then(|(elems, _)| {
                elems.iter().find_map(|&e| match type_table.get(e) {
                    ResolvedType::TypePack {
                        id, mapped_elem, ..
                    } => Some((Some(*id), mapped_elem.is_some())),
                    _ => None,
                })
            })
            .unwrap_or((None, false));

        let mut source = iterable.as_ref().clone();
        self.substitute_types_in_expr(&mut source, substitution, type_table, local_count, locals);
        let source_type = source.type_id;
        let (elements, _) = type_table
            .as_tuple_through_ref(source_type)
            .unwrap_or_else(|| {
                panic!(
                    "tuple comprehension: expected a concrete tuple after substitution, got {:?}",
                    type_table.get(source_type)
                )
            });

        // A mapped pack binds the mapped element, but the body's own pack
        // positions substitute from the source element `P_k`.
        let mapped_source_elems: Option<Vec<TypeId>> = if pack_mapped {
            pack_index
                .and_then(|idx| self.pack_source_tuple(idx, substitution))
                .and_then(|t| type_table.as_tuple(t))
        } else {
            None
        };
        let pack_tuple = pack_index.and_then(|idx| self.pack_source_tuple(idx, substitution));

        // Private to this unroll, one reader per field — so each element binding
        // moves its field out (`LetStorage::Taken`) rather than deep-copying it.
        let temp_name = minted_name("comp", uid);
        let temp_local = *local_count;
        *local_count += 1;
        locals.push(TirLocal {
            name: temp_name.clone(),
            type_id: source_type,
            is_mut: false,
            span: Span::default(),
        });

        let mut result_elements = Vec::with_capacity(elements.len());
        for (i, &elem_type) in elements.iter().enumerate() {
            let element_label = minted_name(&minted_what("comp", uid), i);
            let mut stmts = Vec::new();

            let source = TirExpr::new(
                TirExprKind::Local {
                    index: temp_local,
                    name: temp_name.clone(),
                },
                source_type,
                span,
            );
            let field = field_access(source, i as u32, i.to_string(), elem_type, span, type_table);
            let index_literal = TirExpr::new(
                TirExprKind::IntLiteral {
                    value: i as u64,
                    repr: i.to_string(),
                },
                TypeTable::I32,
                span,
            );
            let bind_type = if is_enumerate {
                type_table.make_tuple(vec![TypeTable::I32, elem_type])
            } else {
                elem_type
            };

            let iter_binding = *local_count;
            *local_count += 1;
            locals.push(TirLocal {
                name: b_name.clone(),
                type_id: bind_type,
                is_mut: false,
                span: Span::default(),
            });
            if !inline_enumerate_pair {
                let bind_value = if is_enumerate {
                    TirExpr::new(
                        TirExprKind::TupleLiteral {
                            elements: vec![index_literal.clone(), field.clone()],
                        },
                        bind_type,
                        span,
                    )
                } else {
                    field.clone()
                };
                stmts.push(TirStmt::new(
                    TirStmtKind::Let {
                        name: b_name.clone(),
                        local_index: iter_binding,
                        is_mut: false,
                        type_id: bind_type,
                        value: Some(bind_value),
                        storage: LetStorage::Taken,
                    },
                    span,
                ));
            }

            // The destructure reads off the concrete binding, so it is rebuilt
            // rather than substituted: splicing the pack through the pair type
            // would widen `[i32, ..T]` into the whole tuple.
            let pair_fields = type_table.elem_types_or_self(bind_type);
            // `index_local` is the sub-binding that reads field 0 — the
            // `.enumerate()` index — which a wildcard (`[_, v]`) leaves absent.
            let mut index_local: Option<u32> = None;
            let mut sub_locals: Vec<(u32, u32)> = Vec::new();
            let mut pinned: Vec<(u32, TypeId)> = Vec::new();
            for (j, template) in template_destructure.iter().enumerate() {
                let TirStmtKind::Let {
                    name,
                    local_index,
                    value: Some(value),
                    ..
                } = &template.kind
                else {
                    continue;
                };
                // The field a sub-binding reads is its pattern position, which
                // the template recorded; a wildcard makes it differ from this
                // statement's position in the destructure list.
                let field_index = match &value.kind {
                    TirExprKind::FieldAccess { field_index, .. } => *field_index,
                    _ => j as u32,
                };
                let field_type = pair_fields
                    .get(field_index as usize)
                    .copied()
                    .unwrap_or(elem_type);
                let sub_local = *local_count;
                *local_count += 1;
                locals.push(TirLocal {
                    name: name.clone(),
                    type_id: field_type,
                    is_mut: false,
                    span: Span::default(),
                });
                sub_locals.push((*local_index, sub_local));
                pinned.push((*local_index, field_type));
                if field_index == 0 {
                    index_local = Some(sub_local);
                }
                stmts.push(TirStmt::new(
                    TirStmtKind::Let {
                        name: name.clone(),
                        local_index: sub_local,
                        is_mut: false,
                        type_id: field_type,
                        value: Some(if inline_enumerate_pair {
                            if field_index == 0 {
                                index_literal.clone()
                            } else {
                                field.clone()
                            }
                        } else {
                            let binding = TirExpr::new(
                                TirExprKind::Local {
                                    index: iter_binding,
                                    name: b_name.clone(),
                                },
                                bind_type,
                                span,
                            );
                            let name = field_index.to_string();
                            field_access(binding, field_index, name, field_type, span, type_table)
                        }),
                        storage: LetStorage::Taken,
                    },
                    span,
                ));
            }

            let mut elem_body = TirBlock::new(
                vec![TirStmt::new(
                    TirStmtKind::Break {
                        label: Some(element_label.clone()),
                        value: Some(template_body.as_ref().clone()),
                    },
                    span,
                )],
                span,
            );
            if let Some(pack_idx) = pack_index {
                let mut elem_substitution = substitution.clone();
                let source_elem = mapped_source_elems
                    .as_ref()
                    .and_then(|es| es.get(i).copied())
                    .unwrap_or(elem_type);
                elem_substitution.insert(pack_idx, source_elem);
                elem_substitution.insert(pack_idx.walk_slot(walk), source_elem);
                // Decide this element's bindings before substituting, so a
                // nested unroll over the same pack cannot re-map a use of them.
                self.pin_binding_types(&mut elem_body, binding_local_idx, bind_type, type_table);
                for (local, ty) in &pinned {
                    self.pin_binding_types(&mut elem_body, *local, *ty, type_table);
                }
                let displaced = pack_tuple.map(|t| self.bind_pack_splice(pack_idx, t));
                self.substitute_types_in_block(
                    &mut elem_body,
                    &elem_substitution,
                    type_table,
                    local_count,
                    locals,
                );
                if let Some(previous) = displaced {
                    self.restore_pack_splice(pack_idx, previous);
                }
            }

            for s in &mut elem_body.stmts {
                Self::rewrite_local_index_in_stmt(s, binding_local_idx, iter_binding);
                for &(template_local, sub_local) in &sub_locals {
                    Self::rewrite_local_index_in_stmt(s, template_local, sub_local);
                }
            }
            if is_enumerate && let Some(index_local) = index_local {
                EnumerateSubscriptRewriter {
                    index_local,
                    element: i as u32,
                    type_table,
                }
                .visit_block(&mut elem_body);
            }
            self.infer_method_call_type_args(&mut elem_body, type_table, iter_binding);
            self.reconcile_unrolled_body_locals(&mut elem_body, local_count, locals);

            let element_result_type = Self::break_value_type(&elem_body).unwrap_or(elem_type);
            stmts.extend(elem_body.stmts);
            result_elements.push(TirExpr::new(
                TirExprKind::LabeledBlock {
                    label: element_label,
                    block: TirBlock::new(stmts, span),
                    result_type: element_result_type,
                },
                element_result_type,
                span,
            ));
        }

        let outer_label = minted_name(&minted_what("comp", uid), "result");
        let tuple = TirExpr::new(
            TirExprKind::TupleLiteral {
                elements: result_elements,
            },
            result_type,
            span,
        );
        let mut block_stmts = Vec::with_capacity(2);
        if temp_read || !Self::is_pure_place(&source) {
            block_stmts.push(TirStmt::new(
                TirStmtKind::Let {
                    name: temp_name,
                    local_index: temp_local,
                    is_mut: false,
                    type_id: source_type,
                    value: Some(source),
                    storage: LetStorage::Planned,
                },
                span,
            ));
        }
        block_stmts.push(TirStmt::new(
            TirStmtKind::Break {
                label: Some(outer_label.clone()),
                value: Some(tuple),
            },
            span,
        ));
        expr.rewrite(TirExpr::new(
            TirExprKind::LabeledBlock {
                label: outer_label,
                block: TirBlock::new(block_stmts, span),
                result_type,
            },
            result_type,
            span,
        ));
    }

    /// The whole tuple a pack stands for. An enclosing unroll pins
    /// `substitution[pack]` to the single element it walks, so a nested unroll
    /// over the same pack reads the splice binding — which holds the tuple for
    /// exactly that span — the same way a `[..T]` splice position does.
    fn pack_source_tuple(&self, pack: TypeParamId, substitution: &TypeArgMap) -> Option<TypeId> {
        self.pack_splice_bindings
            .borrow()
            .get(&pack)
            .copied()
            .or_else(|| substitution.get(&pack).copied())
    }

    /// The type of the value a single-`break` block yields.
    fn break_value_type(block: &TirBlock) -> Option<TypeId> {
        block.stmts.iter().find_map(|s| match &s.kind {
            TirStmtKind::Break {
                value: Some(value), ..
            } => Some(value.type_id),
            _ => None,
        })
    }

    /// After variadic for-of expansion, method calls that had inferred type params
    /// (empty `type_args`) need their `type_args` populated from the concrete argument types.
    /// e.g., `seq.element(&v)` where element<T: Serialize> — infer T from the arg type.
    /// Populate inferred method-level `type_args` on every method call in a
    /// (post variadic-for-of-expansion) block. Delegates to
    /// [`MethodTypeArgInferer`] so the traversal is exhaustive.
    fn infer_method_call_type_args(
        &self,
        block: &mut TirBlock,
        type_table: &TypeTable,
        binding_local: u32,
    ) {
        MethodTypeArgInferer {
            type_table,
            binding_local,
            templates: &self.functions.templates,
        }
        .visit_block(block);
    }

    /// Pin the uses of one unrolled binding to its concrete element type.
    ///
    /// A nested unroll over the same pack substitutes this body again with
    /// *its* element, and the substitution is type-directed — it cannot tell an
    /// enclosing binding's use from its own. Deciding the enclosing one first
    /// takes it out of reach.
    fn pin_binding_types(
        &self,
        block: &mut TirBlock,
        binding_local: u32,
        elem_type: TypeId,
        type_table: &mut TypeTable,
    ) {
        BindingTypePinner {
            binding_local,
            elem_type,
            type_table,
        }
        .visit_block(block);
    }

    fn rewrite_local_index_in_stmt(stmt: &mut TirStmt, old_idx: u32, new_idx: u32) {
        LocalIndexRewriter { old_idx, new_idx }.visit_stmt(stmt);
    }
}

/// Convert `==`/`!=`/`<`/`>`/`<=`/`>=` on Struct/Variant types to
/// `Eq::eq` / `Ord::cmp` method calls. Returns `None` for primitives.
fn try_lower_comparison(
    trait_env: &Arc<TraitEnv>,
    span: Span,
    op: TirBinaryOp,
    left: &TirExpr,
    right: &TirExpr,
    type_table: &mut TypeTable,
) -> Option<TirExprKind> {
    let operand_type = type_table.get(left.type_id);
    let (impl_type_args, type_module_source): (Vec<FqTypeName>, Option<ModuleSource>) =
        match operand_type {
            ResolvedType::Struct { .. } => (
                vec![],
                type_table.nominal_head(left.type_id).map(|(_, m)| m),
            ),
            // Tuple Eq/Ord are provided by variadic impls in core:prelude/tuple.wado
            // and already lowered to method calls by the elaborator.
            ResolvedType::Tuple(_) => return None,
            ResolvedType::Variant { def, type_args } => {
                // Must match the struct-name form
                // `method_instantiation_name_inner` writes into `MethodInfo`.
                let args: Vec<FqTypeName> = type_args
                    .iter()
                    .map(|&t| type_table.fq_type_name(t))
                    .collect();
                (args, Some(type_table.def_module(*def).clone()))
            }
            _ => return None,
        };
    let base_struct_name = type_table.fq_base_type_name(left.type_id);
    let eq_trait = type_table.compiler_trait_fq(CompilerItem::Eq);
    let ord_trait = type_table.compiler_trait_fq(CompilerItem::Ord);

    let make_ref = |e: &TirExpr, tt: &mut TypeTable| -> TirExpr {
        let ref_type = tt.intern(ResolvedType::Ref(e.type_id));
        TirExpr::new(
            TirExprKind::Unary {
                op: TirUnaryOp::Ref,
                expr: Box::new(e.clone()),
            },
            ref_type,
            span,
        )
    };

    let resolve_module = |info: &LocalMethodName, type_mod: Option<ModuleSource>| -> ModuleSource {
        // A generic impl's instance lives in the receiver's module, which
        // `try_lower_comparison` has already required the operand to have.
        trait_env
            .concrete_impl_module_of(info, type_mod.as_ref())
            .cloned()
            .or(type_mod)
            .unwrap_or_else(|| {
                panic!(
                    "comparison-lowering `resolve_module`: operand type \
                     for `{}` has no defining module — `try_lower_comparison` \
                     should have returned None before reaching this point",
                    info.to_mangled_name()
                )
            })
    };

    // `left.method(&right)` for the trait method `name` of `trait_fq`.
    let operator_call = |trait_fq, name: &str, tt: &mut TypeTable| -> TirExprKind {
        let receiver = make_ref(left, tt);
        let arg_ref = make_ref(right, tt);
        let method_info = LocalMethodName::new(base_struct_name, Some(trait_fq), name.to_string())
            .with_struct_type_args(&impl_type_args);
        let method_module = resolve_module(&method_info, type_module_source);
        let template =
            trait_call_template(trait_env, &method_info, left.type_id, &method_module, tt);
        TirExprKind::method_call(
            receiver,
            FunctionRef {
                module_source: method_module,
                name: method_info.to_mangled_name(),
                template,
                monomorph_info: None,
                method_info: Some(method_info),
            },
            vec![],
            vec![CallArg::new(arg_ref, false)],
        )
    };

    if matches!(op, TirBinaryOp::Eq | TirBinaryOp::NotEq) {
        let method_call = operator_call(eq_trait, "eq", type_table);
        if op == TirBinaryOp::NotEq {
            return Some(TirExprKind::Unary {
                op: TirUnaryOp::Not,
                expr: Box::new(TirExpr::new(method_call, TypeTable::BOOL, span)),
            });
        }
        return Some(method_call);
    }

    if matches!(
        op,
        TirBinaryOp::Lt | TirBinaryOp::Gt | TirBinaryOp::LtEq | TirBinaryOp::GtEq
    ) {
        let ordering_def = type_table
            .compiler_item_def(CompilerItem::Ordering)
            .expect("`Ordering` is a registered compiler item");
        let ordering_type_id = type_table.intern(ResolvedType::Enum { def: ordering_def });
        let cmp_call = TirExpr::new(
            operator_call(ord_trait, "cmp", type_table),
            ordering_type_id,
            span,
        );

        // Look up Ordering's `Less` / `Greater` cases through the
        // `CompilerItem` registry so a stdlib rename of either case
        // flows through this primitive-ord-dispatch path without touching
        // the literal-case mapping table.
        let items = type_table.compiler_items();
        let (_, _, less_n, less_i) = items.require_enum_case(CompilerItem::OrderingLess);
        let (_, _, greater_n, greater_i) = items.require_enum_case(CompilerItem::OrderingGreater);
        let less_n = less_n.to_string();
        let greater_n = greater_n.to_string();
        let (compare_op, case_name, case_index): (TirBinaryOp, String, u32) = match op {
            TirBinaryOp::Lt => (TirBinaryOp::Eq, less_n, less_i),
            TirBinaryOp::Gt => (TirBinaryOp::Eq, greater_n, greater_i),
            TirBinaryOp::LtEq => (TirBinaryOp::NotEq, greater_n, greater_i),
            TirBinaryOp::GtEq => (TirBinaryOp::NotEq, less_n, less_i),
            _ => unreachable!(),
        };

        let ordering_variant = TirExpr::new(
            TirExprKind::EnumConstruct {
                enum_type: ordering_type_id,
                case_name,
                case_index,
            },
            ordering_type_id,
            span,
        );

        return Some(TirExprKind::Binary {
            op: compare_op,
            left: Box::new(cmp_call),
            right: Box::new(ordering_variant),
        });
    }

    None
}

/// Strip one `&` from an operand of a trait method being rewritten to a
/// primitive binary op, which takes values rather than references.
///
/// `&expr` collapses to `expr`. A reference *value* — a `&T` parameter, a field
/// holding one — has no `&` node to drop, so it gets an explicit deref; leaving
/// it alone handed codegen a `(ref $type)` where the instruction wanted an i32.
fn unref_operand(operand: &TirExpr, type_table: &TypeTable) -> TirExpr {
    // `T = &i32` leaves the inner value a reference of its own, so every layer
    // is peeled.
    deref_to_layers(operand.clone(), 0, type_table)
}

/// Holds each template literal's holes as its concrete shape does, which reify
/// left to the instance where the shape was open. A `&` taken of a local
/// marks it address-taken in the scope that owns it: the function's, or a
/// closure's own.
struct HoleHolder<'a> {
    tt: &'a mut TypeTable,
    address_taken: &'a mut IndexSet<u32>,
}

impl TirMutVisitor for HoleHolder<'_> {
    fn visit_expr(&mut self, expr: &mut TirExpr) {
        if let TirExprKind::Closure {
            body,
            address_taken_locals,
            ..
        } = &mut expr.kind
        {
            HoleHolder {
                tt: self.tt,
                address_taken: address_taken_locals,
            }
            .visit_expr(body);
            return;
        }
        self.walk_expr(expr);
        let TirExprKind::StructLiteral { fields, .. } = &mut expr.kind else {
            return;
        };
        let Some(holes) = self
            .tt
            .template_shape_of_type(expr.type_id)
            .map(TemplateShape::hole_types)
        else {
            return;
        };
        for (field, hole_ty) in fields.iter_mut().zip(holes) {
            if let Some(taken) = hold_hole(field, hole_ty, self.tt) {
                self.address_taken.insert(taken);
            }
        }
    }
}

/// The instruction a monomorphized operator call lowers to, named by the
/// compiler item its trait is.
fn trait_method_to_unary_op(item: Option<CompilerItem>, method_name: &str) -> Option<TirUnaryOp> {
    match (item?, method_name) {
        (CompilerItem::Neg, "neg") => Some(TirUnaryOp::Neg),
        (CompilerItem::BitNot, "bitnot") => Some(TirUnaryOp::BitNot),
        _ => None,
    }
}

/// [`trait_method_to_unary_op`] for the binary operators.
fn trait_method_to_binary_op(item: Option<CompilerItem>, method_name: &str) -> Option<TirBinaryOp> {
    match (item?, method_name) {
        (CompilerItem::Add, "add") => Some(TirBinaryOp::Add),
        (CompilerItem::Sub, "sub") => Some(TirBinaryOp::Sub),
        (CompilerItem::Mul, "mul") => Some(TirBinaryOp::Mul),
        (CompilerItem::Div, "div") => Some(TirBinaryOp::Div),
        (CompilerItem::Rem, "rem") => Some(TirBinaryOp::Mod),
        (CompilerItem::BitAnd, "bitand") => Some(TirBinaryOp::BitAnd),
        (CompilerItem::BitOr, "bitor") => Some(TirBinaryOp::BitOr),
        (CompilerItem::BitXor, "bitxor") => Some(TirBinaryOp::BitXor),
        (CompilerItem::Shl, "shl") => Some(TirBinaryOp::Shl),
        (CompilerItem::Shr, "shr") => Some(TirBinaryOp::Shr),
        (CompilerItem::Eq, "eq") => Some(TirBinaryOp::Eq),
        _ => None,
    }
}

/// What the instance `key` of `generic` binds each of its type parameters to;
/// `None` where its impl arguments leave one open, as a call in a template
/// body may.
pub(super) fn instance_substitution(
    generic: &TirFunction,
    key: &InstantiationKey,
    type_table: &mut TypeTable,
) -> Option<TypeArgMap> {
    let mut substitution = TypeArgMap::default();

    // Read the shape off the declaration, never off `key`:
    // `InstantiationKey` leaves `method_info` out of its equality and hash,
    // so two keys differing only there share one entry.
    let receiver = generic.method_info.as_ref().map(|info| &info.receiver);
    let one_arg_per_param = receiver.is_some_and(Receiver::is_declared_type);
    let keyed_by_positions = one_arg_per_param || receiver.is_some_and(Receiver::is_function);
    // A declared or function target's key is its positions, read
    // structurally: a slot nested in one (`T` in `Pair<List<T>, i32>`) is
    // no key position. A block whose trait reference sets a slot is keyed
    // by every slot.
    if keyed_by_positions
        && !generic.impl_type_params.is_empty()
        && let Some(block) = generic.impl_origin
        && !type_table.impl_trait_sets_params(block)
    {
        substitution = type_table
            .solver()
            .impl_slots(type_table, None, block, &key.impl_type_args);
    }
    let non_pack_impl_params_count = generic
        .impl_type_params
        .iter()
        .filter(|p| !p.is_pack)
        .count();
    for param in &generic.impl_type_params {
        let id = param.id;
        if substitution.contains_key(&id) {
            continue;
        }
        if param.is_pack && !param.projected {
            let before = id.index as usize;
            let pack_type = if one_arg_per_param {
                key.impl_type_args
                    .get(before)
                    .copied()
                    .unwrap_or_else(|| type_table.make_tuple(vec![]))
            } else {
                let pack_args_count = key
                    .impl_type_args
                    .len()
                    .saturating_sub(non_pack_impl_params_count);
                let pack_args: Vec<TypeId> = key
                    .impl_type_args
                    .iter()
                    .skip(before)
                    .take(pack_args_count)
                    .copied()
                    .collect();
                type_table.make_tuple(pack_args)
            };
            substitution.insert(id, pack_type);
        } else if let Some(&arg) = key.impl_type_args.get(id.index as usize) {
            substitution.insert(id, arg);
        }
    }
    if (generic.impl_type_params.iter()).any(|param| !substitution.contains_key(&param.id)) {
        return None;
    }

    let own = generic.type_params.iter().map(|param| param.id);
    substitution.extend(own.zip(key.method_type_args.iter().copied()));
    Some(substitution)
}

/// The kind an instance of a generic function of `kind` takes. A default's
/// holder stays one, as its `of` and `index` hold for every instance; any
/// other kind instantiates as an ordinary function.
fn instance_kind(kind: &FunctionKind) -> FunctionKind {
    match kind {
        FunctionKind::DefaultHolder { .. } => kind.clone(),
        FunctionKind::Regular
        | FunctionKind::ValueCopy { .. }
        | FunctionKind::UncheckedTwin { .. }
        | FunctionKind::ContractReport
        | FunctionKind::TraitDefault { .. }
        | FunctionKind::FnCanonicalDispatch { .. } => FunctionKind::Regular,
    }
}
