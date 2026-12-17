//! Method lookup, operator resolution, and indexing trait dispatch.

use super::scope::{BinderInScope, ParamRef, ScopeParams, trait_params_from_impl};
use super::trait_env::ImplTargetKey;
use super::trait_query::{DerivedAt, SelfBinding, UnmetImplBound, UnmetKind, Unsettled};
use super::type_resolution::ParamSpace;
use std::borrow::Cow;
use std::rc::Rc;
use std::sync::Arc;

use crate::hashmap::{IndexMap, IndexSet};

use crate::ast::{self, BinaryOp, Expr, Type};
use crate::compiler_host::CompilerHost;
use crate::compiler_item::CompilerItem;
use crate::defs::DefId;
use crate::module_source::ModuleSource;
use crate::name::{
    ARRAY_TYPE_NAME, LocalMethodName, MethodName, SHARED_TYPE_NAME, TUPLE_TYPE_NAME,
    display_generic_name,
};
use crate::source_place::{self, Step, Write, reachable_subscripts};
use crate::tir::{
    EffectRows, FunctionRef, MonomorphInfo, ProjectionAnswer, ResolvedType, SlotProjections,
    StructDef, TraitRef, TypeArgMap, TypeId, TypeParamId, impl_args_in_slot_order,
    positional_substitution, slots_from_impl_args,
};
use crate::token::Span;
use crate::type_table::{Meet, TargetBinding, TypeTable};

use super::Elaborator;
use super::call::{
<<<<<<< HEAD
    CallSolve, DefaultTypeBinding, SettledAs, bind_nearer, slot_names, slot_type_bindings,
||||||| 41c77b62
    CallSolve, DefaultTypeBinding, SettledAs, bind_nearer, omits_a_default, slot_names,
    slot_type_bindings,
=======
    CallSolve, DefaultCallee, DefaultTypeBinding, DefaultsAt, OwnSlots, SettledAs, SettledFrame,
    impl_slot_bindings, slot_names, slot_type_bindings,
>>>>>>> origin/main
};
use super::infer::{infer_var_answers, unify};
use super::infer_hole::{BoundRows, DeclaredBound, Obligation};
use super::instantiate::Instantiated;
use super::operators::receiver_subscripts_of;
use super::reify::collect_compound_hoists;
use super::sig::{InstantiatedImplSig, MethodSig, Param, ReceivedSig};
use super::synth::{ArgClass, ArgSource, KeyedAccess, OpaqueReason};
use super::trait_env::{ImplHeader, ImplMethodHeader, TraitEnv, header_as_written};
use super::types::{
    ArithmeticTraitInfo, FromArrayInfo, FunctionContext, IndexingTraitInfo, KeyCandidate,
    MethodInfo, MethodOwner, TypeError, TypeLookup,
};
use super::tysys::TypeSystem;
use crate::elaborator::callee::CalleeRef;
use crate::elaborator::scope;
use crate::elaborator::scope::param_decl;
use crate::elaborator::solver_bridge::{Commitment, Ordered};
use crate::elaborator::types::{OverloadedCallForm, RequiredTrait, TraitLookup, TraitMethodMatch};
use crate::elaborator::tysys::{operator_compiler_item, operator_trait_method};
use crate::name::{FqTraitName, FqTypeName, RefKind, UNIT_TYPE_NAME};
use crate::resolve::Resolution;
use crate::synthesis::template::blanket_settled_slots;
use crate::unparse::binary_op_str;

/// Keep the `candidates`, each leaving a slot to the call, that `reaches`: two
/// such impls cover one function only where both bounds hold. Where none does
/// the call is an error either way, and the first reports the bound it misses.
pub(super) fn narrow_to_reaching<T>(candidates: &mut Vec<T>, reaches: impl Fn(&T) -> bool) {
    if candidates.iter().any(&reaches) {
        candidates.retain(reaches);
    } else {
        candidates.truncate(1);
    }
}

/// A function type with its row left out.
#[derive(PartialEq)]
struct FunctionShape {
    is_mut: bool,
    params: Vec<TypeId>,
    return_type: TypeId,
}

/// What the candidates of one selection agree on at one position.
enum Agreement {
    Same(TypeId),
    /// Function types differing only in their rows.
    RowOnly(FunctionShape),
    Differ,
}

/// The block a match leaving a slot to the call was read off.
fn slot_leaving_block(found: &TraitMethodMatch) -> DefId {
    found
        .method_info
        .impl_block
        .expect("a match leaving a slot to the call is read off its block")
}

/// Which of an impl block's bounds a call owes ([`Elaborator::defer_impl_bounds`]).
#[derive(Clone, Copy)]
enum OwedBounds {
    Open,
    All,
}

/// The values [`TypeSystem::is_replace_on_assign_place_type`] answers for, which
/// a refused `&mut` pattern binding names.
pub(super) const REPLACE_ON_ASSIGN_TYPE: &str =
    "a replace-on-assign type (primitive, enum, flags, fn, reference, extern handle)";

/// Lightweight reference to an impl block: its identity, resolving to the
/// block's digested [`ImplHeader`] via [`impl_header`]. Dispatch cannot reach
/// the impl AST at all.
struct ImplBlockRef(DefId);

/// Whether `header` is `impl<T: Bound> Trait for &T`: a reference to one of
/// its own type parameters.
fn is_blanket_ref_impl(header: &ImplHeader) -> bool {
    let (Type::Reference(inner) | Type::MutReference(inner)) = &header.ty else {
        return false;
    };
    matches!(inner.as_ref(), Type::Named(named)
        if header.type_params.iter().any(|tp| tp.name == named.name))
}

/// The header of the impl block `r` points at, borrowed from the caller's
/// `TraitEnv` handle so it outlives the `&mut self` calls a lookup makes.
fn impl_header<'a>(trait_env: &'a TraitEnv, r: &ImplBlockRef) -> &'a ImplHeader {
    &trait_env.impl_headers[&r.0]
}

/// Each impl parameter the receiver settles to one type, with that type.
pub(super) fn settled_impl_args(bindings: &[DefaultTypeBinding]) -> ParamSpace {
    bindings
        .iter()
        .filter_map(|binding| Some((binding.param.clone(), binding.settled.type_id()?)))
        .collect()
}

impl<H: CompilerHost> Elaborator<'_, H> {
    /// How `header`'s methods spell a `type_id` receiver in their names.
    pub(super) fn impl_receiver(&self, header: &ImplHeader, type_id: TypeId) -> FqTypeName {
        self.tysys.fq_receiver_of_impl(
            type_id,
            self.tysys
                .impl_is_concrete_instantiation(&header.ty, &header.type_params),
        )
    }

    /// Whether the impl block `def` is written at another instantiation than
    /// `receiver_args` settle; `false` while inference still owes one of them.
    pub(super) fn impl_at_other_instantiation(&self, def: DefId, receiver_args: &[TypeId]) -> bool {
        let open = {
            let table = self.tysys.type_table.borrow();
            receiver_args
                .iter()
                .any(|&arg| table.contains_infer_var(arg))
        };
        !open && !self.tysys.impl_reaches(def, Some(receiver_args))
    }

    /// Whether the block declaring `method`, if a block does, reaches a
    /// receiver with `receiver_args`.
    pub(super) fn declaration_reaches(&self, method: DefId, receiver_args: &[TypeId]) -> bool {
        self.tysys
            .signatures
            .method_sig(method)
            .and_then(|sig| sig.declaring_impl)
            .is_none_or(|block| !self.impl_at_other_instantiation(block, receiver_args))
    }
}

impl MethodInfo {
    /// The receiver's own method `sig`, its types as `received` settled them;
    /// the fields no signature carries start empty.
    pub(super) fn of_sig(sig: &MethodSig, received: ReceivedSig) -> Self {
        let ReceivedSig {
            sig: instantiated,
            own_slots,
        } = received;
        let first_value = sig.first_value_param().min(instantiated.param_types.len());
        Self {
            method_def: Some(sig.def),
            impl_block: None,
            return_type: instantiated.return_type,
            self_kind: sig.self_kind,
            param_types: instantiated.param_types[first_value..].to_vec(),
            param_is_mut: Param::is_mut_flags(&sig.params),
            param_defaults: Param::defaults(&sig.params),
            param_names: Param::names(&sig.params),
            owner: MethodOwner::Receiver,
            cm_name: sig.cm_name.clone(),
            is_ref_impl: false,
            method_type_param_ids: own_slots,
            method_own_params: sig.own_params.clone(),
            impl_module: None,
            from_concrete_impl: false,
            consumes_self: sig.self_kind == ast::SelfKind::Value,
            inherent: false,
            defaults_module: Some(sig.defaults_module.clone()),
            impl_type_bindings: Vec::new(),
            inferred_impl_slots: TypeArgMap::default(),
            impl_slot_args: Vec::new(),
            trait_args: Vec::new(),
        }
    }
}

/// Inputs for [`Elaborator::infer_method_type_args`].
///
/// Groups what the lookup already resolved about the method — its slots, in
/// both their signature and declaration forms, and its parameter and return
/// types — with the call-site context the solver needs.
pub(super) struct MethodInferenceInput<'a> {
    /// The method's own slots, as the lookup that produced `param_types`
    /// reported them ([`MethodInfo::method_type_param_ids`]). The answers
    /// come back in this order, which is the order the caller binds them in.
    pub slots: &'a [TypeId],
    /// The same slots as the declaration wrote them
    /// ([`MethodInfo::method_own_params`]), parallel to `slots`.
    pub own_params: &'a [ast::GenericParam],
    /// Method parameter types in their `TypeParam`-based (uninstantiated)
    /// form; parallel to `args` / `raw_args`.
    pub param_types: &'a [TypeId],
    /// Already-resolved argument expressions, in order.
    pub args: &'a [TypeId],
    /// Raw AST expressions for `args`, used to detect literal-number
    /// arguments that participate in deferred-literal unification.
    pub raw_args: &'a [Expr],
    /// Method declared return type in its `TypeParam`-based form; used for
    /// back-inference from `expected_return_type`.
    pub decl_return_type: TypeId,
    /// Expected return type at the call site (from a type annotation or
    /// surrounding call), used for back-inference.
    pub expected_return_type: Option<TypeId>,
    /// What `Self` is at the call: the selected impl's target, under the trait
    /// declaring the method when it is a trait method. The caller settles it,
    /// since only the dispatch knows whether a `&A` impl answered.
    pub self_binding: SelfBinding,
    /// Module declaring the method. See
    /// [`Elaborator::fill_defaulted_method_type_args`].
    pub declaring_module: Option<ModuleSource>,
    /// The matched `impl` block's parameters at the receiver's arguments
    /// ([`settled_impl_args`]), which a method bound may name: `R` in
    /// `fn go<T: Mix<R, Out = Q>, Q>` under `impl<R> Holder<R>`.
    pub impl_args: &'a [(ParamRef, TypeId)],
    /// The slots as `args` were resolved through them
    /// ([`Elaborator::resolve_args_through_slots`]), `None` where there are
    /// none. Inference solves these same variables, which an argument such as
    /// an unannotated closure was typed by.
    pub inst: Option<&'a Instantiated>,
    /// Call-site span, used to anchor a "cannot infer type parameter"
    /// diagnostic when inference leaves a method type parameter dangling.
    pub span: Span,
}

/// The positions an `impl` target writes, `None` for a target writing none.
/// Naming and matching both read it here, so neither pins a position the
/// other leaves free (WEP 2026-08-12).
pub(super) fn impl_target_args(impl_ty: &Type) -> Option<&[Type]> {
    match impl_ty.referent() {
        Type::Tuple(elems) => Some(elems),
        other => impl_target_written_args(other),
    }
}

/// [`impl_target_args`] minus the tuple target: a head's own arguments, or a
/// function type, which names no head, as its one position.
pub(super) fn impl_target_written_args(impl_ty: &Type) -> Option<&[Type]> {
    match impl_ty {
        Type::Function(_) => Some(std::slice::from_ref(impl_ty)),
        other => impl_target_head_args(other),
    }
}

/// The head's own argument list — `Cell<T>` and `ns::Cell<T>` alike.
/// [`impl_target_args`] minus the tuple target, which binds as a variadic
/// pack through its own path.
pub(super) fn impl_target_head_args(impl_ty: &Type) -> Option<&[Type]> {
    match impl_ty {
        Type::Generic(g) => Some(&g.args),
        Type::NamespacedGeneric(ns) => Some(&ns.args),
        _ => None,
    }
}

/// Where an `impl` block's parameters sit, as positions in the instance's type
/// arguments. One answer for every frame the block reaches, so no two of them
/// can number one parameter differently (WEP 2026-08-12).
pub(crate) struct ImplParamSlots {
    slots: IndexMap<String, u32>,
}

impl ImplParamSlots {
    /// A parameter the target writes outright sits at its position; one nested
    /// in an argument or projected takes a slot past them, filled by matching.
    pub(crate) fn of(target: &Type, params: &[ast::GenericParam]) -> Self {
        let args = impl_target_args(target).unwrap_or_default();
        let written = |param: &ast::GenericParam| {
            let at = args
                .iter()
                .position(|arg| target_arg_names(arg, &param.name))?;
            Some(at as u32)
        };
        let mut slots: IndexMap<String, u32> = params
            .iter()
            .filter(|param| param.fills_impl_slot())
            .filter_map(|param| Some((param.name.clone(), written(param)?)))
            .collect();
        // Every written slot is a position in `args`, so its length is past
        // them all, concrete arguments the target wrote included.
        let mut next = args.len() as u32;
        assert!(slots.values().all(|&slot| slot < next));
        for param in params.iter().filter(|param| param.fills_impl_slot()) {
            if slots.contains_key(&param.name) {
                continue;
            }
            slots.insert(param.name.clone(), next);
            next += 1;
        }
        Self { slots }
    }

    pub(crate) fn of_name(&self, param: &str) -> Option<u32> {
        self.slots.get(param).copied()
    }

    /// How many slots the parameters take, concrete positions between them
    /// included.
    pub(super) fn count(&self) -> u32 {
        self.slots.values().map(|&slot| slot + 1).max().unwrap_or(0)
    }

    /// The parameter filling `slot`; `None` for a position the target writes
    /// concretely.
    pub(super) fn name_of(&self, slot: u32) -> Option<&str> {
        self.slots
            .iter()
            .find_map(|(name, &at)| (at == slot).then_some(name.as_str()))
    }
}

/// Whether a target argument is the parameter `name`: written plainly, or
/// spread as a pack in a tuple target.
fn target_arg_names(arg: &Type, name: &str) -> bool {
    match arg {
        Type::Named(n) => n.name == name,
        Type::TypePackSpread(spread) => spread.name == name,
        _ => false,
    }
}

impl TypeSystem {
    /// What a reference type refers to, `None` for anything else.
    pub(crate) fn pointee_of(&self, id: TypeId) -> Option<TypeId> {
        self.type_table.borrow().ref_pointee(id)
    }

    /// Whether `id` is a newtype over a reference (`type H = &mut T`).
    pub(crate) fn wraps_reference(&self, id: TypeId) -> bool {
        let tt = self.type_table.borrow();
        matches!(tt.get(id), ResolvedType::Newtype { .. })
            && tt.ref_pointee(tt.representation_head(id)).is_some()
    }

    /// The reference a newtype over one wraps, or `id` itself.
    pub(crate) fn wrapped_ref_type(&self, id: TypeId) -> TypeId {
        if self.wraps_reference(id) {
            self.type_table.borrow().representation_head(id)
        } else {
            id
        }
    }

    /// `id` as a holder of a `&` to it sees it: a `&mut T` is a `&T`, since a
    /// `&` grants reading alone to everything reached through it. A newtype
    /// over a `&mut T` is one too, and reads as the `&T` it wraps.
    pub(crate) fn shared_view(&self, id: TypeId) -> TypeId {
        let inner = {
            let tt = self.type_table.borrow();
            match tt.get(tt.representation_head(id)) {
                ResolvedType::MutRef(inner) => *inner,
                _ => return id,
            }
        };
        self.type_table.borrow_mut().make_ref(inner)
    }

    /// `id` read through one reference, if it is one.
    pub(crate) fn through_ref(&self, id: TypeId) -> TypeId {
        self.pointee_of(id).unwrap_or(id)
    }

    /// What a receiver fills the positions [`impl_target_args`] reads, a
    /// reference read through to its pointee's (WEP 2026-08-12). A cell is
    /// not read through: a method of what it holds is called on the `&mut`
    /// it is stored as, so a cell receiver is one an impl for the cell
    /// answers. A block targeting a function type reads
    /// [`TypeTable::function_target_position`] instead.
    pub(crate) fn impl_position_args(&self, receiver: TypeId) -> Option<Vec<TypeId>> {
        let tt = self.type_table.borrow();
        let pointee = match tt.get(receiver) {
            ResolvedType::Ref(inner) | ResolvedType::MutRef(inner) => *inner,
            _ => receiver,
        };
        tt.nominal_type_args(tt.representation_head(pointee))
            .filter(|args| !args.is_empty())
    }

    /// Whether an implicit `&mut self` of a local receiver has to box
    /// it: a receiver whose reference is a box cell is handed a copy, and the
    /// callee's write reaches the local only through the box the address-taken
    /// mark promotes it to.
    pub(crate) fn mut_self_receiver_needs_box(&self, type_id: TypeId) -> bool {
        let table = self.type_table.borrow();
        !table.is_reference(type_id)
            && table.is_boxed_reference_target(table.representation_head(type_id))
    }

    /// Whether the impl block `def` reaches a receiver with these type arguments,
    /// the one reach decision every lookup reads; bringing none constrains none.
    pub(crate) fn impl_reaches(&self, def: DefId, receiver_args: Option<&[TypeId]>) -> bool {
        let Some(receiver_args) = receiver_args else {
            return true;
        };
        self.type_table
            .borrow_mut()
            .impl_binds_receiver(def, receiver_args)
    }

    /// Whether every head inside the impl target argument `arg` names a
    /// declaration, so it stands for one type rather than whatever the receiver
    /// supplies. A parameter of `type_params` bounded by a function type is
    /// that type, so it pins where the type does.
    pub(crate) fn arg_pins(&self, arg: &Type, type_params: &[ast::GenericParam]) -> bool {
        let nested_pin = |args: &[Type]| args.iter().all(|a| self.arg_pins(a, type_params));
        match arg {
            // A reference pins what it refers to; the kind is structural.
            Type::Reference(inner) | Type::MutReference(inner) => self.arg_pins(inner, type_params),
            // `[]` is the unit type and pins by itself.
            Type::Tuple(elems) => nested_pin(elems),
            // A function type is spelled by its whole shape, so a head in the
            // parameter list names as much as the return type does.
            Type::Function(ft) => {
                nested_pin(&ft.params) && self.arg_pins(&ft.return_type, type_params)
            }
            Type::Generic(g) => self.head_is_declared(arg) && nested_pin(&g.args),
            Type::NamespacedGeneric(ns) => self.head_is_declared(arg) && nested_pin(&ns.args),
            Type::Named(named) => {
                self.head_is_declared(arg)
                    || type_params
                        .iter()
                        .filter(|param| param.name == named.name)
                        .flat_map(|param| &param.bounds)
                        .find_map(|bound| bound.fn_signature.as_deref())
                        .is_some_and(|signature| {
                            nested_pin(&signature.params)
                                && self.arg_pins(&signature.return_type, type_params)
                        })
            }
            // A pack, an `_`, a parse error: nothing to name.
            Type::TypePackSpread(..) | Type::Infer(_) | Type::Error(_) => false,
        }
    }

    /// Whether this type's head reaches a declaration. A binder and a name that
    /// reaches nothing both answer `false` — neither is one type.
    fn head_is_declared(&self, ty: &Type) -> bool {
        self.resolutions.head_decl_if_walked(ty).is_some()
    }
}

impl<H: CompilerHost> Elaborator<'_, H> {
    /// Shared scan-and-map prologue behind `find_indexing_trait_impl`,
    /// `find_assoc_type_in_trait_impl`, and `find_arithmetic_trait_impl`: walk
    /// the trait impls on `target` whose name satisfies `trait_matches`
    /// (prefix for indexing / assoc, exact for arithmetic), align each
    /// candidate's slots against `concrete_type_args`, and return the first
    /// non-`None` `project`. Per-candidate filtering and projection live in
    /// `project` (which also receives the impl's declared type params);
    /// returning `None` skips the candidate.
    fn probe_trait_impls<R>(
        &mut self,
        target: &ImplTargetKey,
        concrete_type_args: &[TypeId],
        trait_: DefId,
        mut project: impl FnMut(&mut Self, &ImplBlockRef, &InstantiatedImplSig) -> Option<R>,
    ) -> Option<R> {
        let trait_env = Arc::clone(&self.tysys.trait_env);
        let impl_refs = self.tysys.collect_trait_impl_refs(target);
        for impl_ref in &impl_refs {
            if impl_header(&trait_env, impl_ref).trait_def() != Some(trait_)
                || !self
                    .tysys
                    .impl_reaches(impl_ref.0, Some(concrete_type_args))
            {
                continue;
            }
            let impl_sig = self
                .tysys
                .signatures
                .impl_sig(impl_ref.0)
                .instantiate(&self.tysys.type_table, concrete_type_args);
            if let Some(result) = project(self, impl_ref, &impl_sig) {
                return Some(result);
            }
        }
        None
    }

    /// [`Self::probe_trait_impls`] as a fold: every candidate's projection,
    /// in candidate order, instead of the first. Selection that is
    /// unique-or-error needs to see them all before it may pick one.
    fn collect_trait_impls<R>(
        &mut self,
        target: &ImplTargetKey,
        concrete_type_args: &[TypeId],
        trait_: DefId,
        mut project: impl FnMut(&mut Self, &ImplBlockRef, &InstantiatedImplSig) -> Option<R>,
    ) -> Vec<R> {
        let mut found = Vec::new();
        self.probe_trait_impls::<()>(target, concrete_type_args, trait_, |s, r, sig| {
            if let Some(projected) = project(s, r, sig) {
                found.push(projected);
            }
            None
        });
        found
    }

    /// Find the rhs parameter type for an operator trait on a struct type.
    /// Used to determine what type a literal rhs should be coerced to. `rhs`
    /// is the right operand's class, which selects among several `Add<Rhs>`
    /// impls before either operand has been given a type.
    ///
    /// A literal admits every numeric width, so leaving several admitted impls
    /// to the dispatch below would let the literal's *default* type pick the
    /// winner, and adding an impl would silently retarget an existing call
    /// (WEP 2026-07-31). `span` is the right operand's — the thing to annotate.
    pub(super) fn find_operator_rhs_type(
        &mut self,
        self_type_id: TypeId,
        op: &BinaryOp,
        rhs: Option<&ArgClass>,
        span: Span,
    ) -> Option<TypeId> {
        let (item, method_name) = operator_trait_method(op)?;
        let trait_ = self.tysys.compiler_trait_def(item)?;
        // A type parameter has no impl block to read the rhs off; its bounds
        // say it, as `T: Shl<u32>` does. The dispatch reports two bounds that
        // disagree, so the hint selects nothing.
        let is_param = matches!(
            self.tysys.type_table.borrow().get(self_type_id),
            ResolvedType::TypeParam { .. } | ResolvedType::PackElement { .. }
        );
        if is_param {
            return self.bound_declared_rhs_type(trait_, method_name, self_type_id);
        }
        if !self.tysys.has_struct_head(self_type_id) {
            return None;
        }
        let admitted = self.find_arithmetic_trait_impls(self_type_id, trait_, method_name, rhs);
        self.report_ambiguous_operator_rhs(&admitted, self_type_id, *op, span);
        let [trait_info] = admitted.as_slice() else {
            return None;
        };
        // Unwrap the &T reference wrapper if present (e.g., rhs: &Self → return Self)
        trait_info.rhs_type.map(|t| {
            let resolved = self.tysys.type_table.borrow().get(t).clone();
            match resolved {
                ResolvedType::Ref(inner) => inner,
                _ => t,
            }
        })
    }

    /// The right-hand type `trait_`'s declaration gives `method_name`, read off
    /// whichever bound names that trait — a hint for typing a literal, so it
    /// reports no ambiguity of its own; the dispatch already does.
    fn bound_declared_rhs_type(
        &mut self,
        trait_: DefId,
        method_name: &str,
        self_type_id: TypeId,
    ) -> Option<TypeId> {
        let bounds = self.carried_bounds(self_type_id);
        let (bound, declared) = bounds.iter().find_map(|bound| {
            let decl = self.trait_decl_of(bound)?;
            if decl != trait_ {
                return None;
            }
            let sig = &self.tysys.trait_sig_of(&decl)?.method(method_name)?.sig;
            let declared = sig.decl.param_types.get(sig.first_value_param()).copied()?;
            Some((bound, declared))
        })?;
        // The same slots the dispatch binds, so the hint and the call agree on
        // what the bound means.
        let written_self = bound.scope();
        let slots = self.bound_slots(bound, trait_, self_type_id, written_self);
        let substituted = self
            .tysys
            .type_table
            .borrow_mut()
            .substitute_type_params(declared, &slots);
        Some(self.tysys.type_table.borrow().peel_refs(substituted))
    }

    /// An operator whose receiver implements its trait at several right-hand
    /// types the right operand does not tell apart. `admitted` is what the
    /// selection scan already collected, so the report costs no second lookup.
    /// Silent below two candidates: no impl at all is the caller's "operator not
    /// applicable" error.
    pub(super) fn report_ambiguous_operator_rhs(
        &self,
        admitted: &[ArithmeticTraitInfo],
        base_type_id: TypeId,
        op: BinaryOp,
        span: Span,
    ) {
        if admitted.len() < 2 {
            return;
        }
        let tt = self.tysys.type_table.borrow();
        let candidates = admitted
            .iter()
            // The recorded name already carries the impl's own argument
            // (`Add<Feet>`), so render the head with the right-hand type: a
            // defaulted `Rhs = Self` impl then reads like a written one.
            .map(|info| match info.rhs_type {
                Some(t) => {
                    display_generic_name(info.trait_name.base_name(), &[tt.name(tt.peel_refs(t))])
                }
                None => info.trait_name.base_name().to_string(),
            })
            .collect();
        let type_name = tt.name(base_type_id);
        drop(tt);
        let _ = self.emit(TypeError::AmbiguousOperatorRhs {
            op: binary_op_str(op).to_string(),
            type_name,
            candidates,
            span,
        });
    }

    /// Find the self type for an operator trait, given the rhs type.
    /// Used to determine what type a literal lhs should be coerced to.
    /// For most operators, the self type is the same struct type as rhs.
    pub(super) fn find_operator_self_type(
        &mut self,
        rhs_type_id: TypeId,
        op: &BinaryOp,
    ) -> Option<TypeId> {
        if !self.tysys.has_struct_head(rhs_type_id) {
            return None;
        }
        let (item, method_name) = operator_trait_method(op)?;
        let trait_ = self.tysys.compiler_trait_def(item)?;
        // `1 + m` reads the impl on the right operand's type and gives the
        // literal that same type, so the impl must be the one whose right-hand
        // type is it — an `Add<Feet>` on `Meters` does not answer for `1 + m`.
        let rhs = ArgClass::Exact(rhs_type_id);
        self.find_arithmetic_trait_impl(rhs_type_id, trait_, method_name, Some(&rhs))?;
        Some(rhs_type_id)
    }
}

impl TypeSystem {
    /// The trait impl blocks written on `type_key`.
    fn collect_trait_impl_refs(&self, type_key: &ImplTargetKey) -> Vec<ImplBlockRef> {
        self.trait_env
            .impl_index
            .get(type_key)
            .into_iter()
            .flatten()
            .map(|&def| ImplBlockRef(def))
            .collect()
    }

    /// The trait declaration's own type parameters, under the names it wrote
    /// them, standing at the arguments this impl supplied.
    pub(super) fn trait_declared_bindings(
        &self,
        trait_decl: DefId,
        trait_args: &[TypeId],
    ) -> Vec<DefaultTypeBinding> {
        let Some(header) = self.trait_env.decl_header_of(&trait_decl) else {
            return Vec::new();
        };
        trait_params_from_impl(&header.type_params, trait_args)
            .into_iter()
            .filter_map(|supplied| {
                Some(DefaultTypeBinding {
                    param: ParamRef::of(trait_decl, &supplied.param.name),
                    settled: SettledAs::Type(*supplied.arg?),
                })
            })
            .collect()
    }

    /// Get the module source for an `ImplBlockRef`.
    fn impl_block_module_source(&self, r: &ImplBlockRef) -> ModuleSource {
        self.resolutions.defs().module(r.0).clone()
    }

    /// The declaration an operator dispatches through, as a compiler item
    /// names it.
    pub(super) fn operator_trait_decl(&self, op: &BinaryOp) -> Option<DefId> {
        self.compiler_trait_def(operator_compiler_item(op)?)
    }

    /// `Some(struct_type)` when `def` is a struct that derives `Default` from its
    /// field defaults. Blind to a written `impl Default`, so it is a fallback.
    pub(super) fn auto_derive_default_struct_type(
        &self,
        scope: &TypeLookup,
        def: DefId,
    ) -> Option<TypeId> {
        let info = scope.struct_fields_of(def)?;
        if !info.auto_derives_default() {
            return None;
        }
        Some(self.type_table.borrow().type_id_of_decl(info.defined_at))
    }
}

impl<H: CompilerHost> Elaborator<'_, H> {
    /// The module whose methods a receiver of type `ty` keys: its
    /// declaration's, `Array` and the tuple family included, a primitive's
    /// own, and where the walk stands for a type no module declares.
    pub(super) fn declaring_module_of(&self, ty: TypeId) -> ModuleSource {
        let Some(def) = self.type_decl_key(ty) else {
            return self.current_module_source.clone();
        };
        let defs = self.tysys.resolutions.defs();
        // A primitive's methods live apart from its declaration.
        match defs.primitive(def) {
            Some(primitive) => ModuleSource::of_primitive(primitive),
            None => defs.module(def).clone(),
        }
    }

    /// Look up method info based on receiver type and method name.
    /// Returns `MethodInfo` including return type and `self_kind`, or None if not found.
    pub(super) fn lookup_method_info(
        &mut self,
        receiver_type: TypeId,
        method_name: &str,
    ) -> Option<MethodInfo> {
        // First, get the base (non-reference) type for method lookup
        let base_type_id = self.tysys.get_base_type(receiver_type);
        self.lookup_method_info_uncached(base_type_id, method_name)
    }

    fn lookup_method_info_uncached(
        &mut self,
        base_type_id: TypeId,
        method_name: &str,
    ) -> Option<MethodInfo> {
        let base_type = self.tysys.type_table.borrow().get(base_type_id).clone();

        // Get the struct name, module source, and type args from the base type
        // For primitives, module_source is None to trigger "search all loaded modules" logic
        let (struct_name, struct_module_source, receiver_type_args, newtype_base) = match &base_type
        {
            // Generic instances like Box<i32> use the base name "Box" for method lookup.
            ResolvedType::Struct {
                def: StructDef::Decl(def),
                type_args,
            } if !type_args.is_empty() => {
                let table = self.tysys.type_table.borrow();
                (
                    table.decl_name(*def).to_string(),
                    Some(table.def_module(*def).clone()),
                    Some(type_args.clone()),
                    None,
                )
            }
            ResolvedType::Struct { .. } => {
                let (name, module_source) = self
                    .tysys
                    .type_table
                    .borrow()
                    .nominal_head(base_type_id)
                    .expect("a nominal type names a declaration");
                (name, Some(module_source), None, None)
            }
            ResolvedType::Resource { type_args, .. } => {
                let (name, module_source) = self
                    .tysys
                    .type_table
                    .borrow()
                    .nominal_head(base_type_id)
                    .expect("a resource names a declaration");
                let type_args = (!type_args.is_empty()).then(|| type_args.clone());
                (name, Some(module_source), type_args, None)
            }
            ResolvedType::Tuple(elems) => {
                if method_name == "len" {
                    return Some(MethodInfo::undeclared(TypeTable::I32));
                }
                if method_name == "zip" {
                    let rows: Vec<Vec<TypeId>> = elems
                        .iter()
                        .filter_map(|e| self.tysys.type_table.borrow().as_tuple(*e))
                        .collect();
                    // `zip` transposes rows of equal length; nothing else has
                    // the method. A pack fills one position here, so equal
                    // length still leaves the layouts free to differ.
                    if rows.is_empty()
                        || rows.len() != elems.len()
                        || rows.iter().any(|row| row.len() != rows[0].len())
                    {
                        return None;
                    }
                    // Rows sharing no layout have no transposed shape. The
                    // method exists, so the caller reaches the diagnostic
                    // naming the offending row.
                    let return_type = self
                        .tysys
                        .type_table
                        .borrow_mut()
                        .transposed_tuple(base_type_id)
                        .unwrap_or(TypeTable::ERROR);
                    return Some(MethodInfo::undeclared(return_type));
                }
                (TUPLE_TYPE_NAME.to_string(), None, Some(elems.clone()), None)
            }
            ResolvedType::Variant { def, type_args } => {
                let table = self.tysys.type_table.borrow();
                (
                    table.decl_name(*def).to_string(),
                    Some(table.def_module(*def).clone()),
                    if type_args.is_empty() {
                        None
                    } else {
                        Some(type_args.clone())
                    },
                    None,
                )
            }
            // Newtype: first try looking up methods on the newtype itself,
            // then fall back to the base type for method inheritance
            ResolvedType::Newtype {
                base_type,
                type_args: newtype_args,
                ..
            } => {
                let (name, module_source) = &self
                    .tysys
                    .type_table
                    .borrow()
                    .nominal_head(base_type_id)
                    .expect("a newtype names a declaration");
                // Not the base's: a base may re-shape them, and the `impl`
                // header names the newtype.
                let own_type_args = (!newtype_args.is_empty()).then(|| newtype_args.clone());
                let head = name.clone();
                (
                    head,
                    Some(module_source.clone()),
                    own_type_args,
                    Some(*base_type),
                )
            }
            // Flags: first try looking up methods on the flags type itself,
            // then fall back to u32 for method inheritance
            ResolvedType::Flags { .. } => (
                self.tysys
                    .type_table
                    .borrow()
                    .nominal_head(base_type_id)
                    .expect("a flags type names a declaration")
                    .0,
                Some(
                    self.tysys
                        .type_table
                        .borrow()
                        .nominal_head(base_type_id)
                        .expect("a flags type names a declaration")
                        .1,
                ),
                None,
                Some(TypeTable::U32),
            ),
            // Primitive types - search for impl blocks in loaded modules
            // (e.g., impl i32 { fn to_string(&self) -> String { ... } })
            ResolvedType::Primitive(prim) => {
                // Use None to trigger "search all loaded modules" logic
                (prim.as_str().to_string(), None, None, None)
            }
            // Raw GC array `Array<T>` — methods live in `impl Array<T>`
            // (core:prelude/array.wado), keyed by the base name "Array".
            // `None` module triggers "search all loaded modules".
            ResolvedType::BuiltinArray(elem) => {
                (ARRAY_TYPE_NAME.to_string(), None, Some(vec![*elem]), None)
            }
            ResolvedType::Shared(held) => {
                (SHARED_TYPE_NAME.to_string(), None, Some(vec![*held]), None)
            }
            // Unit type () - search for impl blocks in loaded modules
            ResolvedType::Unit => (UNIT_TYPE_NAME.to_string(), None, None, None),
            // An enum: the declaration is the whole receiver, so its head names
            // the impl blocks to search.
            ResolvedType::Enum { .. } => {
                let (name, module_source) = self
                    .tysys
                    .type_table
                    .borrow()
                    .nominal_head(base_type_id)
                    .expect("an enum names a declaration");
                (name, Some(module_source), None, None)
            }
            _ => return None,
        };

        // Coherence lets any same-package module host an `impl <struct_name>`.
        if struct_module_source.is_some() {
            let entries: Vec<DefId> = self
                .tysys
                .trait_env
                .inherent_impl_keys(&self.impl_target_of(base_type_id));
            // The receiver's own declaration, which is what an impl header
            // targeting it must name.
            let receiver_decl = self.tysys.type_table.borrow().nominal_def(base_type_id);
            for entry in &entries {
                let impl_ref = ImplBlockRef(*entry);
                let trait_env = Arc::clone(&self.tysys.trait_env);
                let header = impl_header(&trait_env, &impl_ref);
                // The header names its target at a site of its own, answered
                // in the impl's module — so "does this impl target the
                // receiver" is one comparison of declarations rather than a
                // spelling match plus a second lookup asking that module what
                // the spelling means there.
                let header_decl = self.tysys.resolutions.head_decl(&header.ty);
                let targets_receiver = match (header_decl, receiver_decl) {
                    (Some(header), Some(receiver)) => header == receiver,
                    // A target that names no declaration — a tuple, a function
                    // type — has only its spelling to be compared by.
                    _ => self.get_type_name(&header.ty) == struct_name,
                };
                if !targets_receiver {
                    continue;
                }
                if !self.impl_block_applies(*entry, base_type_id, receiver_type_args.as_deref()) {
                    continue;
                }
                if let Some(info) = self.tysys.inherent_method_info(
                    &impl_ref,
                    method_name,
                    receiver_type_args.as_deref(),
                ) {
                    return Some(info);
                }
            }
        }

        if struct_module_source.is_none() {
            let entries: Vec<DefId> = self
                .tysys
                .trait_env
                .inherent_impl_keys(&self.impl_target_of(base_type_id));
            for entry in &entries {
                let impl_ref = ImplBlockRef(*entry);
                let trait_env = Arc::clone(&self.tysys.trait_env);
                let header = impl_header(&trait_env, &impl_ref);
                if self.get_type_name(&header.ty) != struct_name
                    || !self.impl_block_applies(*entry, base_type_id, receiver_type_args.as_deref())
                {
                    continue;
                }
                if let Some(info) = self.tysys.inherent_method_info(
                    &impl_ref,
                    method_name,
                    receiver_type_args.as_deref(),
                ) {
                    return Some(info);
                }
            }
        }

        // Instance methods declared on a resource. A resource receiver's
        // `ResolvedType::Resource` always carries the
        // resource's defining `module_source` (resolved through imports,
        // re-export chains included), so the method is found in that module
        // directly — no global scan. `None`-module receivers (primitives,
        // `Array`, `()`, tuples) are never resources, so nothing falls through
        // to a scan (issue #1416).
        let receiver_decl = self.tysys.type_table.borrow().nominal_def(base_type_id);
        if let Some(def) = receiver_decl
            && let Some(info) = self.tysys.find_resource_method_info(
                def,
                method_name,
                receiver_type_args.as_deref(),
            )
        {
            return Some(info);
        }

        // For newtypes: if method not found on the newtype itself, try the base type
        // This enables method inheritance: Location (newtype of Point) can use Point's methods
        if let Some(base_type_id) = newtype_base {
            if let Some(mut method_info) = self.lookup_method_info(base_type_id, method_name) {
                // Mark that this method was inherited from the base type
                // This enables proper type checking (e.g., Point::add expects &Point,
                // but when called on Location, it should expect &Location)
                // Only set if not already set (for chained newtypes like C -> B -> A -> Point,
                // we want to keep the innermost base type where the method is defined)
                if method_info.owner == MethodOwner::Receiver {
                    let referent = self.tysys.get_base_type(base_type_id);
                    method_info.owner = if referent == base_type_id {
                        MethodOwner::InheritedFrom(base_type_id)
                    } else {
                        MethodOwner::Referent(referent)
                    };
                }
                return Some(method_info);
            }
            return None;
        }

        None
    }

    /// Whether an `impl` block accepts a receiver with these type arguments —
    /// its target's concrete positions must match, and its type parameters'
    /// bounds must hold.
    pub(super) fn impl_block_applies(
        &self,
        def: DefId,
        receiver: TypeId,
        receiver_type_args: Option<&[TypeId]>,
    ) -> bool {
        self.tysys.impl_reaches(def, receiver_type_args)
            && self.tysys.check_impl_block_bounds(
                &self.annotate_ctx,
                def,
                Some(receiver),
                receiver_type_args,
                Unsettled::MayHold,
            )
    }

    /// Require the bounds impl `def`, selected for `receiver`, places on its
    /// arguments where they name a variable: the selection asked those in
    /// three values, and one it could not answer yet holds or fails once
    /// settled.
    pub(super) fn require_selected_impl_bounds(
        &mut self,
        def: DefId,
        receiver: TypeId,
        span: Span,
    ) {
        // As the block reads them, which for a newtype is at its base where
        // the block is the base's.
        if let Some(type_args) = self
            .tysys
            .receiver_args_at_impl(Some(receiver), &[], Some(def))
        {
            self.require_impl_bounds_at(def, &type_args, span);
        }
    }

    /// [`Self::require_selected_impl_bounds`] at `type_args`, block `def`'s
    /// arguments as it reads them.
    ///
    /// Each bound is owed where any argument names a variable, the answered
    /// ones included: the selection asked in three values wherever one did.
    pub(super) fn require_impl_bounds_at(&mut self, def: DefId, type_args: &[TypeId], span: Span) {
        let binding = {
            let tt = self.tysys.type_table.borrow();
            let names_var = |ty: TypeId| !tt.infer_vars_in(ty).is_empty();
            if !type_args.iter().any(|&arg| names_var(arg)) {
                return;
            }
            tt.open_impl_target_binding(&tt.impl_target_positions(def), type_args, &names_var)
        };
        if let Some(binding) = binding {
            let binding = self.tysys.type_table.borrow_mut().settle_runs(binding);
            self.defer_impl_bounds(def, &binding.slots, &binding.slots, span, OwedBounds::All);
        }
    }

    /// Whether impl block `def` offers `method_name` to a call: an inherent
    /// block declaring it, or a trait block whose trait declares it and is in
    /// scope, as the lookup order has it. A trait-qualified call is offered
    /// only blocks of `required`'s trait.
    pub(super) fn impl_offers_method(
        &self,
        def: DefId,
        method_name: &str,
        required: Option<&RequiredTrait>,
    ) -> bool {
        let header = impl_header(&self.tysys.trait_env, &ImplBlockRef(def));
        let declares = |methods: &[ImplMethodHeader]| methods.iter().any(|m| m.name == method_name);
        let Some(trait_) = header.trait_def() else {
            return required.is_none() && declares(&header.methods);
        };
        if required.is_some_and(|r| r.decl != Resolution::Def(trait_)) {
            return false;
        }
        (declares(&header.methods)
            || self
                .tysys
                .trait_env
                .decl_header_of(&trait_)
                .is_some_and(|decl| declares(&decl.methods)))
            && self
                .tysys
                .resolutions
                .decl_in_scope(self.frame_module(), trait_)
    }

    /// Report the bound that keeps the impls `offers` picks from answering
    /// `receiver`: the first that reaches it but whose bound its arguments
    /// miss. Whether one was reported; the caller says the impl is absent
    /// where none was.
    ///
    /// Each link of the receiver's newtype chain is searched in turn, behind
    /// any reference, at the arguments that link spells, as dispatch reaches
    /// a newtype's base and a reference's pointee. Behind a reference only the
    /// blocks for that reference's kind are searched: dispatch reaches no
    /// `&X` block from a `&mut X`.
    pub(super) fn report_unmet_impl_bound(
        &mut self,
        receiver: TypeId,
        span: Span,
        offers: impl Fn(&Self, DefId) -> bool,
    ) -> bool {
        let trait_env = Arc::clone(&self.tysys.trait_env);
        let (ref_kind, mut link) = {
            let table = self.tysys.type_table.borrow();
            (
                RefKind::from_resolved(table.get(receiver)),
                table.peel_refs(receiver),
            )
        };
        loop {
            if self.tysys.has_struct_head(link) {
                let target = self.impl_target_of(link);
                let (args, decl) = {
                    let table = self.tysys.type_table.borrow();
                    (
                        table.nominal_type_args(link).unwrap_or_default(),
                        table.nominal_def(link),
                    )
                };
                let on_ref = ref_kind.into_iter().flat_map(|kind| {
                    trait_env
                        .all_impl_keys(&ImplTargetKey::Ref(kind))
                        .into_iter()
                        .filter(|&def| self.tysys.type_table.borrow().impl_target_decl(def) == decl)
                });
                let unmet = trait_env
                    .all_impl_keys(&target)
                    .into_iter()
                    .chain(on_ref)
                    .find_map(|def| {
                        if !offers(self, def) || !self.tysys.impl_reaches(def, Some(&args)) {
                            return None;
                        }
                        self.tysys.unmet_impl_bound(
                            &self.annotate_ctx,
                            def,
                            Some(receiver),
                            Some(&args),
                            Unsettled::MayHold,
                        )
                    });
                if let Some(unmet) = unmet {
                    return self.report_unmet(unmet, span);
                }
            }
            let ResolvedType::Newtype { base_type, .. } =
                self.tysys.type_table.borrow().get(link).clone()
            else {
                return false;
            };
            link = base_type;
        }
    }

    /// Report `unmet` through the bound enforcement. Whether it reported one.
    pub(super) fn report_unmet(&mut self, unmet: UnmetImplBound, span: Span) -> bool {
        let UnmetImplBound {
            param,
            type_arg,
            missing,
        } = unmet;
        match missing {
            UnmetKind::Trait(trait_) => !self.enforce_single_bound_args(
                type_arg,
                trait_.base_name(),
                Some(&trait_),
                &param,
                span,
            ),
            UnmetKind::Affine => {
                let type_name = self.tysys.type_id_to_string(type_arg);
                let _ = self.emit(TypeError::AffineArgument {
                    type_name,
                    param_name: param,
                    span,
                });
                true
            }
        }
    }

    /// [`Self::report_unmet_impl_bound`] over `ty`'s impls of the prelude
    /// traits `items`, those taking `trait_arg` where one is given: an
    /// operator's right operand, a subscript's key.
    pub(super) fn report_unmet_trait_impl_bound(
        &mut self,
        ty: TypeId,
        items: &[CompilerItem],
        trait_arg: Option<TypeId>,
        span: Span,
    ) -> bool {
        let traits: Vec<DefId> = items
            .iter()
            .filter_map(|&item| self.tysys.compiler_trait_def(item))
            .collect();
        self.report_unmet_impl_bound(ty, span, |s, def| {
            s.tysys
                .signatures
                .impl_trait(def)
                .is_some_and(|t| traits.contains(&t))
                && trait_arg.is_none_or(|arg| {
                    // A trait taking no parameter (`Ord`) takes `Self` there.
                    if s.tysys.signatures.impl_sig(def).trait_type_args.is_empty() {
                        arg == ty
                    } else {
                        s.impl_takes_key(def, arg)
                    }
                })
        })
    }

    /// Whether a call of `method_name` on `receiver` may wait for the
    /// variables a pending call is to answer in its arguments, as Rust's
    /// method probe lets it. The one impl that may answer the method answers
    /// what its target writes for them now, and its bounds on them are checked
    /// once they are answered. Where several may, or none, the literals behind
    /// them settle first, as Rust's fall back before it picks one. A trait
    /// impl is the one the order selects; `required` is the trait a subscript
    /// reaches the method through, which no inherent method answers.
    pub(super) fn receiver_waits(
        &mut self,
        receiver: TypeId,
        method_name: &str,
        span: Span,
        required: Option<&RequiredTrait>,
    ) -> bool {
        let base = self.tysys.get_base_type(receiver);
        // No head to look the method up on.
        if self.tysys.type_table.borrow().is_infer_var(base) {
            return false;
        }
        if !self.names_pending_var(base) {
            return true;
        }
        let inherent = if required.is_none() {
            self.open_inherent_candidates(base, method_name)
        } else {
            Vec::new()
        };
        let (def, binding) = match <[_; 1]>::try_from(inherent) {
            Ok([only]) => only,
            Err(inherent) if !inherent.is_empty() => return false,
            Err(_) => {
                let target = self.impl_target_of(base);
                let Some(Ordered::One(chosen)) =
                    self.order_for_call(&target, Some(base), method_name, required)
                else {
                    return false;
                };
                // A derived impl meets every instance of its declaration, and
                // the match built for it owes its bound.
                let Some(def) = chosen else {
                    return true;
                };
                // Only an impl keyed by the receiver's head writes what its
                // target binds there; past a blanket the literals settle first.
                let Some(binding) = self.open_target_binding(base, def) else {
                    return false;
                };
                (def, binding)
            }
        };
        for (&var, &answer) in &binding.answers {
            self.equate(var, answer);
        }
        self.defer_impl_bounds(def, &binding.slots, &binding.slots, span, OwedBounds::Open);
        true
    }

    /// Whether impl block `def` implements its trait at a first argument
    /// `key` may take: `impl IndexValue<i32> for …` for an `i32` subscript.
    pub(super) fn impl_takes_key(&self, def: DefId, key: TypeId) -> bool {
        let written = self
            .tysys
            .signatures
            .impl_sig(def)
            .trait_type_args
            .first()
            .copied();
        let tt = self.tysys.type_table.borrow();
        written.is_some_and(|written| tt.binds_type_params(&[written], &[key]))
    }

    /// Check that `receiver` derives the trait declaring `method_name` once
    /// its variables are answered.
    fn defer_derived_bound(&mut self, method_name: &str, receiver: TypeId, span: Span) {
        let (item, ..) = self
            .tysys
            .auto_derive_by_method(method_name)
            .expect("a derived match names its trait");
        let decl = self
            .tysys
            .compiler_trait_def(item)
            .expect("a compiler trait item names a declaration");
        let bound = DeclaredBound {
            trait_: self
                .tysys
                .compiler_trait(item)
                .expect("its declaration exists"),
            written: self.tysys.resolutions.defs().name(decl).to_string(),
            each_element: false,
        };
        let witness = self.mint_infer_var();
        self.equate(witness, receiver);
        self.attach_infer_var_bounds(witness, "Self".to_string(), vec![bound], span);
    }

    /// Impl `def`'s parameters at what `slots` settles them to.
    fn impl_param_space(&self, def: DefId, slots: &TypeArgMap) -> ParamSpace {
        let trait_env = Arc::clone(&self.tysys.trait_env);
        let header = impl_header(&trait_env, &ImplBlockRef(def));
        let names = ImplParamSlots::of(&header.ty, &header.type_params);
        slots
            .iter()
            .filter_map(|(slot, &arg)| {
                assert_eq!(slot.owner, def, "an impl's target binds its own parameters");
                let name = names.name_of(slot.index)?;
                Some((ParamRef::of(def, name), self.apply_infer_holes(arg)))
            })
            .collect()
    }

    /// Settle the slots of impl `def` a candidate leaves to its call, `open`,
    /// where a bound on a slot the receiver `given` reads one and has one impl
    /// to read it from. A candidate is ranked and selected at the trait
    /// arguments it can only mean.
    fn settle_open_slots_by_sole_impl(
        &mut self,
        def: DefId,
        given: &TypeArgMap,
        open: &TypeArgMap,
    ) {
        if open.is_empty() {
            return;
        }
        let trait_env = Arc::clone(&self.tysys.trait_env);
        let header = impl_header(&trait_env, &ImplBlockRef(def));
        let mut space = given.clone();
        space.extend(open);
        let impl_args = self.impl_param_space(def, &space);
        for (param, arg) in &self.impl_param_space(def, given) {
            let Some(declared) = header.type_params.iter().find(|p| p.name == param.name) else {
                continue;
            };
            let bounds = self.declared_bounds(
                declared,
                None,
                &impl_args,
                BoundRows::All(&EffectRows::default()),
            );
            for bound in &bounds {
                self.settle_bound_args_by_sole_impl(*arg, bound);
            }
        }
    }

    /// The bounds impl `def` places on `slots`, read where `space` binds its
    /// parameters, owed by the call at `span`:
    /// the `Open` ones awaiting their answer, or `All` where selecting the
    /// block checked none, as for a slot only its trait arguments determine.
    /// `All` owes the kind as well: an unmarked parameter refuses an affine
    /// argument.
    fn defer_impl_bounds(
        &mut self,
        def: DefId,
        space: &TypeArgMap,
        slots: &TypeArgMap,
        span: Span,
        owed: OwedBounds,
    ) {
        let trait_env = Arc::clone(&self.tysys.trait_env);
        let header = impl_header(&trait_env, &ImplBlockRef(def));
        let impl_args = self.impl_param_space(def, space);
        // A bound reading a parameter `space` does not bind is owed where the
        // call mints that parameter's variable (`settle_trait_arg_slots`).
        let unbound: Vec<FqTypeName> = header
            .type_params
            .iter()
            .map(|p| ParamRef::of(def, &p.name))
            .filter(|p| !impl_args.iter().any(|(bound, _)| bound == p))
            .map(|p| p.binder(&self.tysys.resolutions))
            .collect();
        let reads_unbound =
            |bound: &DeclaredBound| {
                bound.trait_.args().iter().any(|arg| {
                    arg.mentions(&|head| unbound.iter().any(|binder| binder.head() == head))
                })
            };
        for (bound, arg) in &self.impl_param_space(def, slots) {
            let Some(param) = header.type_params.iter().find(|p| p.name == bound.name) else {
                continue;
            };
            if matches!(owed, OwedBounds::All)
                && !param.is_affine
                && self
                    .tysys
                    .is_affine(*arg, &self.annotate_ctx.trait_ctx.affine_params())
            {
                self.report_unmet(
                    UnmetImplBound {
                        param: param.name.clone(),
                        type_arg: *arg,
                        missing: UnmetKind::Affine,
                    },
                    span,
                );
            }
            let mut bounds = self.declared_bounds(
                param,
                None,
                &impl_args,
                BoundRows::All(&EffectRows::default()),
            );
            bounds.retain(|bound| !reads_unbound(bound));
            let owes = matches!(owed, OwedBounds::All) || {
                let tt = self.tysys.type_table.borrow();
                !tt.infer_vars_in(*arg).is_empty()
                    || bounds
                        .iter()
                        .any(|b| self.annotate_ctx.trait_awaits_pending_call(&tt, &b.trait_))
            };
            if owes {
                self.defer_declared_bounds(param, *arg, bounds, span);
            }
        }
    }

    /// The slot each of impl block `block`'s parameters takes.
    fn impl_param_slots(&self, block: DefId) -> ImplParamSlots {
        let header = impl_header(&self.tysys.trait_env, &ImplBlockRef(block));
        ImplParamSlots::of(&header.ty, &header.type_params)
    }

    /// A variable for each slot of impl block `block` only its trait arguments
    /// determine (`T` in `impl<T> Tr<T> for X`) that `bound` leaves open: the
    /// call infers it, as it infers a method's own parameter.
    pub(super) fn mint_trait_arg_slots(&mut self, block: DefId, bound: &TypeArgMap) -> TypeArgMap {
        let slots: Vec<TypeParamId> = self
            .tysys
            .type_table
            .borrow()
            .impl_trait_arg_slots(block)
            .iter()
            .filter(|&slot| !bound.contains_key(slot))
            .copied()
            .collect();
        if slots.is_empty() {
            return TypeArgMap::default();
        }
        let names = self.impl_param_slots(block);
        slots
            .into_iter()
            .map(|slot| {
                let name = names
                    .name_of(slot.index)
                    .expect("a trait-argument slot is one of its block's parameters");
                (slot, self.mint_infer_var_named(name))
            })
            .collect()
    }

    /// Solve the variables `found`'s parameters name against the arguments
    /// whose types the call already knows.
    fn settle_slots_from_classes(&mut self, found: &TraitMethodMatch, classes: &[ArgClass]) {
        for (&param, class) in found.method_info.param_types.iter().zip(classes) {
            if let ArgClass::Exact(arg) = class
                && self.type_has_infer_hole(param)
            {
                self.equate(*arg, param);
            }
        }
    }

    /// The slots of `block` a call on `receiver` settles: `impl_slot_args`,
    /// and a blanket's receiver slot, which its instance is keyed without.
    pub(super) fn receiver_slots(
        &self,
        block: DefId,
        impl_slot_args: &[TypeId],
        receiver: TypeId,
    ) -> TypeArgMap {
        let mut slots = slots_from_impl_args(block, impl_slot_args);
        let trait_env = Arc::clone(&self.tysys.trait_env);
        if let Some(blanket) = trait_env.blanket_of_block(block) {
            slots.extend(blanket_settled_slots(
                &trait_env,
                blanket,
                receiver,
                &[],
                &mut self.tysys.type_table.borrow_mut(),
            ));
        }
        slots
    }

    /// Whether `block`'s bounds hold at `slots`, a slot the use has not
    /// settled yet read as holding.
    pub(super) fn slot_bounds_hold(&self, block: DefId, slots: &TypeArgMap) -> bool {
        let settled: TypeArgMap = slots
            .iter()
            .map(|(&slot, &arg)| (slot, self.apply_infer_holes(arg)))
            .filter(|&(_, arg)| !self.type_has_infer_hole(arg))
            .collect();
        self.tysys
            .unmet_slot_bound(&self.annotate_ctx, block, &settled, Unsettled::Fails)
            .is_none()
    }

    /// Solve the variables [`Self::mint_trait_arg_slots`] gave `block` against
    /// the arguments the call passes, read them out of the call's types, and
    /// owe the block's bounds on what they settle to. One nothing settles is
    /// the call's to report: no spelling at the call can name it.
    pub(super) fn settle_trait_arg_slots(
        &mut self,
        block: DefId,
        given: &TypeArgMap,
        inferred: &TypeArgMap,
        params: &mut [TypeId],
        args: &[TypeId],
        return_type: &mut TypeId,
        span: Span,
    ) {
        if inferred.is_empty() {
            return;
        }
        for (&param, &arg) in params.iter().zip(args) {
            if self.type_has_infer_hole(param) {
                self.equate(arg, param);
            }
        }
        for param in params {
            *param = self.apply_infer_holes(*param);
        }
        *return_type = self.apply_infer_holes(*return_type);
        let env = Arc::clone(&self.tysys.trait_env);
        let owner = format!(
            "of `{}`",
            header_as_written(impl_header(&env, &ImplBlockRef(block)))
        );
        let names = self.impl_param_slots(block);
        for (slot, &var) in inferred {
            let name = names
                .name_of(slot.index)
                .expect("a trait-argument slot is one of its block's parameters");
            self.attach_infer_var_blame(var, span, name.to_string(), owner.clone());
        }
        // A bound reads the receiver's slots too: `B: Rel<A>` in
        // `impl<A, B: Rel<A>> Put<B> for Boxed<A>`.
        let mut space = given.clone();
        space.extend(inferred);
        self.defer_impl_bounds(block, &space, inferred, span, OwedBounds::All);
        // And a bound on the receiver's own slot reads these: `T: Source<A>`
        // in `impl<A, T: Source<A>> Tag<A> for T`, which selecting the block
        // asked at a variable.
        let header = impl_header(&env, &ImplBlockRef(block));
        let reads_inferred = |bound: &ast::TraitBound| {
            let mut named = Vec::new();
            for arg in &bound.type_args {
                arg.mentioned_names(&mut named);
            }
            inferred
                .keys()
                .filter_map(|slot| names.name_of(slot.index))
                .any(|name| named.iter().any(|n| n == name))
        };
        let reading: TypeArgMap = given
            .iter()
            .filter(|(slot, _)| {
                names.name_of(slot.index).is_some_and(|name| {
                    header
                        .type_params
                        .iter()
                        .any(|p| p.name == name && p.bounds.iter().any(reads_inferred))
                })
            })
            .map(|(&slot, &arg)| (slot, arg))
            .collect();
        self.defer_impl_bounds(block, &space, &reading, span, OwedBounds::All);
    }

    /// Close the trait arguments of a call through a blanket whose receiver
    /// cannot key it while they are variables the call left unsettled: none
    /// may settle the instance later, since the call was keyed without it.
    pub(super) fn close_open_trait_args(&mut self, trait_args: &[TypeId]) {
        let open: Vec<TypeId> = trait_args
            .iter()
            .copied()
            .filter(|&arg| self.type_has_infer_hole(arg))
            .collect();
        assert!(
            !open.is_empty(),
            "the receiver and the trait arguments settle every blanket slot"
        );
        assert!(
            open.iter()
                .all(|&arg| self.tysys.type_table.borrow().is_infer_var(arg)),
            "an unsettled trait argument is the variable minted for it"
        );
        self.close_uninferred(&open);
    }

    /// The key of `block`'s instance at a call whose receiver fills `given`
    /// and whose `args` settle the slots only its trait arguments name,
    /// [`Self::mint_trait_arg_slots`] read into the call's `params` and
    /// `return_type`; `None` where it has no such slot.
    pub(super) fn slot_instance_args(
        &mut self,
        block: DefId,
        given: TypeArgMap,
        params: &mut [TypeId],
        args: &[TypeId],
        return_type: &mut TypeId,
        span: Span,
    ) -> Option<Vec<TypeId>> {
        if !self.tysys.type_table.borrow().impl_trait_sets_params(block) {
            return None;
        }
        let inferred = self.mint_trait_arg_slots(block, &given);
        {
            let mut table = self.tysys.type_table.borrow_mut();
            for param in params.iter_mut() {
                *param = table.substitute_type_params(*param, &inferred);
            }
            *return_type = table.substitute_type_params(*return_type, &inferred);
        }
        self.settle_trait_arg_slots(block, &given, &inferred, params, args, return_type, span);
        Some(self.impl_instance_args(block, given, &inferred))
    }

    /// What `block`'s instance is keyed by: every slot in slot order, `given`
    /// filling what the receiver binds and `inferred`, answered, the slots only
    /// the trait arguments name. A position the target writes concretely holds
    /// what the target wrote there, which is what any receiver it matched holds.
    pub(super) fn impl_instance_args(
        &self,
        block: DefId,
        mut given: TypeArgMap,
        inferred: &TypeArgMap,
    ) -> Vec<TypeId> {
        given.extend(
            inferred
                .iter()
                .map(|(&slot, &ty)| (slot, self.apply_infer_holes(ty))),
        );
        let count = self.impl_param_slots(block).count();
        let tt = self.tysys.type_table.borrow();
        impl_args_in_slot_order(block, count, &given, tt.impl_target_args(block))
            .expect("the receiver and the trait arguments fill every slot")
    }

    /// Whether a match's trait arguments and `pinned`, the open slots of each
    /// solved against the other, are one list. Judged before anything is
    /// solved, since a variable the receiver holds is shared by every match.
    fn trait_args_settle_to(&self, trait_args: &[TypeId], pinned: &[TypeId]) -> bool {
        if trait_args.len() != pinned.len() {
            return false;
        }
        let args = self.apply_infer_holes_each(trait_args);
        let pinned = self.apply_infer_holes_each(pinned);
        let mut bindings = IndexMap::default();
        for (&arg, &want) in args.iter().zip(&pinned) {
            unify(&self.tysys.type_table, arg, want, &mut bindings);
            unify(&self.tysys.type_table, want, arg, &mut bindings);
        }
        let mut table = self.tysys.type_table.borrow_mut();
        let answers = infer_var_answers(&table, bindings);
        args.iter().zip(&pinned).all(|(&arg, &want)| {
            table.substitute_infer_vars(arg, &answers)
                == table.substitute_infer_vars(want, &answers)
        })
    }

    /// The inherent impls that may answer `method_name` on `receiver` while
    /// its arguments hold variables a pending call is still to answer: those
    /// whose target meets the receiver ([`Self::open_target_binding`]) and
    /// whose bounds may hold. Each comes with what its target binds there.
    fn open_inherent_candidates(
        &self,
        receiver: TypeId,
        method_name: &str,
    ) -> Vec<(DefId, TargetBinding)> {
        let Some(args) = self.open_receiver_args(receiver) else {
            return Vec::new();
        };
        let trait_env = Arc::clone(&self.tysys.trait_env);
        trait_env
            .all_impl_keys(&self.impl_target_of(receiver))
            .into_iter()
            .filter(|&def| {
                impl_header(&trait_env, &ImplBlockRef(def))
                    .trait_def()
                    .is_none()
                    && self.impl_offers_method(def, method_name, None)
            })
            .filter_map(|def| Some((def, self.open_target_binding(receiver, def)?)))
            .filter(|&(def, _)| {
                self.tysys.check_impl_block_bounds(
                    &self.annotate_ctx,
                    def,
                    Some(receiver),
                    Some(&args),
                    Unsettled::MayHold,
                )
            })
            .collect()
    }

    /// The type arguments of `receiver`, a declaration's instance.
    fn open_receiver_args(&self, receiver: TypeId) -> Option<Vec<TypeId>> {
        let tt = self.tysys.type_table.borrow();
        let (ResolvedType::Struct {
            def: StructDef::Decl(_),
            type_args,
        }
        | ResolvedType::Variant { type_args, .. }
        | ResolvedType::Resource { type_args, .. }) = tt.get(receiver)
        else {
            return None;
        };
        tt.nominal_type_args(receiver)?;
        Some(type_args.clone())
    }

    /// What impl block `def`'s target binds where it meets `receiver`, whose
    /// arguments hold variables a pending call is still to answer
    /// ([`TypeTable::open_impl_target_binding`]); `None` where it does not.
    fn open_target_binding(&self, receiver: TypeId, def: DefId) -> Option<TargetBinding> {
        let args = self.open_receiver_args(receiver)?;
        let binding = {
            let tt = self.tysys.type_table.borrow();
            let open = |ty: TypeId| self.pending_owner_index(ty).is_some();
            tt.open_impl_target_binding(&tt.impl_target_positions(def), &args, &open)?
        };
        Some(self.tysys.type_table.borrow_mut().settle_runs(binding))
    }

    /// Bind a still-unbound method type param to its declared default,
    /// resolving the default with `Self` set to the concrete receiver and
    /// `resolving_home` pointed at the declaring module — a default may
    /// name a type private to that module (`<T = Priv>`), which the call site
    /// cannot resolve. The free-function path does the same
    /// ([`Self::fill_defaulted_fn_type_args`]).
    ///
    /// Reports whether any slot took a default.
    pub(super) fn fill_defaulted_method_type_args(
        &mut self,
        method_type_params: &[ast::GenericParam],
        declaring: SelfBinding,
        slots: &[TypeId],
        declaring_module: Option<ModuleSource>,
        inferred: &mut [TypeId],
    ) -> bool {
        let no_scope = ScopeParams::default();
        let has_fillable = method_type_params
            .iter()
            .zip(inferred.iter())
            .any(|(p, &tid)| p.default.is_some() && self.slot_takes_default(tid, &no_scope));
        if !has_fillable {
            return false;
        }
        if let Some(trait_) = declaring.declaring_trait {
            self.register_assoc_types_for_concrete_type_and_trait(declaring.type_id, trait_);
        }
        let defaults = self.resolve_method_type_param_defaults(
            method_type_params,
            declaring,
            slots,
            declaring_module,
        );
        let mut filled = false;
        for i in 0..inferred.len() {
            if self.slot_takes_default(inferred[i], &no_scope)
                && let Some(default_ty) = defaults[i]
                && self.default_settles_slot(default_ty)
            {
                inferred[i] = default_ty;
                filled = true;
            }
        }
        filled
    }

    /// Resolve each method type parameter's declared type default, with `Self`
    /// set to the concrete receiver and `resolving_home` pointed at the
    /// declaring module — a default may name a type private to that module
    /// (`<T = Priv>`), which the call site cannot resolve.
    ///
    /// Registers nothing. A default naming an associated type of the receiver
    /// needs those registered first, which is the caller's to do and is why
    /// this is separate: the value defaults are filled before the point where
    /// registering is safe, and they need the plain answer.
    fn resolve_method_type_param_defaults(
        &mut self,
        method_type_params: &[ast::GenericParam],
        declaring: SelfBinding,
        slots: &[TypeId],
        declaring_module: Option<ModuleSource>,
    ) -> Vec<Option<TypeId>> {
        // Re-registering the parameters gives a default like `= T` a scope to
        // resolve against.
        let Some(&first) = slots.first() else {
            return vec![None; method_type_params.len()];
        };
        let owner = self.tysys.type_table.borrow().declared_param(first).owner;
        self.with_self_binding(declaring, |s| {
            s.with_resolving_home(declaring_module, |s| {
                let mut scope = s.enter_inherited_type_param_scope();
                scope.annotate_ctx.trait_ctx.clear_binders();
                scope.register_generic_params(owner, method_type_params, 0);
                method_type_params
                    .iter()
                    .map(|p| p.default.as_ref().map(|ty| scope.resolve_type(ty)))
                    .collect()
            })
        })
    }

    /// What a value default naming one of the method's own type parameters
    /// resolves that name against: the type argument the call settled on.
    ///
    /// `known` is the turbofish or a solve over the written arguments; a slot
    /// neither pinned takes the type default its declaration wrote. Call it
    /// only where the method declares a value default, since resolving a type
    /// default is what this is for and doing so is not free — see
    /// [`Self::method_type_args_for_value_defaults`].
    pub(super) fn value_default_slot_bindings(
        &mut self,
        own_params: &[ast::GenericParam],
        own_ids: &[TypeId],
        declaring: SelfBinding,
        mut known: Vec<TypeId>,
        declaring_module: Option<ModuleSource>,
    ) -> Vec<DefaultTypeBinding> {
        // A turbofish spelling a different count settles nothing, and the
        // slots then stand for themselves.
        if known.len() != own_ids.len() {
            known = own_ids.to_vec();
        }
        self.method_type_args_for_value_defaults(
            own_params,
            declaring,
            own_ids,
            declaring_module,
            &mut known,
        );
        let mut bindings = slot_type_bindings(&self.tysys.type_table, own_ids, &known);
        for binding in &mut bindings {
            let Some(param) = own_params.iter().find(|p| p.name == binding.param.name) else {
                continue;
            };
            // The defaults are written in the declaration `own_params` belongs
            // to: a trait's, for an impl restating the list without them.
            binding.param = ParamRef::declared(param, &self.tysys.resolutions);
        }
        bindings
    }

    /// The type arguments a value default resolves against, with a slot that
    /// nothing pinned taking the type default its declaration wrote.
    ///
    /// `known` comes from the turbofish or from a solve over the written
    /// arguments, so this runs before the call's real inference and before the
    /// receiver's associated types are registered. A default this cannot
    /// answer — one naming such an associated type — leaves its slot as it
    /// found it, and the value default then reports in its own terms.
    fn method_type_args_for_value_defaults(
        &mut self,
        method_type_params: &[ast::GenericParam],
        declaring: SelfBinding,
        slots: &[TypeId],
        declaring_module: Option<ModuleSource>,
        known: &mut [TypeId],
    ) {
        let fillable: Vec<bool> = method_type_params
            .iter()
            .zip(known.iter())
            .map(|(p, &tid)| {
                p.default.is_some() && self.slot_takes_default(tid, &ScopeParams::default())
            })
            .collect();
        if !fillable.iter().any(|&f| f) {
            return;
        }
        let defaults = self.resolve_method_type_param_defaults(
            method_type_params,
            declaring,
            slots,
            declaring_module,
        );
        for (i, &fill) in fillable.iter().enumerate() {
            if fill
                && let Some(default_ty) = defaults[i]
                && self.default_settles_slot(default_ty)
            {
                known[i] = default_ty;
            }
        }
    }

    /// Whether a resolved type default can stand for its slot: it names no
    /// parameter but the caller's own, as `Self` at a receiver `t: &T` names
    /// `T`. One naming the callee's parameters waits for their inference.
    fn default_settles_slot(&self, default_ty: TypeId) -> bool {
        default_ty != TypeTable::ERROR
            && self
                .tysys
                .type_table
                .borrow()
                .type_params_all_in(default_ty, self.scope_type_param_ids().ids())
    }

    /// A method call's type arguments: what its turbofish names, plus inference
    /// for each `_`.
    fn resolve_method_type_args(
        &mut self,
        explicit: Vec<TypeId>,
        input: MethodInferenceInput<'_>,
    ) -> Vec<TypeId> {
        if !self.turbofish_leaves_slot(&explicit, input.slots.len()) {
            return explicit;
        }
        let inferred = self.infer_method_type_args(input);
        if explicit.is_empty() {
            return inferred;
        }
        let mut merged = explicit;
        self.merge_turbofish_type_args(&mut merged, &inferred);
        merged
    }

    /// [`Self::resolve_method_type_args`], then what every caller does with the
    /// answer: check the declared bounds, and bind the slots for substitution.
    /// Both read the method's bounds, so both see the impl's parameters at the
    /// receiver's arguments.
    pub(super) fn bind_method_type_args(
        &mut self,
        explicit: Vec<TypeId>,
        input: MethodInferenceInput<'_>,
    ) -> (Vec<TypeId>, TypeArgMap) {
        assert!(
            explicit.len() <= input.own_params.len(),
            "a turbofish must be grouped into the method's packs before it is bound"
        );
        let impl_args = input.impl_args.to_vec();
        self.with_type_params_bound(&impl_args, |e| {
            e.bind_method_type_args_in_impl_frame(explicit, input)
        })
    }

    fn bind_method_type_args_in_impl_frame(
        &mut self,
        explicit: Vec<TypeId>,
        input: MethodInferenceInput<'_>,
    ) -> (Vec<TypeId>, TypeArgMap) {
        let (slots, own_params, impl_args, span) =
            (input.slots, input.own_params, input.impl_args, input.span);
        let self_binding = input.self_binding;
        let reached = self
            .tysys
            .packs_args_reach(input.param_types, input.args.len());
        let effect_rows = self
            .tysys
            .type_table
            .borrow()
            .call_effect_binding(input.param_types, input.args);
        let mut type_args = self.resolve_method_type_args(explicit, input);
        self.settle_unreached_packs(own_params, slots, &mut type_args, &reached);
        let subst = self
            .tysys
            .type_table
            .borrow()
            .bind_params(slots, &type_args);
        if !type_args.is_empty() {
            self.enforce_type_arg_bounds(
                own_params,
                &type_args,
                impl_args,
                Some(self_binding),
                &effect_rows,
                span,
            );
        }
        (type_args, subst)
    }

    /// Infer an instance call's method-level type arguments from the method's
    /// already-resolved parameter and return types, which must come from a method
    /// lookup so their slots are the ones the caller binds. Deliberately does not
    /// re-resolve the method's AST: a fresh scope would report spurious errors for
    /// a `Self::Item`. An unbound parameter is its variable, blamed at the
    /// call.
    fn infer_method_type_args(&mut self, input: MethodInferenceInput<'_>) -> Vec<TypeId> {
        let MethodInferenceInput {
            slots,
            own_params,
            param_types,
            args,
            raw_args,
            decl_return_type,
            expected_return_type,
            self_binding,
            declaring_module,
            inst,
            span,
            ..
        } = input;

        // The declaration dispatch selected, in both its forms: the slots to
        // solve, and the parameters that wrote them. They are parallel by
        // construction, so nothing here looks the method up again — a name
        // scan cannot tell which declaration was chosen, and answered with an
        // unrelated trait's same-named method.
        let method_type_params = own_params.to_vec();
        if method_type_params.is_empty() {
            return vec![];
        }

        let inst = inst.expect("a method with slots resolves its arguments through them");
        let param_types = self.instantiate_types(param_types, inst);
        let decl_return_type = self.instantiate_type(decl_return_type, inst);

        let mut inferred = self.solve_call_in_context(CallSolve {
            slots: &inst.vars,
            param_types: &param_types,
            args,
            raw_args,
            ret: expected_return_type.map(|expected| (decl_return_type, expected)),
        });
        // Resolve method type params that appear only inside another method
        // param's associated-type-equality bound (e.g.
        // `fn m<T, I: Iterator<Item = T>>`), mirroring the free-function path.
        self.resolve_assoc_bound_args(&method_type_params, &mut inferred);
        self.fill_defaulted_method_type_args(
            &method_type_params,
            self_binding,
            slots,
            declaring_module,
            &mut inferred,
        );
        // A slot answered with itself, or with a variable the arguments left
        // open, is not answered: carried past here it dies in codegen, so put
        // the variable back and let the blame below report it at the call. A
        // slot the enclosing scope declares is the caller forwarding its own
        // generics, which monomorphization resolves.
        // `defer_or_report_uninferred_fn_type_args` guards it too.
        let scope_params = self.scope_type_param_ids();
        for (i, answer) in inferred.iter_mut().enumerate() {
            let open_var = {
                let applied = self.apply_infer_holes(*answer);
                self.tysys.type_table.borrow().is_infer_var(applied)
                    && !self.awaits_pending_call(applied)
            };
            let unsettled = slots.get(i) == Some(answer)
                && !scope_params.owns(&self.tysys.type_table.borrow(), *answer);
            if unsettled || open_var {
                *answer = inst.vars[i];
            }
        }
        let names = slot_names(&method_type_params, &self.tysys.resolutions);
        // A slot the solver left as its own variable is unconstrained. The
        // variable already carries the "cannot infer" diagnostic and the
        // body's sweep, so nothing needs classifying here: what an
        // enclosing generic happens to be named cannot be confused with it.
        self.record_instantiation(inst, &inferred);
        self.link_deferred_assoc_equalities(
            &method_type_params,
            &names,
            &inferred,
            Some(self_binding),
            span,
        );
        inferred
    }

    /// Resolve the place `write` writes again as `&mut place` resolves it:
    /// each subscript it passes through, and the one it is, becomes a `&mut`
    /// subscript. A place that passes through no subscript reads and writes
    /// alike, so it is left as read. The write-back pass stores back an
    /// element no `IndexRefMut` reaches, or refuses it.
    pub(super) fn resolve_written(&mut self, write: Write<'_>, ctx: &mut FunctionContext) {
        let place = write.place();
        let written: Vec<ast::AstId> = reachable_subscripts(write)
            .iter()
            .map(|index| index.id)
            .collect();
        if written.is_empty() {
            return;
        }
        // The walk that read the place resolved its impure operands, which
        // may hold calls of this shape themselves: walking them again would
        // double the work at each level.
        let mut operands = Vec::new();
        collect_compound_hoists(place, &mut operands);
        let settled: Vec<(ast::AstId, TypeId)> = operands
            .iter()
            .map(|operand| {
                let id = operand.piece.id();
                let type_id = *self
                    .sem
                    .types
                    .expression_types
                    .get(&id)
                    .expect("the read walk resolved each operand");
                (id, type_id)
            })
            .collect();
        let mut marked = ctx.marking_mut_places(&written);
        let mut settling = marked.settling(settled);
        self.resolve_expr(place, &mut settling, None);
        self.refuse_lost_writes(write);
    }

    /// Refuse a receiver read through a subscript that only `IndexRefMut`
    /// serves: a method that does not write its receiver reads it, through
    /// `IndexRef` or a copy `IndexValue` hands out. Whether any was refused.
    pub(super) fn refuse_unread_receiver(&self, place: &ast::Expr, ctx: &FunctionContext) -> bool {
        let mut refused = false;
        for index in receiver_subscripts_of(place) {
            if self.subscript_dispatches_to(index.id, "index_ref_mut")
                && !ctx.mut_place_subscripts.contains(&index.id)
            {
                let container = *self
                    .sem
                    .types
                    .expression_types
                    .get(&index.expr.id())
                    .expect("the read walk resolved the container");
                self.report_not_indexable(container, index.span);
                refused = true;
            }
        }
        refused
    }

    /// Reject a `&mut self` method call whose receiver place is rooted at an
    /// immutable reference: the callee's writes would land in a temporary
    /// copy, never in the storage the caller reads. Mirrors the
    /// assignment-side "cannot assign through immutable reference" rule. A
    /// non-place receiver (call result, literal) stays legal — mutating an
    /// owned temporary is well-defined.
    pub(super) fn check_mut_receiver(
        &self,
        receiver: TypeId,
        receiver_ast: Option<&ast::Expr>,
        method_name: &str,
        span: Span,
        ctx: &mut FunctionContext,
    ) {
        if let Some(place) = receiver_ast {
            self.record_mut_ref(place, ctx);
        }
        let immutable = self.tysys.reference_mutability(receiver) == Some(false)
            || receiver_ast.is_some_and(|e| self.place_roots_at_immutable_ref(e));
        if immutable {
            let _ = self.emit(TypeError::CannotMutate {
                message: format!(
                    "cannot call `&mut self` method `{method_name}` through immutable reference"
                ),
                span,
            });
            return;
        }
        if let Some(binding) =
            receiver_ast.and_then(|e| self.place_roots_at_immutable_binding(e, ctx))
        {
            let _ = self.emit(TypeError::CannotMutate {
                message: format!(
                    "cannot call `&mut self` method `{method_name}` on immutable '{binding}'"
                ),
                span,
            });
        }
    }

    /// The name whose storage the place `expr` writes: `x`, `x.f`, `x[i]`,
    /// `*x`, and any nesting of those. `None` past a reference step.
    fn place_root<'e>(&self, expr: &'e ast::Expr) -> Option<&'e str> {
        if let Some(ty) = self.sem.types.expression_types.get(&expr.id()).copied()
            && self.tysys.reference_mutability(ty).is_some()
        {
            return None;
        }
        match source_place::step(expr) {
            Some((_, base)) => self.place_root(base),
            None => match expr {
                ast::Expr::Ident(id) => Some(&id.name),
                _ => None,
            },
        }
    }

    /// Record that `place` is taken `&mut` here. One rooted at a binding of an
    /// enclosing frame is written through, so the closure must capture it `&mut`.
    pub(super) fn record_mut_ref(&self, place: &ast::Expr, ctx: &mut FunctionContext) {
        if let Some(root) = self.place_root(place)
            && ctx.lookup(root).is_none()
        {
            ctx.mut_ref_captures.insert(root.to_string());
        }
    }

    /// The immutable binding a place roots at. A reference step ends the walk;
    /// `&T` is [`Self::place_roots_at_immutable_ref`]'s to report.
    pub(super) fn place_roots_at_immutable_binding(
        &self,
        expr: &ast::Expr,
        ctx: &FunctionContext,
    ) -> Option<String> {
        let root = self.place_root(expr)?;
        let immutable = match ctx.binding(root) {
            Some(binding) => !binding.is_mut,
            // Only a name no binding claims can be the global; one shadowing it
            // answers for itself.
            None => self.immutable_global_type(root).is_some(),
        };
        immutable.then(|| root.to_string())
    }

    /// Whether the place `expr` reaches its storage through an immutable
    /// reference (`&T`): a field/index/deref chain any crossed step of which
    /// has recorded type `&T`. A `&mut T` step does not end the walk, since a
    /// `&` further out grants reading alone to everything behind it. Works on
    /// the source AST plus recorded `expression_types` because annotate-time
    /// receiver TIR is a placeholder without structure. What a subscript hands
    /// out is no such step: [`Self::settle_store_back`] judges the write into
    /// it. A field or subscript step auto-derefs every reference layer of its
    /// base, so any `&` among them refuses; an explicit `*` crosses only the
    /// outermost, and a deeper `*` judges the next.
    pub(super) fn place_roots_at_immutable_ref(&self, expr: &ast::Expr) -> bool {
        let (inner, explicit_deref) = match source_place::step(expr) {
            Some((step, inner)) => (inner, step == Step::Deref),
            None => return false,
        };
        let Some(inner_type) = self.sem.types.expression_types.get(&inner.id()).copied() else {
            return false;
        };
        let crosses_shared = if explicit_deref {
            let tt = self.tysys.type_table.borrow();
            matches!(
                tt.get(tt.representation_head(inner_type)),
                ResolvedType::Ref(_)
            )
        } else {
            self.tysys.reference_mutability(inner_type) == Some(false)
        };
        // What a cell holds is written whatever reached the cell, so the walk
        // ends at one.
        crosses_shared
            || (!self.crosses_cell(inner_type, explicit_deref)
                && self.place_roots_at_immutable_ref(inner))
    }

    /// Whether the place `expr` reaches its storage through a cell, which no
    /// binding's `mut` governs.
    pub(super) fn place_crosses_cell(&self, expr: &ast::Expr) -> bool {
        let (inner, explicit_deref) = match source_place::step(expr) {
            Some((step, inner)) => (inner, step == Step::Deref),
            None => return false,
        };
        self.sem
            .types
            .expression_types
            .get(&inner.id())
            .is_some_and(|&ty| self.crosses_cell(ty, explicit_deref))
            || self.place_crosses_cell(inner)
    }

    /// Whether a step out of a base of type `ty` dereferences a cell: an
    /// explicit `*` crosses the outermost layer alone, a field or subscript
    /// step every one.
    pub(super) fn crosses_cell(&self, ty: TypeId, explicit_deref: bool) -> bool {
        let table = self.tysys.type_table.borrow();
        let mut layer = table.representation_head(ty);
        loop {
            let inner = match table.get(layer) {
                ResolvedType::Shared(_) => return true,
                ResolvedType::Ref(inner) | ResolvedType::MutRef(inner) if !explicit_deref => *inner,
                _ => return false,
            };
            layer = table.representation_head(inner);
        }
    }

    /// Point `name` at another type, keeping the bounds it carries. A name
    /// taking a new meaning goes through `Scope::bind_param`, which drops them.
    fn bind_type_param(
        scope: &mut scope::TypeParamScope<'_, '_, H>,
        decl: Option<&ast::GenericParam>,
        name: &str,
        slot: u32,
        type_id: TypeId,
    ) {
        scope
            .annotate_ctx
            .trait_ctx
            .type_params
            .insert(name.to_string(), BinderInScope::of(slot, type_id, decl));
    }

    /// Bind each of `header`'s parameters the frame does not hold yet to what
    /// `filled` holds at its slot. Whether any was bound.
    fn bind_from_slots(
        scope: &mut scope::TypeParamScope<'_, '_, H>,
        header: &ImplHeader,
        slots: &ImplParamSlots,
        owner: DefId,
        filled: &TypeArgMap,
    ) -> bool {
        let mut bound_any = false;
        for param in header.type_params.iter().filter(|p| p.is_real_type_param()) {
            if scope
                .annotate_ctx
                .trait_ctx
                .type_params
                .contains_key(&param.name)
            {
                continue;
            }
            let Some(slot) = slots.of_name(&param.name) else {
                continue;
            };
            if let Some(&bound) = filled.get(&TypeParamId { owner, index: slot }) {
                Self::bind_type_param(scope, Some(param), &param.name, slot, bound);
                bound_any = true;
            }
        }
        bound_any
    }

    /// The frame's bindings as the slots of `owner`, the block they belong to.
    fn frame_slots(scope: &scope::TypeParamScope<'_, '_, H>, owner: DefId) -> TypeArgMap {
        scope
            .annotate_ctx
            .trait_ctx
            .type_params
            .values()
            .map(|b| {
                let id = TypeParamId {
                    owner,
                    index: b.index,
                };
                (id, b.type_id)
            })
            .collect()
    }

    /// Find a trait method for a given type and method name, for when an
    /// inherent method is not found.
    ///
    /// `receiver_type_args` should contain the concrete type arguments for
    /// generic receivers (e.g., `[i32]` for `Box<i32>`), which fill the
    /// declaring impl block's slots.
    pub(super) fn find_trait_method_for_type(
        &mut self,
        type_key: &ImplTargetKey,
        method_name: &str,
        receiver_type_args: Option<&[TypeId]>,
        receiver_type_id: Option<TypeId>,
        span: Span,
        // `required_trait`: set by a trait-qualified call
        // (`Alpha::describe(&x)`), where only impls of that trait's
        // declaration may answer; its `args`, when present (turbofish), pin
        // one argument list.
        required_trait: Option<&RequiredTrait>,
        // `probe`: the call's arguments, classified on demand to select
        // among one trait's argument lists. `None` from callers with no
        // argument list at hand.
        probe: Option<ArgSource<'_, '_>>,
    ) -> TraitLookup {
        let receiver_display = type_key
            .display_name(self.tysys.resolutions.defs())
            .to_string();
        // The order names the impls; the matches are read off those blocks and
        // nothing else (`docs/wep-2026-09-01-trait-resolution.md`).
        let order = self.order_for_call(type_key, receiver_type_id, method_name, required_trait);
        if let Some(Ordered::One(Some(def))) = order
            && let Some(receiver) = receiver_type_id
        {
            self.require_selected_impl_bounds(def, receiver, span);
        }
        let named: &[Option<DefId>] = match &order {
            Some(Ordered::One(def)) => std::slice::from_ref(def),
            Some(
                Ordered::AmbiguousTraits(defs)
                | Ordered::AmbiguousBlankets(defs)
                | Ordered::Overloaded(defs)
                | Ordered::Duplicated(defs),
            ) => defs,
            // The scope gate: an impl answers, and importing its trait is what
            // the call is missing. One of them stands in below, so the call
            // does not also read as a missing method.
            Some(Ordered::OutOfScope { traits, impls }) => {
                let defs = self.tysys.resolutions.defs();
                let _ = self.emit(TypeError::TraitNotImported {
                    method: method_name.to_string(),
                    receiver: receiver_display.clone(),
                    traits: traits.iter().map(|&t| defs.name(t).to_string()).collect(),
                    span,
                });
                impls
            }
            Some(Ordered::Undecided(live)) => return TraitLookup::Undecided(live.clone()),
            Some(Ordered::Nothing) | None => &[],
        };
        let asked = required_trait.and_then(|wanted| wanted.args.as_deref());
        let mut found_traits: Vec<TraitMethodMatch> = self.materialize_matches(
            named,
            method_name,
            receiver_type_args,
            receiver_type_id,
            asked,
            span,
        );
        // A named block declares the method, or its trait does, so it yields a
        // match; none means the block and the lowering disagree on the name.
        assert!(
            self.logger.has_errors() || named.is_empty() || !found_traits.is_empty(),
            "the order names {order:?} for `{receiver_display}`.{method_name}(), and none yields a match"
        );
        // A turbofish on a qualified call pins one argument list, settling a
        // block parameter only that list names; the trait itself the order
        // already kept to.
        if let Some(pinned) = required_trait.and_then(|wanted| wanted.args.as_ref()) {
            found_traits.retain(|m| self.trait_args_settle_to(&m.trait_args, pinned));
            for m in &found_traits {
                for (&arg, &want) in m.trait_args.iter().zip(pinned) {
                    self.equate(arg, want);
                }
            }
        }
        // Rank 3, which the order decided: the report only names what it found.
        match &order {
            Some(Ordered::AmbiguousBlankets(defs)) => {
                let receiver = receiver_type_id.expect("the order answers a receiver it can say");
                // The tied blocks yield no match only after an error already
                // reported, as the assert above allows.
                if let [first, ..] = found_traits.as_slice() {
                    let trait_ = self.trait_at(first.trait_decl, &first.trait_args);
                    let ties = self.tysys.tied_impl_errors(defs, &trait_, receiver, span);
                    self.report_tie_where_it_answers(&mut found_traits, ties);
                }
            }
            Some(Ordered::AmbiguousTraits(_)) => {
                let tie = self.cross_trait_ambiguity(&found_traits, method_name, span);
                self.report_tie_where_it_answers(&mut found_traits, vec![tie]);
                // The call continues on one of them only to recover, so it
                // continues on one taking the receiver it was written with.
                let takes_receiver =
                    |m: &TraitMethodMatch| m.method_info.self_kind != ast::SelfKind::None;
                if found_traits.iter().any(takes_receiver) {
                    found_traits.retain(takes_receiver);
                }
            }
            Some(
                Ordered::One(_)
                | Ordered::Nothing
                | Ordered::OutOfScope { .. }
                | Ordered::Overloaded(_)
                | Ordered::Duplicated(_),
            )
            | None => {}
            Some(Ordered::Undecided(_)) => unreachable!("returned above"),
        }
        self.select_trait_match(found_traits, method_name, receiver_type_id, span, probe)
    }

    /// `lookup`, with an undecided selection reported at `span`, for a site
    /// that cannot wait for the receiver or a closure argument to settle it.
    pub(super) fn decide_now(
        &mut self,
        lookup: TraitLookup,
        receiver: TypeId,
        method_name: &str,
        span: Span,
    ) -> TraitLookup {
        match lookup {
            TraitLookup::Undecided(_) => {
                self.report_undecided_selection(receiver, method_name, span);
            }
            TraitLookup::AwaitsClosureRow { .. } => {
                let _ = self.emit(TypeError::CannotInferType {
                    message: format!(
                        "which `{method_name}` this calls depends on what its closure argument performs, which this call cannot wait for; pin the trait's arguments"
                    ),
                    span,
                });
            }
            TraitLookup::Found(_) | TraitLookup::Missing | TraitLookup::Reported => {
                return lookup;
            }
        }
        TraitLookup::Reported
    }

    /// Whether `lookup` leaves undecided a choice among reference blankets'
    /// `&self` methods of one trait, which answer only where the referent has
    /// no method of the name.
    pub(super) fn undecided_behind_referent(
        &self,
        lookup: &TraitLookup,
        method_name: &str,
    ) -> bool {
        let live = match lookup {
            TraitLookup::Undecided(live) | TraitLookup::AwaitsClosureRow { live, .. } => live,
            TraitLookup::Found(_) | TraitLookup::Missing | TraitLookup::Reported => return false,
        };
        let env = &self.tysys.trait_env;
        let headers: Option<Vec<&ImplHeader>> = live
            .iter()
            .map(|def| def.map(|def| &env.impl_headers[&def]))
            .collect();
        let Some([first, rest @ ..]) = headers.as_deref() else {
            return false;
        };
        let Some(decl) = first.trait_def() else {
            return false;
        };
        is_blanket_ref_impl(first)
            && rest
                .iter()
                .all(|h| h.trait_def() == Some(decl) && is_blanket_ref_impl(h))
            && self
                .trait_method_of(&decl, method_name)
                .is_some_and(|(sig, _)| sig.self_kind == ast::SelfKind::Ref)
    }

    /// The trait's declaration a call waiting on `lookup` is typed by, with
    /// `Self` as `declared_self`, where `lookup` leaves the impl undecided and
    /// the call `can_wait`; otherwise `lookup`, decided now.
    pub(super) fn wait_or_decide(
        &mut self,
        lookup: TraitLookup,
        can_wait: bool,
        declared_self: TypeId,
        receiver: TypeId,
        method_name: &str,
        span: Span,
    ) -> Result<(FqTraitName, MethodInfo), TraitLookup> {
        let (live, agreed): (&[Option<DefId>], &[Option<TypeId>]) = match &lookup {
            TraitLookup::Undecided(live) => (live, &[]),
            TraitLookup::AwaitsClosureRow { live, trait_args } => (live, trait_args),
            TraitLookup::Found(_) | TraitLookup::Missing | TraitLookup::Reported => {
                return Err(lookup);
            }
        };
        if can_wait
            && let Some(declared) =
                self.trait_declared_info(live, agreed, declared_self, method_name)
        {
            return Ok(declared);
        }
        Err(self.decide_now(lookup, receiver, method_name, span))
    }

    /// Report that `receiver` must settle further before a call of
    /// `method_name` can choose its impl, and close its variables so nothing
    /// reports them again.
    pub(super) fn report_undecided_selection(
        &mut self,
        receiver: TypeId,
        method_name: &str,
        span: Span,
    ) {
        let receiver = self.apply_infer_holes(receiver);
        let (name, open) = {
            let table = self.tysys.type_table.borrow();
            (table.name(receiver), table.infer_vars_in(receiver))
        };
        let _ = self.emit(TypeError::CannotInferType {
            message: format!(
                "cannot infer `{name}` far enough to choose which `{method_name}` this calls; annotate it"
            ),
            span,
        });
        for var in open {
            self.close_infer_var(var);
        }
    }

    /// The matches the named impls yield for `method_name`: read off each
    /// block, or for a body the compiler supplies with no block (`None`), off
    /// the derived template. `asked` is the trait arguments a qualified call
    /// names.
    fn materialize_matches(
        &mut self,
        named: &[Option<DefId>],
        method_name: &str,
        receiver_type_args: Option<&[TypeId]>,
        receiver_type_id: Option<TypeId>,
        asked: Option<&[TypeId]>,
        span: Span,
    ) -> Vec<TraitMethodMatch> {
        let mut found = Vec::new();
        // An impl the order names at two levels of the chain is one block.
        let mut seen: IndexSet<Option<DefId>> = IndexSet::default();
        for def in named.iter().filter(|def| seen.insert(**def)) {
            // A marker writes no method: the derived impl it asks for answers.
            let written =
                def.filter(|def| !self.tysys.trait_env.impl_headers[def].is_synthesize_request);
            match written {
                Some(def) => found.extend(self.collect_trait_method_matches_from_impl(
                    &ImplBlockRef(def),
                    method_name,
                    receiver_type_args,
                    receiver_type_id,
                    asked,
                )),
                // The order chose the derived impl, so its bound held, or is
                // owed once the receiver's variables settle.
                None => {
                    if let Some(recv_id) = receiver_type_id {
                        let open = self.type_has_infer_hole(recv_id);
                        let at = if open {
                            DerivedAt::Declaration
                        } else {
                            DerivedAt::Instance
                        };
                        let derived = self.try_auto_derived_method_match(method_name, recv_id, at);
                        if derived.is_some() && open {
                            self.defer_derived_bound(method_name, recv_id, span);
                        }
                        found.extend(derived);
                    }
                }
            }
        }
        found
    }

    /// Project one candidate trait impl into 0+ [`TraitMethodMatch`]es: set up
    /// the impl's type-parameter / associated-type scope, then emit a match for
    /// the impl's own `method_name`, or failing that for any matching trait
    /// default method with a body. `asked`, the trait arguments a qualified
    /// call names, binds what only the trait reference names.
    fn collect_trait_method_matches_from_impl(
        &mut self,
        impl_ref: &ImplBlockRef,
        method_name: &str,
        receiver_type_args: Option<&[TypeId]>,
        receiver_type_id: Option<TypeId>,
        asked: Option<&[TypeId]>,
    ) -> Vec<TraitMethodMatch> {
        let mut found_traits: Vec<TraitMethodMatch> = Vec::new();

        // Extract type param mappings from the impl header before mutating self.
        let trait_env = Arc::clone(&self.tysys.trait_env);
        let header = impl_header(&trait_env, impl_ref);
        let function_position = receiver_type_id.and_then(|r| {
            self.tysys
                .type_table
                .borrow()
                .function_target_position(impl_ref.0, r)
        });
        let receiver_type_args = match &function_position {
            Some(function) => Some(std::slice::from_ref(function)),
            None => receiver_type_args,
        };
        let param_slots = ImplParamSlots::of(&header.ty, &header.type_params);
        let impl_struct_name = self.get_type_name(&header.ty);
        let is_blanket_type_param = matches!(
            &header.ty,
            Type::Named(named)
                if self.tysys.is_impl_target_param(&header.type_params, &named.name)
        );
        // Qualified in the impl's own frame by the decl pass: the call site's
        // imports may name the same declaration differently, or not at all.
        let impl_struct_fq = self.tysys.signatures.impl_sig(impl_ref.0).target_fq.clone();
        // Track variadic type pack spreads: (pack_name, param_index)
        let mut variadic_pack_entry: Option<(String, u32)> = None;
        let impl_home = self.tysys.impl_block_module_source(impl_ref);
        let target_params = |generic: &ast::GenericType| -> Vec<(String, u32)> {
            generic
                .args
                .iter()
                .enumerate()
                .filter_map(|(i, arg)| match arg {
                    Type::Named(named)
                        if self
                            .tysys
                            .is_impl_target_param(&header.type_params, &named.name) =>
                    {
                        Some((named.name.clone(), i as u32))
                    }
                    _ => None,
                })
                .collect()
        };
        let type_param_entries: Vec<(String, u32)> = if let Type::Generic(generic) = &header.ty {
            target_params(generic)
        } else if let Type::Reference(boxed) | Type::MutReference(boxed) = &header.ty {
            if let Type::Generic(generic) = boxed.as_ref() {
                // impl<T> Trait for &Container<T>: extract type params from generic args
                target_params(generic)
            } else {
                Vec::new()
            }
        } else if let Type::Tuple(elems) = &header.ty {
            // Handle variadic tuple impls: impl<..T> Trait for [..T]
            // TypePackSpread elements map the pack name to its index.
            let mut entries = Vec::new();
            for (i, elem) in elems.iter().enumerate() {
                match elem {
                    Type::TypePackSpread(ast::NamedType { name, .. }) => {
                        // Find the pack's index from the impl block's type_params
                        let pack_idx = header
                            .type_params
                            .iter()
                            .position(|tp| tp.name == *name)
                            .map(|p| p as u32)
                            .unwrap_or(i as u32);
                        variadic_pack_entry = Some((name.clone(), pack_idx));
                    }
                    Type::Named(named) => {
                        entries.push((named.name.clone(), i as u32));
                    }
                    _ => {}
                }
            }
            entries
        } else {
            Vec::new()
        };
        // The parameter a blanket's target is, or refers to: `T` in
        // `impl<T: Bound> Trait for T` and in `for &T`, which the receiver
        // handed over fills whole (a reference lookup hands over the referent).
        let blanket_name = match &header.ty {
            Type::Named(named) => Some(named.name.clone()),
            Type::Reference(inner) | Type::MutReference(inner) => match inner.as_ref() {
                Type::Named(named)
                    if self
                        .tysys
                        .is_impl_target_param(&header.type_params, &named.name) =>
                {
                    Some(named.name.clone())
                }
                _ => None,
            },
            _ => None,
        };
        let impl_module_source = impl_home;
        // A concrete generic instantiation trait impl (`impl Tag for
        // List<u8>`) yields a per-instantiation concrete method, called
        // directly (no monomorphization), living in the impl's module.
        let impl_is_concrete = self
            .tysys
            .impl_is_concrete_instantiation(&header.ty, &header.type_params);

        // Save trait context for this impl block scope. We use an inherited
        // scope (saves the full ctx via clone) and then selectively clear
        // just type_params and assoc_type_bindings — other parts (bounds,
        // self_type, …) are kept from the parent for this lookup.
        let mut scope = self.enter_inherited_type_param_scope();
        scope.annotate_ctx.trait_ctx.clear_binders();
        scope.annotate_ctx.trait_ctx.assoc_type_bindings.clear();

        // Set up type parameters for resolving generic associated types
        if let Some(type_args) = receiver_type_args {
            for (name, idx) in &type_param_entries {
                let i = *idx as usize;
                if i < type_args.len() {
                    Self::bind_type_param(
                        &mut scope,
                        param_decl(&header.type_params, name),
                        name,
                        *idx,
                        type_args[i],
                    );
                }
            }
            // A parameter nested in a target argument (`T` in `impl<T> Peek for
            // Listed<Option<T>>`) is what matching the target binds.
            if blanket_name.is_none() {
                let filled = scope
                    .tysys
                    .type_table
                    .borrow_mut()
                    .impl_slots(impl_ref.0, type_args);
                Self::bind_from_slots(&mut scope, header, &param_slots, impl_ref.0, &filled);
            }
            // For variadic pack params (..T in impl<..T> Trait for [..T]),
            // map the pack to a TypePack so that the method body can reference it.
            if let Some((pack_name, pack_idx)) = &variadic_pack_entry {
                let pack_type = scope
                    .tysys
                    .type_table
                    .borrow_mut()
                    .make_tuple(type_args.to_vec());
                Self::bind_type_param(
                    &mut scope,
                    param_decl(&header.type_params, pack_name),
                    pack_name,
                    *pack_idx,
                    pack_type,
                );
            }
        }

        // For blanket impls where impl_ty is a free type parameter, at the slot
        // the impl gave it. That is 0 only when the receiver is the first
        // parameter written: `impl<A, T: Holder<Item = A>> Trait for T` puts it
        // at 1, and binding it at 0 leaves the target itself unsubstituted.
        // Finding the slot is what asks whether there is one — an effect or
        // `fn`-bound parameter holds none, and binding such a name to slot 0
        // would claim another parameter's.
        if let Some(ref name) = blanket_name
            && !scope.annotate_ctx.trait_ctx.type_params.contains_key(name)
            && let Some(slot) = header
                .type_params
                .iter()
                .filter(|p| p.is_real_type_param())
                .position(|p| &p.name == name)
        {
            let slot = slot as u32;
            // With no receiver type to fill the slot, the parameter at it stands
            // for itself.
            let bound = match receiver_type_id {
                Some(recv_id) => recv_id,
                None => scope.tysys.blanket_param_slot(impl_ref.0, name),
            };
            Self::bind_type_param(
                &mut scope,
                param_decl(&header.type_params, name),
                name,
                slot,
                bound,
            );
            // The slots its bounds project from the receiver (`X` in
            // `impl<T: Left<Out = X>, X> Tr for T`) bind as a head impl's do.
            let mut slots = Self::frame_slots(&scope, impl_ref.0);
            scope
                .tysys
                .type_table
                .borrow_mut()
                .project_impl_slots(impl_ref.0, &mut slots);
            Self::bind_from_slots(&mut scope, header, &param_slots, impl_ref.0, &slots);
        }

        // A parameter only the trait reference names, or only a projection in
        // the target (`G`, `E` in `impl<G: Back, E> Shown<G> for G::Of<E>`),
        // is bound by the arguments the call names, or by a receiver that is
        // that projection off the caller's own parameter (`G::Of<f32>`).
        let targets_projection = scope
            .tysys
            .type_table
            .borrow()
            .impl_targets_projection(impl_ref.0);
        if let Some(receiver) = receiver_type_id
            && (asked.is_some() || targets_projection)
        {
            let mut slots = Self::frame_slots(&scope, impl_ref.0);
            scope.tysys.type_table.borrow_mut().bind_impl_slots_asked(
                impl_ref.0,
                asked.unwrap_or_default(),
                receiver,
                &mut slots,
            );
            Self::bind_from_slots(&mut scope, header, &param_slots, impl_ref.0, &slots);
        }

        // One the call names none for (`T` in `impl<T> Tr<T> for X`) is the
        // call's to infer, as a method's own parameter is.
        let bound = Self::frame_slots(&scope, impl_ref.0);
        let inferred_impl_slots = scope.mint_trait_arg_slots(impl_ref.0, &bound);
        scope.settle_open_slots_by_sole_impl(impl_ref.0, &bound, &inferred_impl_slots);
        for (slot, &var) in &inferred_impl_slots {
            let name = param_slots
                .name_of(slot.index)
                .expect("a trait-argument slot is one of its block's parameters");
            let param = header.type_params.iter().find(|p| p.name == name);
            Self::bind_type_param(&mut scope, param, name, slot.index, var);
        }
        // A blanket keys its instance by its parameters in order already.
        let keyed_by_slots = !is_blanket_type_param
            && (targets_projection
                || scope
                    .tysys
                    .type_table
                    .borrow()
                    .impl_trait_sets_params(impl_ref.0));
        let impl_slot_args = if keyed_by_slots {
            impl_args_in_slot_order(
                impl_ref.0,
                param_slots.count(),
                &Self::frame_slots(&scope, impl_ref.0),
                receiver_type_args.unwrap_or_default(),
            )
            // A block the arguments leave partly unbound keys no instance,
            // and its call reports the unmet bound at WIR build.
            .unwrap_or_default()
        } else {
            Vec::new()
        };

        // The receiver's type arguments, aligned to the impl's slots per its
        // shape (generic, ref, blanket, variadic) — which a flat positional
        // list cannot express. Method-level slots stay abstract: inference
        // solves them at the call site.
        let impl_slots = Self::frame_slots(&scope, impl_ref.0);
        // The same frame under the names the block wrote, which is what a
        // parameter default naming one (`v: T = T::default()`) spells. Taken
        // before the method's own parameters join the frame: those are still
        // abstract here, and the call site binds them.
        let impl_type_bindings: Vec<DefaultTypeBinding> = scope
            .annotate_ctx
            .trait_ctx
            .type_params
            .iter()
            .map(|(name, binder)| DefaultTypeBinding {
                param: ParamRef::of(impl_ref.0, name),
                // The frame holds a pack as the pack it was declared as, so
                // there is nothing left to mint: it carries over as it stands.
                settled: SettledAs::Type(binder.type_id),
            })
            .collect();
        // A binding naming a type private to the declaring module (`type Iter
        // = TreeSetIter<T>`) means what the block wrote, not what the caller's
        // perspective can see (issue #1416) — which is why the decl pass, not
        // this query, resolved it.
        let signatures = Rc::clone(&scope.tysys.signatures);
        let impl_sig = signatures
            .impl_sig(impl_ref.0)
            .instantiate_slots(&scope.tysys.type_table, &impl_slots);
        scope
            .annotate_ctx
            .trait_ctx
            .assoc_type_bindings
            .resolved
            .extend(
                impl_sig
                    .associated_types
                    .iter()
                    .map(|(n, &t)| (n.clone(), t)),
            );

        // The block names the receiver — not the letter, which another blanket
        // of the same trait may also spell.
        let blanket_binder = is_blanket_type_param.then(|| {
            FqTypeName::binder_of(
                scope.tysys.resolutions.defs(),
                impl_ref.0,
                &impl_struct_name,
            )
        });

        let is_blanket_ref_impl = is_blanket_ref_impl(header);
        let ref_impl_target = match &header.ty {
            Type::Reference(inner) | Type::MutReference(inner) if !is_blanket_ref_impl => {
                Some(scope.resolve_type(inner))
            }
            _ => None,
        };

        // The method's canonical signature comes from the decl pass; only the
        // impl's trait reference comes off the header.
        let method_sig = header
            .methods
            .iter()
            .find(|m| m.name == method_name)
            .map(|m| {
                scope
                    .tysys
                    .signatures
                    .method_sig(m.def)
                    .expect("the decl pass records every impl-declared method's signature")
                    .clone()
            });
        // A header whose trait reaches no declaration implements none, so it
        // contributes no trait method. The index still holds it under the
        // spelling it wrote, which is how an erroneous block reaches a lookup.
        let Some(trait_decl) = signatures.impl_sig(impl_ref.0).trait_decl else {
            return found_traits;
        };
        let trait_args = impl_sig.trait_type_args;
        // `Self` in the trait's frame is the block's target. A lookup among
        // the impls for a reference hands over the referent.
        let self_type_id = receiver_type_id.map(|referent| {
            let mut tt = scope.tysys.type_table.borrow_mut();
            match &header.ty {
                Type::Reference(_) => tt.make_ref(referent),
                Type::MutReference(_) => tt.make_mut_ref(referent),
                _ => referent,
            }
        });
        let trait_name_of_impl = scope
            .tysys
            .trait_env
            .fq_trait_of_impl(header, &scope.tysys.resolutions)
            .expect("a header carrying a trait declaration names it");

        let mut method_found = false;
        if let Some(method_sig) = method_sig {
            // `Self` needs no special handling: the canonical frame bound it
            // to the impl target, so filling the slots with the receiver's
            // arguments yields the concrete receiver. The impl's effect
            // parameters are the receiver's rows at the same places.
            let effect_binding = scope
                .tysys
                .type_table
                .borrow()
                .impl_effect_binding(impl_ref.0, receiver_type_args.unwrap_or(&[]));
            let instantiated = method_sig.instantiate_received(
                &scope.tysys.type_table,
                &impl_slots,
                &SlotProjections::default(),
                &effect_binding,
            );

            found_traits.push(TraitMethodMatch {
                trait_name: trait_name_of_impl.clone(),
                trait_decl,
                trait_args: trait_args.clone(),
                method_info: MethodInfo {
                    impl_type_bindings: impl_type_bindings.clone(),
                    method_def: Some(method_sig.def),
                    impl_block: Some(impl_ref.0),
                    impl_module: Some(impl_module_source.clone()),
                    from_concrete_impl: impl_is_concrete,
                    inferred_impl_slots: inferred_impl_slots.clone(),
                    impl_slot_args: impl_slot_args.clone(),
                    trait_args: trait_args.clone(),
                    ..MethodInfo::of_sig(&method_sig, instantiated)
                },
                impl_module_source: impl_module_source.clone(),
                blanket_binder: blanket_binder.clone(),
                impl_struct_fq: impl_struct_fq.clone(),
                is_blanket_ref_impl,
                tie_behind_referent: Vec::new(),
                ref_impl_target,
            });
            method_found = true;
        }

        if !method_found {
            // The block's own trait, by declaration: a second trait of that
            // spelling in this frame would otherwise supply the default body,
            // its module, and the slots it is instantiated in.
            let declaring = scope.tysys.trait_sig_of(&trait_decl);
            if let Some(default_method) = declaring
                .and_then(|sig| sig.method(method_name))
                .filter(|m| m.is_inherited())
                .cloned()
            {
                let mut declaring_args = vec![self_type_id.unwrap_or(TypeTable::UNKNOWN)];
                declaring_args.extend(trait_args.iter().copied());
                let tt = &scope.tysys.type_table;
                // `Self::X` is what this block binds, which a receiver still
                // holding a variable cannot be asked for by its type.
                let own_assoc = impl_sig
                    .associated_types
                    .iter()
                    .map(|(name, &ty)| ProjectionAnswer::at_any(trait_decl, name.clone(), ty))
                    .collect();
                let instantiated = default_method.sig.instantiate_received(
                    tt,
                    &default_method
                        .sig
                        .call_slots(tt, None, &declaring_args, &[]),
                    &SlotProjections::from_iter([(TypeParamId::trait_self(trait_decl), own_assoc)]),
                    &EffectRows::default(),
                );

                found_traits.push(TraitMethodMatch {
                    trait_name: trait_name_of_impl,
                    trait_decl,
                    trait_args: trait_args.clone(),
                    method_info: MethodInfo {
                        impl_type_bindings,
                        impl_block: Some(impl_ref.0),
                        impl_module: Some(impl_module_source.clone()),
                        from_concrete_impl: impl_is_concrete,
                        inferred_impl_slots,
                        impl_slot_args,
                        trait_args: trait_args.clone(),
                        ..MethodInfo::of_sig(&default_method.sig, instantiated)
                    },
                    impl_module_source,
                    blanket_binder,
                    impl_struct_fq,
                    is_blanket_ref_impl,
                    tie_behind_referent: Vec::new(),
                    ref_impl_target,
                });
            }
        }

        // Trait context is auto-restored on drop(scope).
        drop(scope);

        found_traits
    }

    /// Make the reports `ties` of a selection among `found` that chose none,
    /// or leave them on the matches where every one is a reference blanket's
    /// `&self` method: those answer only where the referent has no method of
    /// the name, and the selection fails only there.
    fn report_tie_where_it_answers(&self, found: &mut [TraitMethodMatch], ties: Vec<TypeError>) {
        if found.iter().all(TraitMethodMatch::answers_behind_referent) {
            for m in found {
                m.tie_behind_referent.extend(ties.iter().cloned());
            }
        } else {
            for tie in ties {
                let _ = self.emit(tie);
            }
        }
    }

    /// Report a tie the order left among one trait's impls
    /// (`docs/wep-2026-09-01-trait-resolution.md`), naming value blankets by
    /// their bounds and every other impl, a variadic one included, by its header.
    pub(super) fn report_tied_impls(
        &self,
        tied: &[Option<DefId>],
        trait_: &FqTraitName,
        receiver: TypeId,
        span: Span,
    ) {
        for error in self.tysys.tied_impl_errors(tied, trait_, receiver, span) {
            let _ = self.emit(error);
        }
    }

    /// Trait `decl` at `args`, its holes settled as far as they are: the
    /// instance a tie reaches, which names what an impl ending it writes.
    pub(super) fn trait_at(&self, decl: DefId, args: &[TypeId]) -> FqTraitName {
        let args = self.apply_infer_holes_each(args);
        self.tysys
            .type_table
            .borrow()
            .trait_ref_name(&TraitRef { decl, args })
    }

    /// The tie of the impls of one trait that each leave a slot to the call
    /// and all admit its arguments (`impl<T: A> Put<T> for X` beside
    /// `impl<T: B> Put<T> for X`), naming the trait at what the call passes.
    fn impls_tied_at_call(
        &self,
        found: &[TraitMethodMatch],
        tied: &[usize],
        receiver: TypeId,
        span: Span,
    ) -> TypeError {
        let blocks: Vec<DefId> = tied
            .iter()
            .map(|&i| slot_leaving_block(&found[i]))
            .collect();
        let receiver = self.tysys.type_id_to_string(receiver);
        self.blocks_tied(&blocks, &found[tied[0]].trait_args, &receiver, span)
    }

    /// Report impl `blocks` of one trait, each leaving a slot to the call, as
    /// all reaching it at `trait_args` on `receiver`.
    pub(super) fn report_blocks_tied(
        &self,
        blocks: &[DefId],
        trait_args: &[TypeId],
        receiver: &str,
        span: Span,
    ) {
        let _ = self.emit(self.blocks_tied(blocks, trait_args, receiver, span));
    }

    fn blocks_tied(
        &self,
        blocks: &[DefId],
        trait_args: &[TypeId],
        receiver: &str,
        span: Span,
    ) -> TypeError {
        let env = Arc::clone(&self.tysys.trait_env);
        let decl = env.impl_headers[&blocks[0]]
            .trait_def()
            .expect("a tied block implements a resolved trait");
        TypeError::AmbiguousHeadImpls {
            trait_name: self.trait_at(decl, trait_args).to_display(),
            receiver: receiver.to_string(),
            headers: blocks
                .iter()
                .map(|block| header_as_written(&env.impl_headers[block]))
                .collect(),
            span,
        }
    }

    /// What the order says about this call (`docs/wep-2026-09-01-trait-resolution.md`).
    /// `None` only where the lowering cannot say the receiver, and no impl can
    /// be written for such a shape either — which `select_trait_match` asserts.
    fn order_for_call(
        &self,
        type_key: &ImplTargetKey,
        receiver_type_id: Option<TypeId>,
        method_name: &str,
        required_trait: Option<&RequiredTrait>,
    ) -> Option<Ordered> {
        let (ordered, commitment) =
            self.ask_order(type_key, receiver_type_id, method_name, required_trait)?;
        if let Some(commitment) = commitment {
            self.infer_holes.require(Obligation::Selection(commitment));
        }
        Some(ordered)
    }

    /// [`Self::order_for_call`] for a site that only asks, owing nothing.
    fn ask_order(
        &self,
        type_key: &ImplTargetKey,
        receiver_type_id: Option<TypeId>,
        method_name: &str,
        required_trait: Option<&RequiredTrait>,
    ) -> Option<(Ordered, Option<Commitment>)> {
        let bridge = self.tysys.solver.as_ref()?.borrow();
        let required = match required_trait.map(|r| r.decl) {
            Some(Resolution::Def(def)) => Some(def),
            // A qualified trait that resolved to nothing is already reported.
            Some(Resolution::Binder(_) | Resolution::Projection(_) | Resolution::Unresolved) => {
                return None;
            }
            None => None,
        };
        // A reference receiver arrives peeled, its `&` carried by `type_key`.
        // The order reads the reference as a level of the receiver's chain, so
        // it has to be put back.
        let through_ref = type_key.ref_kind().map(|kind| kind == RefKind::Mut);
        bridge.select(
            &self.tysys,
            &self.annotate_ctx,
            self.frame_module(),
            self.apply_infer_holes(receiver_type_id?),
            through_ref,
            method_name,
            required,
            required_trait
                .and_then(|r| r.args.as_deref())
                .unwrap_or_default(),
        )
    }

    /// Whether which impl answers `method_name` on `receiver` waits on a
    /// variable the receiver holds.
    pub(super) fn selection_undecided(
        &self,
        receiver: TypeId,
        method_name: &str,
        required_trait: Option<&RequiredTrait>,
    ) -> bool {
        self.undecided_impls(receiver, method_name, required_trait)
            .is_some()
    }

    /// The impls that may answer `method_name` on `receiver`, where which one
    /// does waits on a variable the receiver holds.
    pub(super) fn undecided_impls(
        &self,
        receiver: TypeId,
        method_name: &str,
        required_trait: Option<&RequiredTrait>,
    ) -> Option<Vec<Option<DefId>>> {
        match self
            .ask_order(
                &self.impl_target_of(receiver),
                Some(receiver),
                method_name,
                required_trait,
            )?
            .0
        {
            Ordered::Undecided(live) => Some(live),
            Ordered::One(_)
            | Ordered::Nothing
            | Ordered::OutOfScope { .. }
            | Ordered::AmbiguousTraits(_)
            | Ordered::AmbiguousBlankets(_)
            | Ordered::Overloaded(_)
            | Ordered::Duplicated(_) => None,
        }
    }

    /// The winner among the matches the order named: the call's arguments
    /// choose within one trait's overload set (WEP 2026-07-31), and the first
    /// match wins otherwise.
    fn select_trait_match(
        &mut self,
        mut found_traits: Vec<TraitMethodMatch>,
        method_name: &str,
        receiver: Option<TypeId>,
        span: Span,
        probe: Option<ArgSource<'_, '_>>,
    ) -> TraitLookup {
        // The overload set is the concrete candidates of one declaration, or
        // its blankets where no concrete impl answers: a blanket has lost to
        // every concrete impl already. Distinct traits never form one.
        let mut concrete: Vec<usize> = found_traits
            .iter()
            .enumerate()
            .filter(|(_, m)| m.blanket_binder.is_none())
            .map(|(i, _)| i)
            .collect();
        if concrete.is_empty() {
            concrete = (0..found_traits.len()).collect();
        }
        let mut classes: Vec<ArgClass> = Vec::new();
        if let Some(mut probe) = probe
            && concrete.len() > 1
            && concrete
                .iter()
                .all(|&i| found_traits[i].trait_decl == found_traits[concrete[0]].trait_decl)
            && concrete
                .iter()
                .any(|&i| found_traits[i].trait_args != found_traits[concrete[0]].trait_args)
        {
            // The overload set is what makes classification worth its cost, so
            // the arguments are synthesized here and nowhere earlier.
            classes = (0..probe.len()).map(|i| probe.class(self, i)).collect();
            // A candidate the call cannot fill at all is the arity error's to
            // report, not selection's, so it is not counted as a rejection.
            let applicable: Vec<usize> = concrete
                .iter()
                .copied()
                .filter(|&i| classes.len() <= found_traits[i].method_info.param_types.len())
                .collect();
            let mut admitted: Vec<usize> = applicable
                .iter()
                .copied()
                .filter(|&i| {
                    classes
                        .iter()
                        .zip(found_traits[i].method_info.param_types.iter())
                        .all(|(class, &param)| self.class_admits(param, class))
                })
                .collect();
            if let Some(expected) = probe.expected() {
                self.narrow_to_expected_return(&mut admitted, expected, |&i| {
                    found_traits[i].method_info.return_type
                });
            }
            self.narrow_by_function_rows(&mut admitted, &classes, |&i, position| {
                found_traits[i]
                    .method_info
                    .param_types
                    .get(position)
                    .copied()
            });
            // An impl writing the trait's arguments defines the function the
            // call names; one leaving a slot to the call only covers it.
            let writes_trait_args =
                |i: &usize| found_traits[*i].method_info.inferred_impl_slots.is_empty();
            if admitted.iter().any(writes_trait_args) {
                if !classes.iter().any(ArgClass::leaves_width_open) {
                    admitted.retain(writes_trait_args);
                }
            } else if let ([_, _, ..], Some(receiver)) = (admitted.as_slice(), receiver) {
                for &i in &admitted {
                    self.settle_slots_from_classes(&found_traits[i], &classes);
                }
                narrow_to_reaching(&mut admitted, |&i| {
                    let found = &found_traits[i];
                    let block = slot_leaving_block(found);
                    let mut slots =
                        self.receiver_slots(block, &found.method_info.impl_slot_args, receiver);
                    slots.extend(&found.method_info.inferred_impl_slots);
                    self.slot_bounds_hold(block, &slots)
                });
                // Two impls each leaving a slot to the call cover the same
                // function where both bounds hold, and no argument can tell
                // them apart.
                if let [first, _, ..] = admitted.as_slice() {
                    let tie = self.impls_tied_at_call(&found_traits, &admitted, receiver, span);
                    self.report_tie_where_it_answers(&mut found_traits, vec![tie]);
                    return TraitLookup::Found(Box::new(found_traits.swap_remove(*first)));
                }
            }
            // Unique-or-error: exactly one admitted candidate wins. No ranking
            // — a literal admits every numeric width, so it never selects
            // between them. Several leave the set for the ambiguity report; none
            // is not ambiguity at all, and reports separately.
            match admitted.as_slice() {
                [winner] => {
                    let m = found_traits.swap_remove(*winner);
                    found_traits = vec![m];
                }
                [] if !applicable.is_empty() => {
                    let none =
                        self.no_admitted_overload(&found_traits, method_name, &classes, span);
                    self.report_tie_where_it_answers(&mut found_traits, Vec::from_iter(none));
                    return TraitLookup::first_of(found_traits);
                }
                [_, _, ..] if self.ties_on_closure_rows(&found_traits, &admitted, &classes) => {
                    return self.await_closure_row(&found_traits, &admitted);
                }
                [_, _, ..] => {
                    // What the report names, and what stands in for the
                    // call, are the candidates the arguments admit.
                    found_traits = found_traits
                        .into_iter()
                        .enumerate()
                        .filter_map(|(i, found)| admitted.contains(&i).then_some(found))
                        .collect();
                }
                [] => {}
            }
        }

        let tie = self.trait_argument_ambiguity(&found_traits, method_name, &classes, span);
        self.report_tie_where_it_answers(&mut found_traits, Vec::from_iter(tie));
        // Still return a winner: reporting and then claiming the method is
        // missing would stack a second, wrong diagnostic on the same call.
        TraitLookup::first_of(found_traits)
    }

    /// Whether the `admitted` candidates differ only in the rows of the
    /// function types they take where the argument is a closure: its body's
    /// row selects among them once it is walked, so the call waits for it.
    fn ties_on_closure_rows(
        &self,
        found_traits: &[TraitMethodMatch],
        admitted: &[usize],
        classes: &[ArgClass],
    ) -> bool {
        let mut closure_decides = false;
        for (position, class) in classes.iter().enumerate() {
            let params: Vec<Option<TypeId>> = admitted
                .iter()
                .map(|&i| {
                    found_traits[i]
                        .method_info
                        .param_types
                        .get(position)
                        .copied()
                })
                .collect();
            match self.agreement(&params) {
                Agreement::Same(_) => {}
                Agreement::RowOnly(_) if *class == ArgClass::Opaque(OpaqueReason::Closure) => {
                    closure_decides = true;
                }
                Agreement::RowOnly(_) | Agreement::Differ => return false,
            }
        }
        closure_decides
    }

    /// The selection a call tied on a closure's row waits for: the `admitted`
    /// blocks, and what their trait arguments agree on, so the closure is
    /// typed by the shape every candidate gives it.
    fn await_closure_row(
        &self,
        found_traits: &[TraitMethodMatch],
        admitted: &[usize],
    ) -> TraitLookup {
        let arity = found_traits[admitted[0]].trait_args.len();
        let trait_args = (0..arity)
            .map(|position| {
                let args: Vec<Option<TypeId>> = admitted
                    .iter()
                    .map(|&i| found_traits[i].trait_args.get(position).copied())
                    .collect();
                match self.agreement(&args) {
                    Agreement::Same(arg) => Some(arg),
                    Agreement::RowOnly(shape) => {
                        let mut tt = self.tysys.type_table.borrow_mut();
                        let row = vec![tt.mint_effect_var()];
                        Some(tt.make_function_with_mut(
                            shape.is_mut,
                            shape.params,
                            shape.return_type,
                            row,
                        ))
                    }
                    Agreement::Differ => None,
                }
            })
            .collect();
        TraitLookup::AwaitsClosureRow {
            live: admitted
                .iter()
                .map(|&i| found_traits[i].method_info.impl_block)
                .collect(),
            trait_args,
        }
    }

    /// What `types` agree on: all one type, function types differing only in
    /// their rows, or nothing.
    fn agreement(&self, types: &[Option<TypeId>]) -> Agreement {
        let Some(&Some(first)) = types.first() else {
            return Agreement::Differ;
        };
        if types.iter().all(|&ty| ty == Some(first)) {
            return Agreement::Same(first);
        }
        let tt = self.tysys.type_table.borrow();
        let shape = |ty: Option<TypeId>| {
            let ResolvedType::Function {
                is_mut,
                params,
                return_type,
                ..
            } = tt.get(ty?)
            else {
                return None;
            };
            Some(FunctionShape {
                is_mut: *is_mut,
                params: params.clone(),
                return_type: *return_type,
            })
        };
        match shape(Some(first)) {
            Some(first) if types.iter().all(|&ty| shape(ty).as_ref() == Some(&first)) => {
                Agreement::RowOnly(first)
            }
            Some(_) | None => Agreement::Differ,
        }
    }

    /// One trait implemented for a receiver at two argument lists leaves the
    /// method name pointing at two signatures, and nothing downstream can choose:
    /// arguments are elaborated *against* the chosen signature. Operators do not
    /// come through here —
    /// [`Self::find_indexing_trait_impl`] and friends pick by operand type, which
    /// is how `List<T>` carries two `IndexValue` impls. `classes` is what each
    /// argument contributed, so the message can name the one that gave selection
    /// nothing to work with.
    fn trait_argument_ambiguity(
        &self,
        found_traits: &[TraitMethodMatch],
        method_name: &str,
        classes: &[ArgClass],
        span: Span,
    ) -> Option<TypeError> {
        Some(TypeError::AmbiguousTraitArguments {
            method: method_name.to_string(),
            traits: Self::overload_spellings(found_traits)?,
            arguments: self.tysys.describe_arg_classes(classes),
            form: OverloadedCallForm::Receiver,
            span,
        })
    }

    /// The other end of the same rule: every argument list of the overload set
    /// rejected the arguments. A class only ever over-approximates, so no
    /// candidate admitting it means no candidate can accept it — and telling the
    /// caller to annotate an already-pinned argument would be wrong advice.
    fn no_admitted_overload(
        &self,
        found_traits: &[TraitMethodMatch],
        method_name: &str,
        classes: &[ArgClass],
        span: Span,
    ) -> Option<TypeError> {
        Some(TypeError::NoMatchingOverload {
            method: method_name.to_string(),
            traits: Self::overload_spellings(found_traits)?,
            arguments: self.tysys.describe_arg_classes(classes),
            span,
        })
    }

    /// The competing spellings of one declaration's overload set, in candidate
    /// order, or `None` when the candidates are not an overload set.
    fn overload_spellings(found_traits: &[TraitMethodMatch]) -> Option<Vec<String>> {
        let first = found_traits.first()?;
        let rivals: Vec<&TraitMethodMatch> = found_traits
            .iter()
            .filter(|m| m.trait_decl == first.trait_decl && m.trait_args != first.trait_args)
            .collect();
        if rivals.is_empty() {
            return None;
        }
        let mut traits: Vec<String> = std::iter::once(first)
            .chain(rivals)
            .map(|m| m.trait_name.to_display())
            .collect();
        traits.dedup();
        Some(traits)
    }

    /// Two *different* traits declaring one method name for one receiver. The
    /// candidates share no contract, so there is nothing to select on; the
    /// call must name the trait (`Alpha::describe(&x)`). Reported where it is
    /// called, matching the bounds path's `AmbiguousTraitMethod` — the same
    /// rule, so the shape a collision arrives in does not change the answer
    /// (WEP 2026-07-31).
    fn cross_trait_ambiguity(
        &self,
        found_traits: &[TraitMethodMatch],
        method_name: &str,
        span: Span,
    ) -> TypeError {
        // Named on declarations, so two same-named traits from different
        // modules still collide even though their spellings agree — identity is
        // the declaration, not the name.
        let seen: IndexSet<DefId> = found_traits.iter().map(|m| m.trait_decl).collect();
        assert!(
            seen.len() > 1,
            "the order tied {} trait(s) declaring `{method_name}`",
            seen.len()
        );
        // Same-named declarations are qualified by their declaring module —
        // a bare `'Kind' and 'Kind'` names nothing the user can act on.
        let defs = self.tysys.resolutions.defs();
        let mut bases: Vec<String> = seen
            .iter()
            .map(|d| {
                let name = defs.name(*d);
                if seen.iter().filter(|o| defs.name(**o) == name).count() > 1 {
                    format!("{name} (from \"{}\")", defs.module(*d))
                } else {
                    name.to_string()
                }
            })
            .collect();
        bases.sort();
        bases.dedup();
        TypeError::AmbiguousTraitMethod {
            method: method_name.to_string(),
            traits: bases,
            span,
        }
    }

    /// Run an indexing-trait lookup on `base_type_id`, falling back to the
    /// receiver's newtype base `lookup_type_id` only when it actually differs.
    /// For a non-newtype receiver the base equals the primary, so the scan
    /// runs once on every `a[i]`.
    ///
    /// The matched receiver's `TypeId` comes back with the hit, so the caller
    /// names the dispatched method after the type whose impl actually matched.
    pub(super) fn index_lookup_or_newtype_base<T>(
        &mut self,
        base_type_id: TypeId,
        lookup_type_id: TypeId,
        mut lookup: impl FnMut(&mut Self, TypeId) -> Option<T>,
    ) -> Option<(T, TypeId)> {
        if let Some(found) = lookup(self, base_type_id) {
            return Some((found, base_type_id));
        }
        if lookup_type_id != base_type_id {
            return lookup(self, lookup_type_id).map(|found| (found, lookup_type_id));
        }
        None
    }

    /// Refuse an indexing impl whose `Output` differs from the one another
    /// indexing trait names on its target at its key, the target's own impl or
    /// the one a newtype target inherits: a subscript takes whichever trait its
    /// access needs, so they must agree on the element.
    pub(super) fn enforce_index_outputs_agree(&self, impl_block: &ast::ImplBlock) {
        let output_traits = KeyedAccess::Either.serving();
        let def = self.tysys.def_at(impl_block.id);
        let sig = self.tysys.signatures.impl_sig(def).clone();
        let Some(position) = output_traits.iter().position(|&(item, _)| {
            sig.trait_decl.is_some() && sig.trait_decl == self.tysys.compiler_trait_def(item)
        }) else {
            return;
        };
        let item = output_traits[position].0;
        let [key] = sig.trait_type_args[..] else {
            return;
        };
        let Some(&output) = sig.associated_types.get("Output") else {
            return;
        };
        let target = self.tysys.type_table.borrow().impl_target_whole(def);
        let inherited_from = self.tysys.newtype_base_lookup(target);
        for (at, &(other, _)) in output_traits.iter().enumerate() {
            if at == position {
                continue;
            }
            // This impl and one of `theirs` meet where `on`, the target as
            // that impl names it, and their target take one instance, at one
            // key: there both bounds must hold for the outputs to clash.
            let meet = |on: TypeId, [their_target, their_key, _]: [TypeId; 3]| {
                let mut tt = self.tysys.type_table.borrow_mut();
                tt.meet([on, key], [their_target, their_key])
            };
            let at_meet =
                |meet: &Meet, ty: TypeId| self.tysys.type_table.borrow_mut().at_meet(meet, ty);
            // Each impl of an overlapping pair meets the other, so the pair is
            // reported once, at the impl of the trait listed later. An impl a
            // newtype inherits knows no newtype, so it is reported here.
            let clash = |on: TypeId, theirs: &[(DefId, [TypeId; 3])]| {
                theirs
                    .iter()
                    .find(|&&(block, head @ [_, _, their_output])| {
                        let Some(meet) = meet(on, head) else {
                            return false;
                        };
                        !self
                            .tysys
                            .type_table
                            .borrow_mut()
                            .one_at(&meet, output, their_output)
                            && self.bounds_hold_at(def, &meet, Unsettled::MayHold)
                            && self.bounds_hold_at(block, &meet, Unsettled::MayHold)
                    })
                    .map(|&(_, head)| head)
            };
            let own = self.index_impl_heads(target, other);
            // A newtype's own impl answering every instance and key where this
            // impl and the inherited one meet shadows the inherited one.
            let inherited: Vec<_> = if inherited_from == target {
                Vec::new()
            } else {
                self.index_impl_heads(inherited_from, other)
                    .into_iter()
                    .filter(|&(_, head)| {
                        let Some(meet) = meet(inherited_from, head) else {
                            return false;
                        };
                        let specific = [target, key].map(|ty| at_meet(&meet, ty));
                        !own.iter().any(|&(block, [own_target, own_key, _])| {
                            let mut tt = self.tysys.type_table.borrow_mut();
                            let general = [own_target, own_key];
                            let Some(meet) = tt.meet(general, specific) else {
                                return false;
                            };
                            let covers = tt.covers(general, specific);
                            drop(tt);
                            covers && self.bounds_hold_at(block, &meet, Unsettled::Fails)
                        })
                    })
                    .collect()
            };
            let found = match clash(target, &own) {
                Some(own) if at < position => Some(own),
                _ => clash(inherited_from, &inherited),
            };
            let Some([_, other_key, other_output]) = found else {
                continue;
            };
            let tt = self.tysys.type_table.borrow();
            let at_key = |item: CompilerItem, key: TypeId| {
                let trait_ = self
                    .tysys
                    .compiler_trait_def(item)
                    .expect("an indexing trait the lookup found is declared");
                format!(
                    "{}<{}>",
                    self.tysys.resolutions.defs().name(trait_),
                    tt.name(key)
                )
            };
            let error = TypeError::IndexOutputsDisagree {
                trait_name: at_key(item, key),
                type_name: tt.name(target),
                output: tt.name(output),
                other_trait: at_key(other, other_key),
                other_output: tt.name(other_output),
                span: impl_block.span,
            };
            drop(tt);
            let _ = self.emit(error);
        }
    }

    /// Whether the bounds of the impl `block` hold where its head meets
    /// another's, every parameter as the meet settles it. A parameter settled
    /// to a type that still names one is answered as `unsettled` says: under
    /// `MayHold` it may meet its bound at some instance.
    fn bounds_hold_at(&self, block: DefId, meet: &Meet, unsettled: Unsettled) -> bool {
        let mut slots = self
            .tysys
            .type_table
            .borrow_mut()
            .slots_at_meet(meet, block);
        if matches!(unsettled, Unsettled::MayHold) {
            let tt = self.tysys.type_table.borrow();
            slots.retain(|_, &mut ty| !tt.contains_type_param(ty));
        }
        self.tysys
            .unmet_slot_bound(&self.annotate_ctx, block, &slots, unsettled)
            .is_none()
    }

    /// The block and `[target, key, Output]` of each impl of the indexing
    /// trait `item` declared on `target`'s declaration, whatever instance it
    /// covers.
    fn index_impl_heads(&self, target: TypeId, item: CompilerItem) -> Vec<(DefId, [TypeId; 3])> {
        let Some(trait_) = self.tysys.compiler_trait_def(item) else {
            return Vec::new();
        };
        let tt = self.tysys.type_table.borrow();
        self.tysys
            .trait_env
            .all_impl_keys(&self.impl_target_of(target))
            .into_iter()
            .filter_map(|block| {
                let sig = self.tysys.signatures.impl_sig(block);
                match sig.trait_type_args[..] {
                    [key] if sig.trait_decl == Some(trait_) => Some((
                        block,
                        [
                            tt.impl_target_whole(block),
                            key,
                            *sig.associated_types.get("Output")?,
                        ],
                    )),
                    _ => None,
                }
            })
            .collect()
    }

    /// Find an `IndexRef` impl for a type. `expected_index_type` disambiguates
    /// overloaded impls (so a `Range` subscript does not match an `IndexRef<i32>`);
    /// `None` matches by container name alone.
    pub(super) fn find_index_trait_impl(
        &mut self,
        base_type_id: TypeId,
        expected_index_type: Option<TypeId>,
    ) -> Option<IndexingTraitInfo> {
        self.find_indexing_trait_impl(
            base_type_id,
            CompilerItem::IndexRef,
            "index_ref",
            expected_index_type,
        )
    }

    /// [`Self::find_index_trait_impl`] over `IndexRefMut`, for a `&mut` subscript.
    /// Its `Output: RefMut` bound is what declines a replace-on-assign element and
    /// sends the caller back to the shared lookup.
    pub(super) fn find_index_mut_trait_impl_as_ref(
        &mut self,
        base_type_id: TypeId,
        expected_index_type: Option<TypeId>,
    ) -> Option<IndexingTraitInfo> {
        self.find_indexing_trait_impl(
            base_type_id,
            CompilerItem::IndexRefMut,
            "index_ref_mut",
            expected_index_type,
        )
    }

    /// The `From<Array<E>>` impls a literal in a position of type
    /// `base_type_id` could coerce through (WEP 2026-08-24).
    ///
    /// `want_pair` is the literal's form: a `{ … }` literal admits only an `E`
    /// that is a two-element tuple, and a `[ … ]` literal prefers an `E` that
    /// is not one — which is what separates `Value`'s two impls. A target whose
    /// base is `Array<E>` itself answers with the identity: the array the
    /// compiler builds is already the result.
    pub(super) fn find_from_array_impls(
        &mut self,
        base_type_id: TypeId,
        want_pair: bool,
    ) -> Vec<FromArrayInfo> {
        let candidates = if let ResolvedType::BuiltinArray(element_type) =
            *self.tysys.type_table.borrow().get(base_type_id)
        {
            // No conversion runs for an `Array<E>` target, so the module and
            // trait name are never read; the array the literal builds is the
            // result.
            vec![FromArrayInfo {
                impl_def: None,
                element_type,
                array_type: base_type_id,
                impl_module_source: self.current_module_source.clone(),
                trait_name: self
                    .tysys
                    .type_table
                    .borrow()
                    .compiler_trait_fq(CompilerItem::From),
            }]
        } else {
            let Some(from_def) = self.tysys.compiler_trait_def(CompilerItem::From) else {
                return Vec::new();
            };
            self.find_arithmetic_trait_impls(base_type_id, from_def, "from", None)
                .into_iter()
                .filter_map(|info| {
                    let array_type = info.rhs_type?;
                    let ResolvedType::BuiltinArray(element_type) =
                        *self.tysys.type_table.borrow().get(array_type)
                    else {
                        return None;
                    };
                    Some(FromArrayInfo {
                        impl_def: Some(info.impl_def),
                        element_type,
                        array_type,
                        impl_module_source: info.impl_module_source,
                        trait_name: info.trait_name,
                    })
                })
                .collect()
        };

        let (pairs, plain): (Vec<_>, Vec<_>) = candidates
            .into_iter()
            .partition(|found| self.tysys.is_pair_type(found.element_type));
        if want_pair {
            return pairs;
        }
        // A sequence literal prefers the non-pair reading; the pair impls are
        // its only candidates when the type offers nothing else.
        if plain.is_empty() { pairs } else { plain }
    }

    /// Find an `IndexAssign` impl for a type, at `expected_index_type` where
    /// given.
    pub(super) fn find_index_assign_trait_impl(
        &mut self,
        base_type_id: TypeId,
        expected_index_type: Option<TypeId>,
    ) -> Option<IndexingTraitInfo> {
        self.find_indexing_trait_impl(
            base_type_id,
            CompilerItem::IndexAssign,
            "index_assign",
            expected_index_type,
        )
    }

    /// Find an `IndexSwap` impl for a type, at `expected_index_type` where
    /// given.
    pub(super) fn find_index_swap_trait_impl(
        &mut self,
        base_type_id: TypeId,
        expected_index_type: Option<TypeId>,
    ) -> Option<IndexingTraitInfo> {
        self.find_indexing_trait_impl(
            base_type_id,
            CompilerItem::IndexSwap,
            "index_swap",
            expected_index_type,
        )
    }

    /// The `method` of the impl `info` found, as a dispatch names it.
    pub(super) fn indexing_function_ref(
        &mut self,
        info: &IndexingTraitInfo,
        method: &str,
        span: Span,
    ) -> FunctionRef {
        if !info.tied_with.is_empty() {
            let blocks: Vec<DefId> = std::iter::once(info.impl_def)
                .chain(info.tied_with.iter().copied())
                .collect();
            let key: Vec<TypeId> = info.index_type.into_iter().collect();
            let container = self.tysys.type_id_to_string(info.container);
            self.report_blocks_tied(&blocks, &key, &container, span);
        }
        self.require_selected_impl_bounds(info.impl_def, info.container, span);
        self.defer_impl_bounds(
            info.impl_def,
            &info.trait_arg_slots,
            &info.trait_arg_slots,
            span,
            OwedBounds::All,
        );
        let name = MethodName::format_local(&info.receiver, Some(&info.trait_name), method);
        FunctionRef {
            module_source: info.impl_module_source.clone(),
            template: Some(self.tysys.signatures.declared_template(info.method_def)),
            monomorph_info: info
                .instance_args
                .clone()
                .map(|impl_type_args| MonomorphInfo {
                    generic_name: name.clone(),
                    impl_type_args,
                    method_type_args: vec![],
                    is_blanket: false,
                }),
            name,
            method_info: Some(LocalMethodName::new(
                info.receiver.clone(),
                Some(info.trait_name.clone()),
                method.to_string(),
            )),
        }
    }

    /// Find an `IndexValue` impl for a type. `expected_index_type` disambiguates
    /// overloaded impls; `None` matches by container name alone.
    pub(super) fn find_index_value_trait_impl(
        &mut self,
        base_type_id: TypeId,
        expected_index_type: Option<TypeId>,
    ) -> Option<IndexingTraitInfo> {
        self.find_indexing_trait_impl(
            base_type_id,
            CompilerItem::IndexValue,
            "index_value",
            expected_index_type,
        )
    }

    /// Every impl `access` on the container may dispatch to
    /// ([`KeyedAccess::serving`]).
    pub(super) fn index_key_candidates(
        &mut self,
        base_type_id: TypeId,
        access: KeyedAccess,
    ) -> Vec<KeyCandidate> {
        let mut found = Vec::new();
        for &(item, method) in access.serving() {
            let written = self.indexing_trait_impls(base_type_id, item, method, None);
            found.extend(written.into_iter().filter_map(|info| {
                Some(KeyCandidate {
                    key: Some(info.index_type?),
                    trait_name: info.trait_name,
                    method,
                })
            }));
            let open = self.open_indexing_trait_impls(base_type_id, item);
            found.extend(open.into_iter().map(|trait_name| KeyCandidate {
                key: None,
                trait_name,
                method,
            }));
        }
        found
    }

    /// The trait each impl of `item` on the container names, where the impl
    /// leaves its key to the subscript (`impl<I: Show> IndexValue<I> for T`).
    fn open_indexing_trait_impls(
        &mut self,
        base_type_id: TypeId,
        item: CompilerItem,
    ) -> Vec<FqTraitName> {
        let Some(trait_) = self.tysys.compiler_trait_def(item) else {
            return Vec::new();
        };
        let concrete_type_args = self
            .tysys
            .type_table
            .borrow()
            .nominal_type_args(base_type_id)
            .unwrap_or_default();
        self.collect_trait_impls(
            &self.impl_target_of(base_type_id),
            &concrete_type_args,
            trait_,
            |s, impl_ref, _| {
                let open = s
                    .tysys
                    .type_table
                    .borrow()
                    .impl_trait_sets_params(impl_ref.0);
                let reaches = concrete_type_args.is_empty()
                    || s.tysys.check_impl_block_bounds(
                        &s.annotate_ctx,
                        impl_ref.0,
                        Some(base_type_id),
                        Some(&concrete_type_args),
                        Unsettled::Fails,
                    );
                if !(open && reaches) {
                    return None;
                }
                let trait_env = Arc::clone(&s.tysys.trait_env);
                trait_env.fq_trait_of_impl(impl_header(&trait_env, impl_ref), &s.tysys.resolutions)
            },
        )
    }

    /// Find operator trait implementation
    pub(super) fn find_arithmetic_trait_impl(
        &mut self,
        base_type_id: TypeId,
        trait_: DefId,
        method_name: &str,
        rhs: Option<&ArgClass>,
    ) -> Option<ArithmeticTraitInfo> {
        let target = self.impl_target_of(base_type_id);
        self.find_operator_impl_on(&target, base_type_id, trait_, method_name, rhs)
    }

    /// The one impl of `trait_` indexed under `target` whose right-hand
    /// parameter admits `rhs`.
    pub(super) fn find_operator_impl_on(
        &mut self,
        target: &ImplTargetKey,
        receiver: TypeId,
        trait_: DefId,
        method_name: &str,
        rhs: Option<&ArgClass>,
    ) -> Option<ArithmeticTraitInfo> {
        let found = self.find_operator_impls_on(target, receiver, trait_, method_name, rhs);
        match found.as_slice() {
            [only] => Some(only.clone()),
            // Unique-or-error, as everywhere else: several admitted impls are
            // the caller's to report, with the span it holds.
            [] | [_, _, ..] => None,
        }
    }

    /// Every impl of `trait_name` on the receiver whose right-hand parameter
    /// admits `rhs` — the operator counterpart of argument-directed selection
    /// (WEP 2026-07-31). `rhs` is a *class*, not a type: at the point the
    /// coercion lookup runs, the right operand may still be a literal that has
    /// not been given a type yet, and a literal admits without selecting.
    pub(super) fn find_arithmetic_trait_impls(
        &mut self,
        base_type_id: TypeId,
        trait_: DefId,
        method_name: &str,
        rhs: Option<&ArgClass>,
    ) -> Vec<ArithmeticTraitInfo> {
        let target = self.impl_target_of(base_type_id);
        self.find_operator_impls_on(&target, base_type_id, trait_, method_name, rhs)
    }

    /// [`Self::find_arithmetic_trait_impls`] under an explicit key. A
    /// [`ImplTargetKey::Ref`] key asks the blocks written for the reference
    /// `receiver` itself, which answer only for the pointee they name.
    fn find_operator_impls_on(
        &mut self,
        target: &ImplTargetKey,
        receiver: TypeId,
        trait_: DefId,
        method_name: &str,
        rhs: Option<&ArgClass>,
    ) -> Vec<ArithmeticTraitInfo> {
        let pointee = target.ref_kind().map(|_| {
            self.tysys
                .pointee_of(receiver)
                .expect("a reference key is asked of a reference receiver")
        });
        let concrete_type_args: Vec<TypeId> = {
            let table = self.tysys.type_table.borrow();
            if let Some(pointee) = pointee {
                table.nominal_type_args(pointee).unwrap_or_default()
            } else if let Some(args) = target
                .decl()
                .and_then(|decl| table.args_at_decl(receiver, decl))
            {
                // A generic newtype's own impls bind its own arguments.
                args
            } else if let ResolvedType::Struct { type_args, .. }
            | ResolvedType::Variant { type_args, .. }
            | ResolvedType::Resource { type_args, .. }
            | ResolvedType::Tuple(type_args) = table.get(receiver)
            {
                type_args.clone()
            } else {
                Vec::new()
            }
        };

        let mut found = self.collect_trait_impls(
            target,
            &concrete_type_args,
            trait_,
            |s, impl_ref, impl_sig| {
                // Check trait bounds on type parameters (e.g., impl<T: Eq> Eq for List<T>).
                // Shared with `lookup_method_info_uncached` and
                // `find_trait_impl_for_type_with_args`, so a bound-checking
                // fix for any AST shape applies to every caller.
                let trait_env = Arc::clone(&s.tysys.trait_env);
                let header = impl_header(&trait_env, impl_ref);
                if !s.tysys.check_impl_block_bounds(
                    &s.annotate_ctx,
                    impl_ref.0,
                    Some(receiver),
                    Some(&concrete_type_args),
                    Unsettled::Fails,
                ) {
                    return None;
                }

                // The method's signature comes from the decl pass, resolved
                // in the impl's frame; instantiating it with the receiver's
                // type arguments is what the by-name re-resolution below used
                // to approximate.
                let mut slots = s
                    .tysys
                    .type_table
                    .borrow_mut()
                    .impl_slots(impl_ref.0, &concrete_type_args);
                if let Some(pointee) = pointee {
                    if !s
                        .tysys
                        .type_table
                        .borrow()
                        .impl_reaches_instance(impl_ref.0, receiver)
                    {
                        return None;
                    }
                    let binder = {
                        let table = s.tysys.type_table.borrow();
                        let referent = table
                            .ref_pointee(table.impl_target_whole(impl_ref.0))
                            .expect("a reference key's blocks target a reference");
                        table.type_param_id(referent)
                    };
                    if let Some(id) = binder {
                        slots = TypeArgMap::from_iter([(id, pointee)]);
                    }
                }

                let method_header = header.methods.iter().find(|m| m.name == method_name)?;
                let method_sig = s.tysys.signatures.method_sig(method_header.def)?;
                let self_kind = method_sig.self_kind;
                let rhs_index = usize::from(self_kind != ast::SelfKind::None);
                let rhs_type = method_sig
                    .decl
                    .instantiate_slots(&s.tysys.type_table, &slots)
                    .param_types
                    .get(rhs_index)
                    .copied();

                // The declared parameter is `&Rhs`; the operand is the
                // referent, so admissibility compares against that.
                if let Some(class) = rhs {
                    let declared = rhs_type.map(|t| s.tysys.through_ref(t));
                    if let Some(declared) = declared
                        && !s.class_admits(declared, class)
                    {
                        return None;
                    }
                }

                // A `&T` block's slots are not its target's arguments, which
                // `impl_sig` was filled from.
                let ref_sig = pointee.map(|_| {
                    s.tysys
                        .signatures
                        .impl_sig(impl_ref.0)
                        .instantiate_slots(&s.tysys.type_table, &slots)
                });
                let output_type = ref_sig
                    .as_ref()
                    .unwrap_or(impl_sig)
                    .associated_types
                    .get("Output")
                    .copied()
                    .unwrap_or(receiver);

                Some(ArithmeticTraitInfo {
                    impl_def: impl_ref.0,
                    output_type,
                    self_kind,
                    impl_module_source: header.module.clone(),
                    receiver: s.impl_receiver(header, receiver),
                    // The *full* spelling (`Add<Feet>`), not the operator's
                    // base name: it is what the mangled method name
                    // discriminates instantiations on, exactly as the indexing
                    // path records `IndexValue<i32>`.
                    trait_name: s
                        .tysys
                        .trait_env
                        .fq_trait_of_impl(header, &s.tysys.resolutions)?,
                    rhs_type,
                })
            },
        );
        if let Some(class) = rhs {
            self.tysys.retain_most_specific_rhs(&mut found, class);
        }
        found
    }

    /// Look up the type parameters of a function from its AST definition.
    pub(super) fn lookup_function_type_params(&self, callee: &CalleeRef) -> Vec<ast::GenericParam> {
        let callee_module = callee.module();
        let func_name = callee.name();
        let fn_type_params = &self.tysys.trait_env.function_type_params;
        // Entry-point callees are looked up in the current module's functions first.
        if callee_module.is_entry_point()
            && let Some(tps) =
                fn_type_params.get(&(self.current_module_source.clone(), func_name.to_string()))
        {
            return tps.clone();
        }
        if let Some(tps) = fn_type_params.get(&(callee_module.clone(), func_name.to_string())) {
            return tps.clone();
        }
        Vec::new()
    }

    /// Helper to find indexing trait implementations (Index, `IndexMut`, or `IndexAssign`)
    pub(super) fn find_indexing_trait_impl(
        &mut self,
        base_type_id: TypeId,
        item: CompilerItem,
        method_name: &str,
        expected_index_type: Option<TypeId>,
    ) -> Option<IndexingTraitInfo> {
        let base_type_id =
            self.answer_open_key(base_type_id, item, method_name, expected_index_type);
        let mut impls =
            self.indexing_trait_impls(base_type_id, item, method_name, expected_index_type);
        // An impl writing the key defines the function the subscript names;
        // one leaving it to the subscript only covers it.
        if let Some(written) = impls.iter().position(|i| i.trait_arg_slots.is_empty()) {
            return Some(impls.swap_remove(written));
        }
        narrow_to_reaching(&mut impls, |i| {
            self.slot_bounds_hold(i.impl_def, &i.trait_arg_slots)
        });
        let mut impls = impls.into_iter();
        let mut pick = impls.next()?;
        pick.tied_with = impls.map(|i| i.impl_def).collect();
        Some(pick)
    }

    /// The container a subscript at `key` reaches once the one impl of `item`
    /// it may dispatch to answers the receiver's open key argument, as a
    /// method call commits to the one impl its open receiver may reach.
    /// Where several may serve, the receiver stays open.
    fn answer_open_key(
        &mut self,
        container: TypeId,
        item: CompilerItem,
        method_name: &str,
        key: Option<TypeId>,
    ) -> TypeId {
        let Some(key) = key else {
            return container;
        };
        if !self.type_has_infer_hole(container) {
            return container;
        }
        let Some(required) = self.subscript_trait(item, key) else {
            return container;
        };
        let target = self.impl_target_of(container);
        let Some(Ordered::One(Some(def))) =
            self.order_for_call(&target, Some(container), method_name, Some(&required))
        else {
            return container;
        };
        let index_type = {
            let mut table = self.tysys.type_table.borrow_mut();
            let slots = table.impl_receiver_slots(def, container);
            let written = table.impl_trait_args(def).to_vec();
            let [index_type] = written[..] else {
                unreachable!("an indexing trait takes its key as its one argument");
            };
            table.substitute_type_params(index_type, &slots)
        };
        self.equate(key, index_type);
        self.apply_infer_holes(container)
    }

    /// The indexing trait `item` at `key`, as a subscript reaches a method
    /// through it.
    pub(super) fn subscript_trait(&self, item: CompilerItem, key: TypeId) -> Option<RequiredTrait> {
        let trait_ = self.tysys.compiler_trait_def(item)?;
        Some(RequiredTrait {
            decl: Resolution::Def(trait_),
            args: Some(vec![key]),
            display: self
                .tysys
                .type_table
                .borrow()
                .compiler_trait_name(item)
                .to_string(),
        })
    }

    /// Every indexing trait impl [`Self::find_indexing_trait_impl`] may pick
    /// from, in candidate order.
    fn indexing_trait_impls(
        &mut self,
        base_type_id: TypeId,
        item: CompilerItem,
        method_name: &str,
        expected_index_type: Option<TypeId>,
    ) -> Vec<IndexingTraitInfo> {
        let concrete_type_args = self
            .tysys
            .type_table
            .borrow()
            .nominal_type_args(base_type_id)
            .unwrap_or_default();

        let Some(trait_) = self.tysys.compiler_trait_def(item) else {
            return Vec::new();
        };
        self.collect_trait_impls(
            &self.impl_target_of(base_type_id),
            &concrete_type_args,
            trait_,
            |s, impl_ref, impl_sig| {
                // The trait's index-type argument (`List<i32>` in `impl
                // Index<List<i32>>`), returned for subscript coercion and used
                // to disambiguate overlapping impls when `expected_index_type`
                // is set.
                let trait_env = Arc::clone(&s.tysys.trait_env);
                let header = impl_header(&trait_env, impl_ref);
                // A slot only the key names (`I` in `impl<I> IndexValue<I> for
                // T`) is the key's to settle, so such a block answers only a
                // subscript whose key is known.
                let block = impl_ref.0;
                let slotted = s.tysys.type_table.borrow().impl_trait_sets_params(block);
                let (impl_sig, trait_arg_slots) = if slotted {
                    let key = expected_index_type?;
                    let mut table = s.tysys.type_table.borrow_mut();
                    let mut slots = table.impl_receiver_slots(block, base_type_id);
                    let written = table.impl_trait_args(block).to_vec();
                    table.bind_each_into(&written, &[key], &mut slots);
                    drop(table);
                    let settled = s
                        .tysys
                        .signatures
                        .impl_sig(block)
                        .instantiate_slots(&s.tysys.type_table, &slots);
                    (Cow::Owned(settled), slots)
                } else {
                    (Cow::Borrowed(impl_sig), TypeArgMap::default())
                };
                let index_type = impl_sig.trait_type_args.first().copied();
                if let Some(expected_idx_type) = expected_index_type
                    && let Some(resolved_trait_idx) = index_type
                    && resolved_trait_idx != expected_idx_type
                {
                    return None;
                }
                let receiver = s.impl_receiver(header, base_type_id);
                if !concrete_type_args.is_empty()
                    && !s.tysys.check_impl_block_bounds(
                        &s.annotate_ctx,
                        impl_ref.0,
                        Some(base_type_id),
                        Some(&concrete_type_args),
                        Unsettled::MayHold,
                    )
                {
                    return None;
                }

                let trait_name = s
                    .tysys
                    .trait_env
                    .fq_trait_of_impl(header, &s.tysys.resolutions)?;
                // Find the method. Only its receiver shape is needed here —
                // the indexing types come from the impl's associated-type
                // bindings.
                let method_header = header.methods.iter().find(|m| m.name == method_name)?;
                let self_kind = s.tysys.signatures.method_sig(method_header.def)?.self_kind;
                let impl_source = s.tysys.impl_block_module_source(impl_ref);

                // `IndexSwap` declares no `Output`, and its dispatch reads none.
                let assoc_type = impl_sig
                    .associated_types
                    .get("Output")
                    .copied()
                    .unwrap_or(TypeTable::UNKNOWN);

                let instance_args = (!trait_arg_slots.is_empty())
                    .then(|| s.impl_instance_args(block, TypeArgMap::default(), &trait_arg_slots));
                Some(IndexingTraitInfo {
                    method_def: method_header.def,
                    output_type: assoc_type,
                    self_kind,
                    trait_name,
                    impl_module_source: impl_source,
                    index_type,
                    receiver,
                    impl_def: block,
                    trait_arg_slots,
                    instance_args,
                    container: base_type_id,
                    tied_with: Vec::new(),
                })
            },
        )
    }
<<<<<<< HEAD
||||||| 41c77b62

    /// The container's type in `xs[i]`, for the receiver paths that ask what
    /// `[]` dispatches on. The types are the ones `resolve_index` looks an
    /// impl up for, so both ask about the route it takes; `None` for the rest,
    /// which have no subscript impl to find.
    fn index_container_type(
        &mut self,
        index_expr: &ast::IndexExpr,
        ctx: &mut FunctionContext,
    ) -> Option<TypeId> {
        let container_type = self.resolve_expr(&index_expr.expr, ctx, None);
        let base_type_id = self.tysys.through_ref(container_type);
        let is_array = matches!(
            self.tysys.type_table.borrow().get(base_type_id),
            ResolvedType::BuiltinArray(_)
        );
        (self.tysys.has_struct_head(base_type_id) && !is_array).then_some(base_type_id)
    }

    /// The key `index_expr` writes into `container` through, its literal typed
    /// as the impl serving the write takes it.
    fn index_key_at(
        &mut self,
        index_expr: &ast::IndexExpr,
        container: TypeId,
        ctx: &mut FunctionContext,
    ) -> Option<TypeId> {
        let class = self.synthesize_arg_class(&index_expr.index, ctx);
        let key = self.index_key_type_at(
            container,
            &class,
            KeyedAccess::Write,
            index_expr.index.span(),
        )?;
        Some(self.resolve_expr(&index_expr.index, ctx, Some(key)))
    }

    /// Whether `xs[i]` hands its element over as a copy because `IndexRefMut`
    /// declines it: an element replaced on assignment (WEP 2026-01-20's
    /// `RefMut` marker). A `&mut self` receiver has to be the scoped `&mut`
    /// the store back follows; a plain copy takes the mutation and is thrown
    /// away.
    ///
    /// Asked only where [`Self::try_resolve_index_mut_method_call`] declines,
    /// which owns every element a `&mut` does write through.
    pub(super) fn index_element_denies_ref_mut(
        &mut self,
        index_expr: &ast::IndexExpr,
        ctx: &mut FunctionContext,
    ) -> bool {
        let Some(base_type_id) = self.index_container_type(index_expr, ctx) else {
            return false;
        };
        let Some(index_type) = self.index_key_at(index_expr, base_type_id, ctx) else {
            return false;
        };
        // The lookup `resolve_index` makes for a `&mut` subscript, newtype base
        // included, so the answer is the route it will take.
        let lookup_type_id = self.tysys.newtype_base_lookup(base_type_id);
        self.index_lookup_or_newtype_base(base_type_id, lookup_type_id, |s, t| {
            s.find_index_mut_trait_impl_as_ref(t, Some(index_type))
        })
        .is_none()
    }

    /// The result type of a `&mut self` method call on `xs[i]`, resolved
    /// through `IndexMut`. `None` leaves the caller to resolve through `Index`.
    pub(super) fn try_resolve_index_mut_method_call(
        &mut self,
        index_expr: &ast::IndexExpr,
        method_call: &ast::MethodCallExpr,
        ctx: &mut FunctionContext,
        expected_type: Option<TypeId>,
    ) -> Option<TypeId> {
        let base_type_id = self.index_container_type(index_expr, ctx)?;
        let index_type = self.index_key_at(index_expr, base_type_id, ctx)?;
        let index_mut_info =
            self.find_index_mut_trait_impl_as_ref(base_type_id, Some(index_type))?;

        // First, look up method info on the OUTPUT type (what IndexMut returns)
        let output_type = index_mut_info.output_type;
        let output_base_type_id = self.tysys.through_ref(output_type);

        let nominal_args = match self
            .tysys
            .type_table
            .borrow()
            .get(output_base_type_id)
            .clone()
        {
            ResolvedType::Struct { type_args, .. }
            | ResolvedType::Resource { type_args, .. }
            | ResolvedType::Tuple(type_args) => Some(type_args),
            ResolvedType::Variant { type_args, .. } if !type_args.is_empty() => Some(type_args),
            _ => None,
        };
        let (output_module_source, output_type_args) = match nominal_args {
            Some(type_args) => {
                let (_, module) = self
                    .tysys
                    .type_table
                    .borrow()
                    .nominal_head(output_base_type_id)
                    .expect("a nominal type names a declaration");
                (module, (!type_args.is_empty()).then_some(type_args))
            }
            None => (self.current_module_source.clone(), None),
        };

        // Look up method info to check if it needs &mut self
        let mut method_info = self.lookup_method_info(output_type, &method_call.method);
        let mut method_trait_name: Option<FqTraitName> = None;
        let mut method_trait_impl_source: Option<ModuleSource> = None;
        let mut blanket_binder: Option<FqTypeName> = None;

        // This lookup commits the call's resolution (the desugared call is
        // built from it), so argument-directed selection applies here exactly
        // as on the plain method-call path.
        let mut probe = ArgProbe::new(&method_call.args, ctx, expected_type);
        if method_info.is_none() {
            let lookup = self.find_trait_method_for_type(
                &self.impl_target_of(output_base_type_id),
                &method_call.method,
                output_type_args.as_deref(),
                Some(output_type),
                method_call.span,
                None,
                Some(ArgSource::Exprs(&mut probe)),
            );
            match self.decide_now(lookup, output_type, &method_call.method, method_call.span) {
                TraitLookup::Found(trait_match) => {
                    method_trait_name = Some(trait_match.trait_name);
                    method_info = Some(trait_match.method_info);
                    method_trait_impl_source = Some(trait_match.impl_module_source);
                    blanket_binder = trait_match.blanket_binder;
                }
                TraitLookup::Missing => {}
                TraitLookup::Reported => return Some(TypeTable::ERROR),
                TraitLookup::Undecided(_) | TraitLookup::AwaitsClosureRow { .. } => {
                    unreachable!("decided now")
                }
            }
        }

        let MethodInfo {
            method_def,
            impl_block,
            mut return_type,
            self_kind,
            mut param_types,
            param_is_mut: method_param_is_mut,
            owner,
            cm_name: _,
            method_own_params,
            is_ref_impl: _,
            method_type_param_ids,
            impl_module,
            from_concrete_impl,
            param_defaults: method_param_defaults,
            param_names: method_param_names,
            consumes_self: _,
            inherent,
            defaults_module,
            impl_type_bindings,
            inferred_impl_slots,
            impl_slot_args,
            trait_args,
        } = method_info?;

        // Only use IndexMut if the method requires &mut self
        if self_kind != ast::SelfKind::MutRef {
            return None; // Method doesn't need &mut, fall back to Index
        }
        self.record_mut_ref(&method_call.receiver, ctx);

        // Past the bail, this path owns the call, so it owns the use->def edge
        // for the method name too — `resolve_method_call_with` never sees it.
        if let Some(def) = method_def
            && self.record_reference_to_decl(method_call.method_id, def, method_call.span)
        {
            return Some(TypeTable::ERROR);
        }

        // This path answers the call itself, so the ladder is enforced here
        // rather than in `resolve_method_call_with`.
        self.check_inherent_member_visibility(
            method_def.filter(|_| inherent),
            MemberOwner::Type(output_type),
            &method_call.method,
            ImplMemberKind::Method,
            Some(method_call.id),
            method_call.span,
        );

        let function_ref =
            self.indexing_function_ref(&index_mut_info, "index_ref_mut", index_expr.span);

        // IndexMut returns &mut Output
        let mut_ref_output_type = self
            .tysys
            .type_table
            .borrow_mut()
            .make_mut_ref(index_mut_info.output_type);

        // Inner-dispatch recording: keyed by the
        // `IndexExpr`'s `AstId`, capture the IndexMut::index_mut
        // dispatch decision so reify can reproduce the same
        // `*expr.index_mut(idx)` shape. The outer method's
        // `method_dispatch` entry (recorded below at
        // `record_method_dispatch`) tells reify the outer call;
        // this entry tells it the inner call.
        self.record_operator_dispatch(
            index_expr.id,
            OperatorDispatch {
                function_ref,
                method_def: Some(index_mut_info.method_def),
                self_kind: index_mut_info.self_kind,
                arg_ref_wraps: vec![false],
                return_type: mut_ref_output_type,
                // IndexMut dispatch is consumed by the IndexMut-method-call
                // path, which applies its own deref; the index-expr reify
                // arm is not used for it.
                needs_deref: false,
            },
        );

        // `reify_index_mut_method_call` rebuilds the inner `*expr.index_mut(idx)`
        // from the `operator_dispatch` recorded above; the index was resolved
        // there for its side effects.

        let mut type_args: Vec<TypeId> = self.resolve_turbofish_args(&method_call.type_args);
        if self.group_variadic_type_args_of(
            &method_call.method,
            &method_own_params,
            &mut type_args,
            method_call.span,
        ) {
            return Some(TypeTable::ERROR);
        }

        let impl_args = settled_impl_args(&impl_type_bindings);
        let self_binding = self.tysys.base_self_binding(
            output_type,
            method_trait_name.as_ref().and_then(FqTraitName::canonical),
        );
        // This path answers the call, so it runs the method's own inference too:
        // a subscript receiver does not decide whether an argument gets a type.
        let (args, inst) = self.resolve_args_through_slots(
            ctx,
            &method_call.args,
            &param_types,
            &method_type_param_ids,
            &method_own_params,
            &Instantiation {
                kind: InstanceKind::Method,
                name: &method_call.method,
                span: method_call.span,
                type_args: &type_args,
                self_binding: Some(self_binding),
                impl_args: &impl_args,
            },
            expected_type.map(|expected| ExpectedReturn {
                declared: return_type,
                expected,
            }),
        );

        let subst;
        (type_args, subst) = self.bind_method_type_args(
            type_args,
            MethodInferenceInput {
                slots: &method_type_param_ids,
                own_params: &method_own_params,
                param_types: &param_types,
                args: &args,
                raw_args: &method_call.args,
                decl_return_type: return_type,
                expected_return_type: expected_type,
                self_binding,
                declaring_module: impl_module.clone(),
                impl_args: &impl_args,
                inst: inst.as_ref(),
                span: method_call.span,
            },
        );
        if !subst.is_empty() {
            return_type = self.substitute_map_in_frame(&subst, return_type);
        }
        if let Some(block) = impl_block {
            let given = self.receiver_slots(block, &impl_slot_args, output_base_type_id);
            self.settle_trait_arg_slots(
                block,
                &given,
                &inferred_impl_slots,
                &mut param_types,
                &args,
                &mut return_type,
                method_call.span,
            );
        }

        let defaults: Vec<(String, Option<ast::Expr>)> = method_param_names
            .into_iter()
            .zip(method_param_defaults)
            .collect();
        let defaults_module = defaults_module
            .or_else(|| impl_module.clone())
            .unwrap_or_else(|| self.current_module_source.clone());
        if omits_a_default(args.len(), &defaults) {
            let mut type_bindings = impl_type_bindings;
            let own = self.value_default_slot_bindings(
                &method_own_params,
                &method_type_param_ids,
                self_binding,
                type_args.clone(),
                Some(defaults_module.clone()),
            );
            bind_nearer(&mut type_bindings, own);
            self.record_default_walk(
                method_call.id,
                method_call.span,
                &args,
                &param_types,
                &defaults,
                defaults_module.clone(),
                Some(self_binding),
                &type_bindings,
                ctx,
            );
        }

        let output_fq = self
            .tysys
            .fq_receiver_of_impl(output_base_type_id, from_concrete_impl);
        // The receiver's arguments key the instance by themselves unless the
        // block's slots or a blanket's trait arguments must.
        let blanket_template = blanket_binder
            .filter(|_| {
                impl_block.is_some_and(|block| {
                    self.tysys.type_table.borrow().impl_trait_sets_params(block)
                })
            })
            .map(|binder| {
                MethodName::format_local(&binder, method_trait_name.as_ref(), &method_call.method)
            });
        let method_info =
            LocalMethodName::new(output_fq, method_trait_name, method_call.method.clone());

        // `module_source` is the body's home module: trait-impl block for
        // trait methods, otherwise the output type's defining module
        // (inherent methods live alongside the type).
        let method_call_module_source =
            method_trait_impl_source.unwrap_or_else(|| output_module_source.clone());

        let monomorph_info = if impl_slot_args.is_empty() {
            blanket_template.map(|generic_name| {
                let trait_args = self.apply_infer_holes_each(&trait_args);
                self.blanket_monomorph_info(
                    generic_name,
                    impl_block,
                    output_base_type_id,
                    &trait_args,
                    type_args.clone(),
                )
            })
        } else {
            Some(MonomorphInfo {
                generic_name: method_info.to_mangled_name(),
                impl_type_args: self.apply_infer_holes_each(&impl_slot_args),
                method_type_args: type_args.clone(),
                is_blanket: false,
            })
        };
        let func = FunctionRef {
            module_source: method_call_module_source,
            name: method_info.to_mangled_name(),
            template: method_def
                .zip(impl_block)
                .map(|(def, block)| TemplateId::in_block(def, block)),
            monomorph_info,
            method_info: Some(method_info),
        };

        // The IndexMut rewrite is the only path building user-visible method-call
        // TIR without going through `resolve_method_call_with`, so record
        // dispatch here and let `m["k"].push(1)` leave the same annotation as an
        // ordinary call. The `AstId` is also tagged
        // `DesugarKind::IndexMutMethodCall`, so reify takes the expansion path.
        self.record_method_dispatch(
            Some(method_call.id),
            method_def,
            &func,
            self_kind,
            matches!(owner, MethodOwner::Referent(_)),
            method_param_is_mut,
            defaults,
            param_types.clone(),
            defaults_module,
            return_type,
            type_args,
            None,
        );
        self.record_desugar(method_call.id, DesugarKind::IndexMutMethodCall);

        // The `$index_mut_val` local reify synthesizes comes from the
        // recorded `IndexMutMethodCall` desugar, not from this walk.
        Some(return_type)
    }
=======

    /// The container's type in `xs[i]`, for the receiver paths that ask what
    /// `[]` dispatches on. The types are the ones `resolve_index` looks an
    /// impl up for, so both ask about the route it takes; `None` for the rest,
    /// which have no subscript impl to find.
    fn index_container_type(
        &mut self,
        index_expr: &ast::IndexExpr,
        ctx: &mut FunctionContext,
    ) -> Option<TypeId> {
        let container_type = self.resolve_expr(&index_expr.expr, ctx, None);
        let base_type_id = self.tysys.through_ref(container_type);
        let is_array = matches!(
            self.tysys.type_table.borrow().get(base_type_id),
            ResolvedType::BuiltinArray(_)
        );
        (self.tysys.has_struct_head(base_type_id) && !is_array).then_some(base_type_id)
    }

    /// The key `index_expr` writes into `container` through, its literal typed
    /// as the impl serving the write takes it.
    fn index_key_at(
        &mut self,
        index_expr: &ast::IndexExpr,
        container: TypeId,
        ctx: &mut FunctionContext,
    ) -> Option<TypeId> {
        let class = self.synthesize_arg_class(&index_expr.index, ctx);
        let key = self.index_key_type_at(
            container,
            &class,
            KeyedAccess::Write,
            index_expr.index.span(),
        )?;
        Some(self.resolve_expr(&index_expr.index, ctx, Some(key)))
    }

    /// Whether `xs[i]` hands its element over as a copy because `IndexRefMut`
    /// declines it: an element replaced on assignment (WEP 2026-01-20's
    /// `RefMut` marker). A `&mut self` receiver has to be the scoped `&mut`
    /// the store back follows; a plain copy takes the mutation and is thrown
    /// away.
    ///
    /// Asked only where [`Self::try_resolve_index_mut_method_call`] declines,
    /// which owns every element a `&mut` does write through.
    pub(super) fn index_element_denies_ref_mut(
        &mut self,
        index_expr: &ast::IndexExpr,
        ctx: &mut FunctionContext,
    ) -> bool {
        let Some(base_type_id) = self.index_container_type(index_expr, ctx) else {
            return false;
        };
        let Some(index_type) = self.index_key_at(index_expr, base_type_id, ctx) else {
            return false;
        };
        // The lookup `resolve_index` makes for a `&mut` subscript, newtype base
        // included, so the answer is the route it will take.
        let lookup_type_id = self.tysys.newtype_base_lookup(base_type_id);
        self.index_lookup_or_newtype_base(base_type_id, lookup_type_id, |s, t| {
            s.find_index_mut_trait_impl_as_ref(t, Some(index_type))
        })
        .is_none()
    }

    /// The result type of a `&mut self` method call on `xs[i]`, resolved
    /// through `IndexMut`. `None` leaves the caller to resolve through `Index`.
    pub(super) fn try_resolve_index_mut_method_call(
        &mut self,
        index_expr: &ast::IndexExpr,
        method_call: &ast::MethodCallExpr,
        ctx: &mut FunctionContext,
        expected_type: Option<TypeId>,
    ) -> Option<TypeId> {
        let base_type_id = self.index_container_type(index_expr, ctx)?;
        let index_type = self.index_key_at(index_expr, base_type_id, ctx)?;
        let index_mut_info =
            self.find_index_mut_trait_impl_as_ref(base_type_id, Some(index_type))?;

        // First, look up method info on the OUTPUT type (what IndexMut returns)
        let output_type = index_mut_info.output_type;
        let output_base_type_id = self.tysys.through_ref(output_type);

        let nominal_args = match self
            .tysys
            .type_table
            .borrow()
            .get(output_base_type_id)
            .clone()
        {
            ResolvedType::Struct { type_args, .. }
            | ResolvedType::Resource { type_args, .. }
            | ResolvedType::Tuple(type_args) => Some(type_args),
            ResolvedType::Variant { type_args, .. } if !type_args.is_empty() => Some(type_args),
            _ => None,
        };
        let (output_module_source, output_type_args) = match nominal_args {
            Some(type_args) => {
                let (_, module) = self
                    .tysys
                    .type_table
                    .borrow()
                    .nominal_head(output_base_type_id)
                    .expect("a nominal type names a declaration");
                (module, (!type_args.is_empty()).then_some(type_args))
            }
            None => (self.current_module_source.clone(), None),
        };

        // Look up method info to check if it needs &mut self
        let mut method_info = self.lookup_method_info(output_type, &method_call.method);
        let mut method_trait_name: Option<FqTraitName> = None;
        let mut method_trait_impl_source: Option<ModuleSource> = None;
        let mut blanket_binder: Option<FqTypeName> = None;

        // This lookup commits the call's resolution (the desugared call is
        // built from it), so argument-directed selection applies here exactly
        // as on the plain method-call path.
        let mut probe = ArgProbe::new(&method_call.args, ctx, expected_type);
        if method_info.is_none() {
            let lookup = self.find_trait_method_for_type(
                &self.impl_target_of(output_base_type_id),
                &method_call.method,
                output_type_args.as_deref(),
                Some(output_type),
                method_call.span,
                None,
                Some(ArgSource::Exprs(&mut probe)),
            );
            match self.decide_now(lookup, output_type, &method_call.method, method_call.span) {
                TraitLookup::Found(trait_match) => {
                    method_trait_name = Some(trait_match.trait_name);
                    method_info = Some(trait_match.method_info);
                    method_trait_impl_source = Some(trait_match.impl_module_source);
                    blanket_binder = trait_match.blanket_binder;
                }
                TraitLookup::Missing => {}
                TraitLookup::Reported => return Some(TypeTable::ERROR),
                TraitLookup::Undecided(_) | TraitLookup::AwaitsClosureRow { .. } => {
                    unreachable!("decided now")
                }
            }
        }

        let MethodInfo {
            method_def,
            impl_block,
            mut return_type,
            self_kind,
            mut param_types,
            param_is_mut: method_param_is_mut,
            owner,
            cm_name: _,
            method_own_params,
            is_ref_impl: _,
            method_type_param_ids,
            impl_module,
            from_concrete_impl,
            param_defaults: method_param_defaults,
            param_names: method_param_names,
            consumes_self: _,
            inherent,
            defaults_module,
            impl_type_bindings,
            inferred_impl_slots,
            impl_slot_args,
            trait_args,
        } = method_info?;

        // Only use IndexMut if the method requires &mut self
        if self_kind != ast::SelfKind::MutRef {
            return None; // Method doesn't need &mut, fall back to Index
        }
        self.record_mut_ref(&method_call.receiver, ctx);

        // Past the bail, this path owns the call, so it owns the use->def edge
        // for the method name too — `resolve_method_call_with` never sees it.
        if let Some(def) = method_def
            && self.record_reference_to_decl(method_call.method_id, def, method_call.span)
        {
            return Some(TypeTable::ERROR);
        }

        // This path answers the call itself, so the ladder is enforced here
        // rather than in `resolve_method_call_with`.
        self.check_inherent_member_visibility(
            method_def.filter(|_| inherent),
            MemberOwner::Type(output_type),
            &method_call.method,
            ImplMemberKind::Method,
            Some(method_call.id),
            method_call.span,
        );

        let function_ref =
            self.indexing_function_ref(&index_mut_info, "index_ref_mut", index_expr.span);

        // IndexMut returns &mut Output
        let mut_ref_output_type = self
            .tysys
            .type_table
            .borrow_mut()
            .make_mut_ref(index_mut_info.output_type);

        // Inner-dispatch recording: keyed by the
        // `IndexExpr`'s `AstId`, capture the IndexMut::index_mut
        // dispatch decision so reify can reproduce the same
        // `*expr.index_mut(idx)` shape. The outer method's
        // `method_dispatch` entry (recorded below at
        // `record_method_dispatch`) tells reify the outer call;
        // this entry tells it the inner call.
        self.record_operator_dispatch(
            index_expr.id,
            OperatorDispatch {
                function_ref,
                method_def: Some(index_mut_info.method_def),
                self_kind: index_mut_info.self_kind,
                arg_ref_wraps: vec![false],
                return_type: mut_ref_output_type,
                // IndexMut dispatch is consumed by the IndexMut-method-call
                // path, which applies its own deref; the index-expr reify
                // arm is not used for it.
                needs_deref: false,
            },
        );

        // `reify_index_mut_method_call` rebuilds the inner `*expr.index_mut(idx)`
        // from the `operator_dispatch` recorded above; the index was resolved
        // there for its side effects.

        let mut type_args: Vec<TypeId> = self.resolve_turbofish_args(&method_call.type_args);
        if self.group_variadic_type_args_of(
            &method_call.method,
            &method_own_params,
            &mut type_args,
            method_call.span,
        ) {
            return Some(TypeTable::ERROR);
        }

        let impl_args = settled_impl_args(&impl_type_bindings);
        let self_binding = self.tysys.base_self_binding(
            output_type,
            method_trait_name.as_ref().and_then(FqTraitName::canonical),
        );
        // This path answers the call, so it runs the method's own inference too:
        // a subscript receiver does not decide whether an argument gets a type.
        let (args, inst) = self.resolve_args_through_slots(
            ctx,
            &method_call.args,
            &param_types,
            &method_type_param_ids,
            &method_own_params,
            &Instantiation {
                kind: InstanceKind::Method,
                name: &method_call.method,
                span: method_call.span,
                type_args: &type_args,
                self_binding: Some(self_binding),
                impl_args: &impl_args,
            },
            expected_type.map(|expected| ExpectedReturn {
                declared: return_type,
                expected,
            }),
        );

        let subst;
        (type_args, subst) = self.bind_method_type_args(
            type_args,
            MethodInferenceInput {
                slots: &method_type_param_ids,
                own_params: &method_own_params,
                param_types: &param_types,
                args: &args,
                raw_args: &method_call.args,
                decl_return_type: return_type,
                expected_return_type: expected_type,
                self_binding,
                declaring_module: impl_module.clone(),
                impl_args: &impl_args,
                inst: inst.as_ref(),
                span: method_call.span,
            },
        );
        if !subst.is_empty() {
            return_type = self.substitute_map_in_frame(&subst, return_type);
        }
        if let Some(block) = impl_block {
            let given = self.receiver_slots(block, &impl_slot_args, output_base_type_id);
            self.settle_trait_arg_slots(
                block,
                &given,
                &inferred_impl_slots,
                &mut param_types,
                &args,
                &mut return_type,
                method_call.span,
            );
        }

        let defaults: Vec<(String, Option<ast::Expr>)> = method_param_names
            .into_iter()
            .zip(method_param_defaults)
            .collect();
        let defaults_module = defaults_module
            .or_else(|| impl_module.clone())
            .unwrap_or_else(|| self.current_module_source.clone());
        self.record_default_walk(
            DefaultsAt {
                id: method_call.id,
                span: method_call.span,
            },
            &args,
            &param_types,
            &defaults,
            defaults_module,
            DefaultCallee::Method {
                receiver: self_binding,
                frame: SettledFrame {
                    impl_bindings: impl_type_bindings,
                    trait_args: trait_args.clone(),
                },
                own: OwnSlots {
                    params: &method_own_params,
                    ids: &method_type_param_ids,
                    known: type_args.clone(),
                },
            },
        );

        let output_fq = self
            .tysys
            .fq_receiver_of_impl(output_base_type_id, from_concrete_impl);
        // The receiver's arguments key the instance by themselves unless the
        // block's slots or a blanket's trait arguments must.
        let blanket_template = blanket_binder
            .filter(|_| {
                impl_block.is_some_and(|block| {
                    self.tysys.type_table.borrow().impl_trait_sets_params(block)
                })
            })
            .map(|binder| {
                MethodName::format_local(&binder, method_trait_name.as_ref(), &method_call.method)
            });
        let method_info =
            LocalMethodName::new(output_fq, method_trait_name, method_call.method.clone());

        // `module_source` is the body's home module: trait-impl block for
        // trait methods, otherwise the output type's defining module
        // (inherent methods live alongside the type).
        let method_call_module_source =
            method_trait_impl_source.unwrap_or_else(|| output_module_source.clone());

        let monomorph_info = if impl_slot_args.is_empty() {
            blanket_template.map(|generic_name| {
                let trait_args = self.apply_infer_holes_each(&trait_args);
                self.blanket_monomorph_info(
                    generic_name,
                    impl_block,
                    output_base_type_id,
                    &trait_args,
                    type_args.clone(),
                )
            })
        } else {
            Some(MonomorphInfo {
                generic_name: method_info.to_mangled_name(),
                impl_type_args: self.apply_infer_holes_each(&impl_slot_args),
                method_type_args: type_args.clone(),
                is_blanket: false,
            })
        };
        let func = FunctionRef {
            module_source: method_call_module_source,
            name: method_info.to_mangled_name(),
            template: method_def
                .zip(impl_block)
                .map(|(def, block)| TemplateId::in_block(def, block)),
            monomorph_info,
            method_info: Some(method_info),
        };

        // The IndexMut rewrite is the only path building user-visible method-call
        // TIR without going through `resolve_method_call_with`, so record
        // dispatch here and let `m["k"].push(1)` leave the same annotation as an
        // ordinary call. The `AstId` is also tagged
        // `DesugarKind::IndexMutMethodCall`, so reify takes the expansion path.
        self.record_method_dispatch(
            Some(method_call.id),
            method_def,
            &func,
            self_kind,
            matches!(owner, MethodOwner::Referent(_)),
            method_param_is_mut,
            defaults,
            param_types.clone(),
            return_type,
            type_args,
            None,
        );
        self.record_desugar(method_call.id, DesugarKind::IndexMutMethodCall);

        // The `$index_mut_val` local reify synthesizes comes from the
        // recorded `IndexMutMethodCall` desugar, not from this walk.
        Some(return_type)
    }
>>>>>>> origin/main
}

impl TypeSystem {
    /// The reason chain both selection failures carry: what each argument
    /// contributed, in argument order.
    pub(super) fn describe_arg_classes(&self, classes: &[ArgClass]) -> Vec<String> {
        classes
            .iter()
            .enumerate()
            .map(|(i, class)| format!("argument {} {}", i + 1, self.describe_arg_class(class)))
            .collect()
    }

    /// Keep only the impls writing a type for the right-hand parameter, where
    /// one does: a bare parameter admits every operand and would shadow them.
    /// A numeric literal `rhs` keeps them all, as an argument does
    /// ([`ArgClass::leaves_width_open`]).
    fn retain_most_specific_rhs(&self, found: &mut Vec<ArithmeticTraitInfo>, rhs: &ArgClass) {
        if rhs.leaves_width_open() {
            return;
        }
        if found.len() >= 2 && found.iter().any(|info| self.writes_rhs_type(info)) {
            found.retain(|info| self.writes_rhs_type(info));
        }
    }

    /// `MethodInfo` for `method_name` on the inherent `impl` block at
    /// `impl_ref`, or `None` when the block declares no such method.
    fn inherent_method_info(
        &self,
        impl_ref: &ImplBlockRef,
        method_name: &str,
        receiver_type_args: Option<&[TypeId]>,
    ) -> Option<MethodInfo> {
        let header = impl_header(&self.trait_env, impl_ref);
        let method_header = header.methods.iter().find(|m| m.name == method_name)?;
        let sig = self.signatures.method_sig(method_header.def)?;
        let receiver_type_args = receiver_type_args.unwrap_or(&[]);
        let slots = self
            .type_table
            .borrow_mut()
            .impl_slots(impl_ref.0, receiver_type_args);
        let effect_binding = self
            .type_table
            .borrow()
            .impl_effect_binding(impl_ref.0, receiver_type_args);
        let instantiated = sig.instantiate_received(
            &self.type_table,
            &slots,
            &SlotProjections::default(),
            &effect_binding,
        );
        Some(MethodInfo {
            impl_type_bindings: impl_slot_bindings(&self.type_table.borrow(), impl_ref.0, &slots),
            impl_block: Some(impl_ref.0),
            impl_module: Some(self.impl_block_module_source(impl_ref)),
            from_concrete_impl: self
                .impl_is_concrete_instantiation(&header.ty, &header.type_params),
            inherent: true,
            ..MethodInfo::of_sig(sig, instantiated)
        })
    }

    /// The signature of `method_name` as an instance method on the resource
    /// `def` declares, found on the declaration directly (issue #1416).
    fn find_resource_method_info(
        &self,
        def: DefId,
        method_name: &str,
        receiver_type_args: Option<&[TypeId]>,
    ) -> Option<MethodInfo> {
        // The nearest declaration answers, keeping its own signature. Only the
        // receiver's takes type arguments — a generic resource is rejected.
        self.resource_chain_of(def)
            .into_iter()
            .enumerate()
            .find_map(|(step, current)| {
                let args = if step == 0 { receiver_type_args } else { None };
                let mut info = self.resource_method_info_on(current, method_name, args)?;
                // An ancestor's method is one declaration reached through the chain, so the
                // call names the resource that declares it and the receiver passes through.
                if step > 0
                    && let Some(declaring) = self.type_table.borrow().find_resource_type(current)
                {
                    info.owner = MethodOwner::Ancestor(declaring);
                }
                Some(info)
            })
    }

    /// [`Self::find_resource_method_info`] without the `extends` walk.
    fn resource_method_info_on(
        &self,
        def: DefId,
        method_name: &str,
        receiver_type_args: Option<&[TypeId]>,
    ) -> Option<MethodInfo> {
        let sig = self.signatures.resource_method_sig(def, method_name)?;
        if sig.self_kind == ast::SelfKind::None {
            return None;
        }
        let instantiated = sig.instantiate_received(
            &self.type_table,
            &positional_substitution(def, receiver_type_args.unwrap_or(&[])),
            &SlotProjections::default(),
            &EffectRows::default(),
        );
        Some(MethodInfo::of_sig(sig, instantiated))
    }

    /// The nearest of `def` and its ancestors declaring `method_name` as an
    /// instance method, and that signature; statics are not inherited.
    pub(super) fn resource_instance_method(
        &self,
        def: DefId,
        method_name: &str,
    ) -> Option<(DefId, MethodSig)> {
        self.resource_chain_of(def).into_iter().find_map(|current| {
            let sig = self.signatures.resource_method_sig(current, method_name)?;
            (sig.self_kind != ast::SelfKind::None).then(|| (current, sig.clone()))
        })
    }

    /// The trait whose direct impl for `type_key` declares `method_name`. A
    /// blanket answers for every type, so counting one would collide every name.
    pub(super) fn trait_impl_declaring(
        &self,
        type_key: &ImplTargetKey,
        method_name: &str,
    ) -> Option<String> {
        self.collect_trait_impl_refs(type_key)
            .iter()
            .filter_map(|impl_ref| self.trait_env.impl_headers.get(&impl_ref.0))
            .filter(|header| header.methods.iter().any(|m| m.name == method_name))
            .find_map(ImplHeader::trait_head_name)
            .map(str::to_string)
    }

    /// `def` and every resource it extends. Collected, so the walk's own
    /// lookups can borrow the type table again.
    pub(super) fn resource_chain_of(&self, def: DefId) -> Vec<DefId> {
        self.type_table.borrow().resource_chain(def).collect()
    }

    /// Whether mutation through a `&mut` copy of `type_id` is lost: a boxed
    /// reference target other than a `variant`, whose payload is a shared GC
    /// struct.
    pub(super) fn is_replace_on_assign_place_type(&self, type_id: TypeId) -> bool {
        let table = self.type_table.borrow();
        let head = table.representation_head(type_id);
        let is_variant = matches!(table.get(head), ResolvedType::Variant { .. });
        table.is_boxed_reference_target(head) && !is_variant
    }

    /// Whether `type_id` is a `[K, V]` — the element a `{ k: v, … }` literal
    /// writes, and what separates a map's `From` impl from a sequence's.
    fn is_pair_type(&self, type_id: TypeId) -> bool {
        self.type_table
            .borrow()
            .as_tuple(type_id)
            .is_some_and(|elems| elems.len() == 2)
    }

    /// Whether the impl writes a type for its right-hand parameter, rather than
    /// one mentioning its own type parameter.
    fn writes_rhs_type(&self, info: &ArithmeticTraitInfo) -> bool {
        info.rhs_type
            .is_some_and(|rhs| !self.type_table.borrow().contains_rigid_param(rhs))
    }
}

/// The type a receiver takes on once adjusted for the callee's `self` kind,
/// where the impl's `Self` holds `self_layers` references
/// ([`super::sem::types::impl_self_layers`]). The body walk needs only this;
/// reify's `adjust_receiver_for_self_kind` builds the node that carries the
/// same type.
pub(super) fn adjusted_receiver_type(
    receiver: TypeId,
    self_kind: ast::SelfKind,
    self_layers: usize,
    type_table: &std::cell::RefCell<TypeTable>,
) -> TypeId {
    let mutable = match self_kind {
        // A by-value `self` is `Self`, which holds `self_layers` references.
        ast::SelfKind::None | ast::SelfKind::Value => {
            return type_table.borrow().ref_layers(receiver, self_layers);
        }
        ast::SelfKind::Ref => false,
        ast::SelfKind::MutRef => true,
    };
    // `self` holds the pointee under one reference more than `Self` does. A
    // receiver holding that many passes them, further layers read through;
    // `&mut T` satisfies `&self`. Any other gets the declaration's reference
    // over its own layers.
    let layers = self_layers + 1;
    let held = type_table.borrow().ref_layers(receiver, layers);
    let fits = {
        let tt = type_table.borrow();
        tt.ref_depth(held) == layers && (!mutable || tt.is_mut_ref(held))
    };
    if fits {
        return held;
    }
    let own = type_table.borrow().ref_layers(receiver, layers - 1);
    if mutable {
        type_table.borrow_mut().make_mut_ref(own)
    } else {
        type_table.borrow_mut().make_ref(own)
    }
}
