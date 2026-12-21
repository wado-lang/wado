//! Method call and static method call resolution.

use std::borrow::Cow;
use std::sync::Arc;

use super::trait_env::{ImplTargetKey, TraitEnv};
use crate::ast::{self, AstId};
use crate::compiler_host::CompilerHost;
use crate::defs::DefId;
use crate::hashmap::IndexSet;
use crate::module_source::ModuleSource;
use crate::name::{
    ARRAY_TYPE_NAME, FqTypeName, LocalMethodName, MethodName, Receiver, RefKind, SHARED_TYPE_NAME,
    UNIT_TYPE_NAME, display_generic_name,
};
use crate::primitive::PrimitiveType;
use crate::tir::{
    FunctionRef, MonomorphInfo, ResolvedType, StructDef, TemplateId, TupleSlot, TypeArgMap, TypeId,
};
use crate::token::Span;
use crate::trait_solver::param_runs;
use crate::type_table::TypeTable;

use super::call::{CallSolve, DefaultCallee, DefaultsAt, OwnSlots, SettledFrame, omits_a_default};
use super::callee::StaticMethodRef;
use super::coercion::ExpectedReturn;
use super::instantiate::{InstanceKind, Instantiation};
use super::method_lookup::{MethodInferenceInput, is_blanket_ref_impl, settled_impl_args};
use super::operators::receiver_subscripts_of;
use super::pending_selection::{DispatchSite, PendingCall};
use super::reflect::ReflectDispatch;
use super::scope::{BoundsOf, ParamRef, ScopedBound};
use super::sem::types::{CalleeParams, SelfCopiedOut, StaticMethodDispatch, impl_self_layers};
use super::sig::MethodSig;
use super::solver_bridge::Reach;
use super::static_call::ReceiverId;
use super::synth::ArgClass;
use super::trait_query::{OnBoundTrait, SelfBinding};
use super::typecheck::{Dereference, Settles};
use super::types::{FunctionContext, MethodInfo, MethodOwner, TraitLookup, TypeError};
use super::tysys::TypeSystem;
use super::{AbstractSelection, Elaborator, WrittenHead, util};
use crate::compiler_item::CompilerItem;
use crate::elaborator::ast::Expr;
use crate::elaborator::expr::MemberOwner;
use crate::elaborator::method_lookup::adjusted_receiver_type;
use crate::elaborator::synth::{ArgProbe, ArgSource};
use crate::elaborator::trait_env::BlanketReceiver;
use crate::elaborator::types::{ImplMemberKind, RequiredTrait};
use crate::name::FqTraitName;
use crate::resolve::Resolution;
use crate::source_place::Write;
use crate::synthesis::template::{blanket_impl_args, ref_blanket_instance};
use crate::unparse::unparse_type_into;

/// A static call named the way [symbol notation] writes it — the receiver's
/// type arguments included (`List<i32>::with_capacity`). Rendering only the
/// head collapsed `Take<A>::take` and `Take<B>::take` onto one string, so a
/// diagnostic naming both could not tell them apart.
///
/// [symbol notation]: ../../../docs/wep-2026-06-14-symbol-notation.md
pub(super) fn static_call_symbol_name(static_call: &ast::StaticMethodCallExpr) -> String {
    let mut name = String::new();
    unparse_type_into(&static_call.target_type, &mut name);
    name.push_str("::");
    name.push_str(&static_call.method);
    name
}

/// The type a qualified call's methods are looked up on: its head name and
/// module, its mangled name, and its type arguments.
pub(super) type QualifiedReceiver = (String, ModuleSource, FqTypeName, Vec<TypeId>);

pub(super) fn nominal_receiver(type_table: &TypeTable, ty: TypeId) -> QualifiedReceiver {
    let (name, module_source) = type_table
        .nominal_head(ty)
        .expect("a nominal receiver names a declaration");
    let type_args = type_table.declared_type_args(ty).unwrap_or_default();
    let args = type_args
        .iter()
        .map(|t| type_table.fq_type_name(*t))
        .collect();
    let fq = type_table.fq_base_type_name(ty).with_args(args);
    (name, module_source, fq, type_args)
}

/// The primitive a receiver keyed `Builtin` names, whose type no declaration
/// registers.
pub(super) fn primitive_receiver_type(key: &ImplTargetKey) -> Option<TypeId> {
    match key {
        ImplTargetKey::Builtin(name) => TypeTable::primitive_by_name(name),
        ImplTargetKey::Decl(_)
        | ImplTargetKey::Undeclared(..)
        | ImplTargetKey::Ref(_)
        | ImplTargetKey::TypeParam { .. }
        | ImplTargetKey::Function { .. } => None,
    }
}

pub(super) fn primitive_receiver(prim: PrimitiveType) -> QualifiedReceiver {
    (
        prim.as_str().to_string(),
        ModuleSource::of_primitive(prim),
        FqTypeName::builtin(prim.as_str()),
        vec![],
    )
}

/// What a call passing its receiver first names before the method.
pub(super) enum Qualifier<'a> {
    /// `Trait::method(recv, …)`: only that trait's impls answer. With
    /// `Trait::<Self = T>::method(recv, …)`, `recv` is of the bound type too.
    Trait(RequiredTrait, Option<&'a ReceiverId>),
    /// `Type::method(recv, …)`: what `recv.method(…)` selects, `recv` being of
    /// that type.
    Type(&'a ReceiverId),
}

/// The nearest link among `found`, with every block answering there.
fn nearest_link(found: Vec<(u32, Vec<DefId>)>) -> Option<(u32, Vec<DefId>)> {
    let nearest = found.iter().map(|(link, _)| *link).min()?;
    let blocks = found
        .into_iter()
        .filter(|(link, _)| *link == nearest)
        .flat_map(|(_, blocks)| blocks)
        .collect();
    Some((nearest, blocks))
}

/// The instance a blanket's static call on a generic type spelled without its
/// arguments means.
pub(super) enum UnappliedStatic {
    /// The spelling stands: the type is not such a generic, or no value
    /// blanket declares the static.
    AsSpelled,
    Settled(TypeId),
    /// A blanket declares it, and nothing says which instance the call means.
    Open,
}

/// What kind of declaration a type answers `Type::method` with.
pub(super) enum QualifiedAnswer {
    Static,
    Method,
    /// Traits at one link answer with both kinds: each trait, by name.
    Ambiguous(Vec<String>),
}

/// Inputs to [`Elaborator::resolve_method_call_with`], the TIR-level method-call
/// dispatcher. [`Elaborator::resolve_method_call`] wraps it for AST-driven calls;
/// a synthesised one (for-of's `into_iter()` / `next()`) calls it directly with
/// an already-resolved receiver. Both ids are then `None`, which suppresses the
/// use→def edge — keeping internal helpers out of jump-to-definition — and the
/// `method_dispatch` entry, since reify walks source-level nodes only.
pub(super) struct MethodCallInput<'a> {
    pub receiver: TypeId,
    /// The receiver's source AST when the call comes from user syntax. The
    /// body walk holds only the receiver's type, so the `&mut self`
    /// receiver-mutability check walks this instead. `None` for synthetic
    /// dispatches (for-of desugaring), whose receivers are compiler-owned
    /// locals.
    pub receiver_ast: Option<&'a ast::Expr>,
    pub method_name: &'a str,
    pub method_id: Option<AstId>,
    pub call_id: Option<AstId>,
    /// The node reify will pad this call's omitted arguments under, where that
    /// is not `call_id`. A qualified `Trait::m(&x)` files its decision as a
    /// static dispatch under the `CallExpr`, so the walk of its defaults has to
    /// be keyed there too or reify finds none — see
    /// [`Elaborator::record_default_walk`].
    pub defaults_site: Option<AstId>,
    pub type_args: Vec<TypeId>,
    pub args: &'a [ast::Expr],
    pub expected_type: Option<TypeId>,
    pub span: Span,
    /// The trait a qualified call named (`Alpha::describe(&x)`), constraining
    /// which impl may be picked — the escape hatch for a method name two
    /// traits share (WEP 2026-07-31). `None` for an ordinary `x.m()`, whose
    /// candidates span every trait implemented for the receiver.
    pub required_trait: Option<RequiredTrait>,
}

/// Result of [`Elaborator::resolve_method_call_with`]: the call's result type,
/// plus what a caller passing `call_id: None` needs to file its own record.
pub(super) struct MethodCallOutcome {
    pub type_id: TypeId,
    pub dispatch: Option<DispatchedMethod>,
    pub signature: Option<MethodSignatureFacts>,
}

/// What dispatch selected. Read by the for-of iterator path and the
/// trait-qualified static path, which file their own record.
pub(super) struct DispatchedMethod {
    pub self_kind: ast::SelfKind,
    pub func: FunctionRef,
    /// The declaration dispatch chose. `None` for a builtin or an
    /// auto-derived method, which no declaration backs.
    pub method_def: Option<DefId>,
}

/// A method a newtype inherits from `base`, as the call on `newtype` reads it
/// (`spec-types`, "Method Signature Substitution").
#[derive(Clone, Copy)]
pub(super) struct InheritedFrame {
    pub(super) base: TypeId,
    pub(super) newtype: TypeId,
}

impl InheritedFrame {
    fn to_base(self, tysys: &TypeSystem, ty: TypeId) -> TypeId {
        tysys.substitute_newtype_in_type(ty, self.newtype, self.base)
    }

    pub(super) fn to_newtype(self, tysys: &TypeSystem, ty: TypeId) -> TypeId {
        tysys.substitute_newtype_in_type(ty, self.base, self.newtype)
    }

    pub(super) fn to_newtype_in(self, tysys: &TypeSystem, types: &mut [TypeId]) {
        for ty in types {
            *ty = self.to_newtype(tysys, *ty);
        }
    }

    /// `types` as a solve of the method's own slots reads them: at the base
    /// where the method is inherited, else as they are.
    fn solved_at<'t>(
        frame: Option<Self>,
        tysys: &TypeSystem,
        types: &'t [TypeId],
    ) -> Cow<'t, [TypeId]> {
        match frame {
            Some(frame) => types.iter().map(|&t| frame.to_base(tysys, t)).collect(),
            None => Cow::Borrowed(types),
        }
    }
}

/// What one call resolved to, after inference, so a caller's own record says
/// what the ordinary path's would.
pub(super) struct MethodSignatureFacts {
    pub param_is_mut: Vec<bool>,
    pub param_names: Vec<String>,
    pub param_defaults: Vec<Option<ast::Expr>>,
    /// With `type_args` substituted in: what the arguments were checked
    /// against, and what an unannotated closure argument infers from.
    pub param_types: Vec<TypeId>,
    /// The method's own type arguments, the inferred ones included.
    pub type_args: Vec<TypeId>,
    pub self_kind: ast::SelfKind,
    /// The scope `param_defaults` resolve in. `None` only where no declaration
    /// backs the method.
    pub defaults_module: Option<ModuleSource>,
}

impl MethodSignatureFacts {
    /// What the qualified spelling files: this call's type arguments, and the
    /// callee's parameters with the receiver leading each list. The counterpart
    /// of [`CalleeParams::of_signature`], which the ordinary spelling reaches.
    pub(super) fn into_dispatch_parts(self, receiver_type: TypeId) -> (Vec<TypeId>, CalleeParams) {
        let mut param_is_mut = vec![self.self_kind == ast::SelfKind::MutRef];
        param_is_mut.extend(self.param_is_mut);
        let mut param_defaults: Vec<(String, Option<ast::Expr>)> = vec![("self".to_string(), None)];
        param_defaults.extend(self.param_names.into_iter().zip(self.param_defaults));
        let mut param_types = vec![receiver_type];
        param_types.extend(self.param_types);
        (
            self.type_args,
            CalleeParams {
                param_is_mut,
                param_defaults,
                param_types,
                self_in_args: true,
                defaults_module: self.defaults_module,
            },
        )
    }
}

impl MethodCallOutcome {
    fn no_dispatch(type_id: TypeId) -> Self {
        Self {
            type_id,
            dispatch: None,
            signature: None,
        }
    }
}

impl<H: CompilerHost> Elaborator<'_, H> {
    /// The trait bounds `ty` carries, which answer a method or an operator on
    /// it: a type parameter's declared ones, or those the trait's
    /// `type A: Bound` puts on the projection `ty`. Empty for any other type.
    ///
    /// A projection's are the declaration's own, read in its trait's frame
    /// at the projection: `Self` its base, the trait's parameters the
    /// arguments it was reached at, the family's parameters its arguments.
    /// Which of them it carries is the signature's to say
    /// ([`TypeTable::says_at`]), here as in [`TypeTable::projection_bounds`];
    /// the declaration only spells them. A binding reading a trait parameter
    /// the projection does not know is left out.
    pub(super) fn carried_bounds(&self, ty: TypeId) -> Vec<ScopedBound> {
        let tt = self.tysys.type_table.borrow();
        if util::bound_param(&tt, ty).is_some() {
            return self.annotate_ctx.trait_ctx.bounds(&tt, BoundsOf::Type(ty));
        }
        let ResolvedType::AssocTypeProjection {
            param_id,
            assoc_name,
            args,
            owning_trait,
            trait_args,
            ..
        } = tt.get(ty).clone()
        else {
            return Vec::new();
        };
        // Grouping a pack's run mints its tuple in the table.
        drop(tt);
        let declaring = self.declaring_space(owning_trait, &assoc_name, trait_args.as_deref());
        let tt = self.tysys.type_table.borrow();
        let decl = self
            .tysys
            .trait_env
            .assoc_type_decl(&owning_trait, &assoc_name)
            .expect("a projection's trait declares its associated type");
        let written_self = Some(SelfBinding::of_static(param_id, Some(owning_trait)));
        let mut space = declaring.space.clone();
        let resolutions = &self.tysys.resolutions;
        space.extend(
            decl.type_params
                .iter()
                .map(|param| ParamRef::declared(param, resolutions))
                .zip(args.iter().copied()),
        );
        let sig = tt
            .assoc_type_sig(owning_trait, &assoc_name)
            .expect("a projection's signature is built before a method is looked up on it");
        // `sig.bounds` was read off these, one per bound naming a trait.
        let written: Vec<&ast::TraitBound> = decl
            .bounds
            .iter()
            .filter(|bound| {
                bound.names_a_trait() && self.tysys.resolutions.bound_decl(bound).is_some()
            })
            .collect();
        assert_eq!(
            written.len(),
            sig.bounds.len(),
            "a signature's bounds are its declaration's naming a trait"
        );
        written
            .into_iter()
            .zip(&sig.bounds)
            .filter(|(_, typed)| tt.says_at(sig, typed, trait_args.is_some()))
            .map(|(bound, _)| {
                let mut bound = bound.clone();
                bound
                    .assoc_types
                    .retain(|binding| !declaring.reads_unknown(&binding.ty));
                ScopedBound::new(bound, written_self).in_space(space.clone())
            })
            .collect()
    }

    /// What the call `call` selected through a declared bound, where the walk
    /// is a trait's default body standing on one impl: as its author's reading
    /// selected it ([`Elaborator::abstract_selections`]).
    pub(super) fn abstract_selection(&self, call: AstId) -> Option<AbstractSelection> {
        let selections = self.annotate_ctx.trait_ctx.abstract_selections.as_ref()?;
        selections.get(&call).cloned()
    }

    /// `args`, written in the frame of the trait declaring the default body
    /// under walk, at the impl that body stands on: the trait's `Self` is the
    /// impl's target, and each of its parameters the argument the impl writes.
    fn at_impl_frame(&self, args: &[TypeId]) -> Vec<TypeId> {
        let trait_ctx = &self.annotate_ctx.trait_ctx;
        let (Some(declaring), Some(self_type)) = (trait_ctx.self_trait, trait_ctx.self_type) else {
            unreachable!("a default body is walked for one trait's impl on one target")
        };
        let mut table = self.tysys.type_table.borrow_mut();
        let frame = Arc::clone(
            table
                .trait_frame(declaring)
                .expect("a trait's frame is registered before a body reads it"),
        );
        let slots = table.frame_slots(&frame, self_type, &trait_ctx.self_trait_args);
        args.iter()
            .map(|&arg| table.substitute_type_params(arg, &slots))
            .collect()
    }

    pub(super) fn resolve_method_call(
        &mut self,
        method_call: &ast::MethodCallExpr,
        ctx: &mut FunctionContext,
        expected_type: Option<TypeId>,
    ) -> TypeId {
        let subscripts: Vec<AstId> = receiver_subscripts_of(&method_call.receiver)
            .iter()
            .map(|index| index.id)
            .collect();
        let ctx = &mut ctx.marking_receiver(&subscripts);
        self.resolve_projection(
            &method_call.receiver,
            ctx,
            expected_type,
            |this, receiver, _| {
                this.receiver_waits(receiver, &method_call.method, method_call.span, None)
            },
            |this, receiver, ctx| {
                let type_args: Vec<TypeId> = this.resolve_turbofish_args(&method_call.type_args);
                this.resolve_method_call_with(
                    MethodCallInput {
                        receiver,
                        receiver_ast: Some(&method_call.receiver),
                        method_name: &method_call.method,
                        method_id: Some(method_call.method_id),
                        call_id: Some(method_call.id),
                        defaults_site: None,
                        type_args,
                        args: &method_call.args,
                        expected_type,
                        span: method_call.span,
                        required_trait: None,
                    },
                    ctx,
                )
                .type_id
            },
        )
    }

    /// The `&mut T` a receiver that is a `Shared<T>`, a newtype over one or a
    /// reference to either is called through, where no `impl` written for the
    /// cell or for a newtype naming it gives it `method_name` where its bounds
    /// hold: a `T` that is itself such a cell is read through in turn. `None`
    /// for any other receiver, and for the cell's own methods.
    fn cell_receiver_view(&self, receiver: TypeId, method_name: &str) -> Option<TypeId> {
        let mut held = None;
        'cells: loop {
            let mut link = {
                let tt = self.tysys.type_table.borrow();
                let link = tt.peel_spelled_refs(held.unwrap_or(receiver));
                if !tt.is_cell(link) {
                    break;
                }
                link
            };
            loop {
                if self.gives_method(link, method_name) {
                    break 'cells;
                }
                let tt = self.tysys.type_table.borrow();
                match tt.get(link) {
                    ResolvedType::Shared(inner) => {
                        held = Some(*inner);
                        break;
                    }
                    _ => link = tt.link_below(link).expect("a cell's chain ends at it"),
                }
            }
        }
        held.map(|held| self.tysys.type_table.borrow_mut().make_mut_ref(held))
    }

    /// The reference a newtype `receiver` wraps, where the nearest link
    /// `answering` names is not one of the newtypes above it: the call is then
    /// the reference's own, made on that reference (`spec-types`, "A Newtype
    /// over a Reference"). `None` for any other receiver.
    pub(super) fn wrapped_reference_view(
        &mut self,
        receiver: TypeId,
        answering: impl FnOnce(&mut Self) -> Option<u32>,
    ) -> Option<TypeId> {
        // Behind a spelled `&`, the reference the newtype wraps does not
        // answer for the one around it, so only the newtype itself is viewed.
        // A cell's view is the cell's own.
        if !self.tysys.wraps_reference(receiver)
            || self.tysys.type_table.borrow().reference(receiver).is_none()
        {
            return None;
        }
        // Each newtype is a link, and the reference it reaches shares the
        // link past the last of them.
        let (wrapped, wrapped_link) = {
            let tt = self.tysys.type_table.borrow();
            let mut link = receiver;
            let mut count = 0;
            loop {
                link = tt
                    .link_below(link)
                    .expect("a newtype over a reference reaches it");
                count += 1;
                if tt.is_spelled_reference(link) {
                    break (link, count);
                }
            }
        };
        match answering(self) {
            Some(link) if link < wrapped_link => None,
            _ => Some(wrapped),
        }
    }

    /// [`Self::wrapped_reference_view`] for `receiver.method_name(…)`: the
    /// reference the call is made on, where neither an inherent method nor an
    /// impl answers at one of the newtype's own links.
    pub(super) fn method_receiver_view(
        &mut self,
        receiver: TypeId,
        method_name: &str,
    ) -> Option<TypeId> {
        self.wrapped_reference_view(receiver, |this| {
            let inherent = this
                .lookup_method_info(receiver, method_name)
                .map(|info| this.inherent_link(receiver, info.owner));
            let traits = this.trait_answering_link(receiver, None, method_name, None);
            inherent.into_iter().chain(traits).min()
        })
    }

    /// Whether an `impl` written for `receiver` gives it `method_name`: a
    /// newtype's own, not its base's.
    fn gives_method(&self, receiver: TypeId, method_name: &str) -> bool {
        self.own_impl_applies(receiver, |env, key| {
            env.blocks_with_method_by_receiver(key, method_name)
                .collect()
        })
    }

    /// Whether one of the `impl` blocks `written` selects among those written
    /// for `receiver` applies, its bounds holding for the arguments `receiver`
    /// itself declares.
    fn own_impl_applies(
        &self,
        receiver: TypeId,
        written: impl FnOnce(&TraitEnv, &Receiver) -> Vec<DefId>,
    ) -> bool {
        let (key, args) = {
            let tt = self.tysys.type_table.borrow();
            let args = tt
                .declared_type_args(receiver)
                .filter(|args| !args.is_empty());
            (tt.impl_receiver_key(receiver), args)
        };
        let trait_env = Arc::clone(&self.tysys.trait_env);
        written(&trait_env, &key)
            .into_iter()
            .any(|block| self.impl_block_applies(block, receiver, args.as_deref()))
    }

    /// Dispatch a method call from an already-resolved receiver TIR. See
    /// [`MethodCallInput`] for the contract.
    pub(super) fn resolve_method_call_with(
        &mut self,
        input: MethodCallInput<'_>,
        ctx: &mut FunctionContext,
    ) -> MethodCallOutcome {
        let MethodCallInput {
            mut receiver,
            receiver_ast,
            method_name,
            method_id,
            call_id,
            defaults_site,
            type_args,
            args: args_ast,
            expected_type,
            span,
            required_trait,
        } = input;
        // NOTE: args are resolved later (after method lookup) to enable literal coercion
        // using the method's parameter types as expected types.

        // What the receiver's own call owes may be what settles its type.
        if self.type_has_infer_hole(receiver) {
            self.run_obligations();
            receiver = self.apply_infer_holes(receiver);
        }

        // A method a cell does not have is the method of what it holds, called
        // on the `&mut` the cell is stored as: no path to the cell refuses the
        // write, so the receiver's own place is not judged.
        let receiver_ast = match self.cell_receiver_view(receiver, method_name) {
            Some(view) => {
                receiver = view;
                None
            }
            None => receiver_ast,
        };

        // A diagnostic names the receiver as written. A qualified call takes
        // no newtype for its receiver, so only a method call views one.
        let named_receiver = receiver;
        let wrapped = if required_trait.is_none() {
            self.method_receiver_view(receiver, method_name)
        } else {
            None
        };
        let through_wrapped = wrapped.is_some();
        if let Some(wrapped) = wrapped {
            receiver = wrapped;
        }

        // Base (non-ref) type for method lookup. `mut`: deferred-inference may
        // concretise the receiver below.
        let mut base_type_id = self.tysys.get_base_type(receiver);

        // The receiver's fault is reported where it arose; only the arguments
        // can still say something new.
        if base_type_id == TypeTable::ERROR {
            let error = self.resolve_args_without_callee(args_ast, ctx);
            return MethodCallOutcome::no_dispatch(error);
        }

        // A default body's author reached this call through a bound, which
        // names its trait as a qualified call names one.
        let selection = match (&required_trait, call_id) {
            (None, Some(call)) => self.abstract_selection(call),
            _ => None,
        };
        let declared_trait = selection.as_ref().map(|s| {
            let mut required = self.tysys.required_trait(s.trait_decl);
            let args = match &s.trait_args {
                Some(args) => self.at_impl_frame(args),
                None => self.annotate_ctx.trait_ctx.self_trait_args.clone(),
            };
            if !args.is_empty() {
                required.args = Some(args);
            }
            required
        });
        // A qualified call names one trait, so the inherent-method step — a
        // different namespace — is skipped; only that trait's impls may
        // answer. The ref-impl priority step still runs (with the filter):
        // it is trait-impl lookup too, and skipping it would send
        // `IntoIterator::into_iter(&list)` to the base type's impl where
        // `(&list).into_iter()` selects `impl IntoIterator for &List<T>`.
        let required_trait = required_trait.as_ref().or(declared_trait.as_ref());

        // The handle argument-directed selection classifies through (WEP
        // 2026-07-31). Constructing it costs nothing: a class is synthesized
        // only if the candidate set turns out to be an overload set.
        let mut probe = ArgProbe::new(args_ast, ctx, expected_type);

        // Where the receiver is declared, which is where its inherent methods live.
        // `v128` has no prelude impl block of its own, and lookup finds its
        // `core:simd` methods by name from this key anyway.
        let struct_module = self
            .tysys
            .type_table
            .borrow()
            .impl_home(base_type_id)
            .unwrap_or_else(|| self.current_module_source.clone());

        let receiver_type_args_for_trait = self.tysys.impl_position_args(base_type_id);

        let mut method_info: Option<MethodInfo> = None;
        let mut trait_name: Option<FqTraitName> = None;
        let mut trait_impl_module_source: Option<ModuleSource> = None;
        let mut blanket_binder: Option<FqTypeName> = None;
        let mut trait_impl_struct_name: Option<FqTypeName> = None;
        let mut matched_impl_decl: Option<DefId> = None;
        // `Some` when the ref-priority path below adopts a `&T` / `&mut T` impl,
        // so `base_struct_name` (then `"&"` / `"&mut"`) keys back to its typed
        // `Receiver::Ref` without re-inspecting the string.
        let mut matched_ref_kind: Option<RefKind> = None;
        let is_ref = self
            .tysys
            .type_table
            .borrow()
            .is_spelled_reference(receiver);

        // An inherent method shadows the trait impls at its link of the
        // newtype chain and every link past it; a trait impl at a nearer link
        // answers instead. A qualified call names a trait, which no inherent
        // method answers for.
        let inherent = if required_trait.is_none() {
            self.lookup_method_info(receiver, method_name)
                .map(|info| (self.inherent_link(base_type_id, info.owner), info))
        } else {
            None
        };
        let trait_answers_nearer = |this: &Self, through_ref: Option<bool>| match &inherent {
            None => true,
            Some((link, _)) => {
                this.trait_answers_before(base_type_id, through_ref, method_name, *link)
            }
        };

        // If receiver is a reference type, try ref-type trait impls first.
        // e.g., impl IntoIterator for &List<T> takes priority over impl IntoIterator for List<T>.
        // A blanket over references (`impl Inspect for &T`) is preferred only
        // where `answers_reference_receiver` says it answers this receiver.
        // A default body's call whose author reached the bound's subject
        // through a reference reads the subject, so the reference the author
        // wrote selects no `&T` impl. The subject may be a reference itself,
        // where `Self` is the `&T` an impl was written for.
        let subject = if selection.as_ref().is_some_and(|s| s.through_ref) {
            self.tysys.type_table.borrow().spelled_ref_pointee(receiver)
        } else {
            Some(receiver)
        };
        let subject_ref_kind = subject
            .and_then(|s| RefKind::from_resolved(&self.tysys.type_table.borrow().get(s).clone()));
        // A lookup that reported why it cannot answer leaves the call nothing
        // more to report.
        let mut reported = false;
        // A call that cannot choose its impl yet waits for the receiver to
        // settle, typed by the trait's declaration meanwhile. It waits only
        // where its dispatch is recorded, for the sweep to rewrite, and where
        // no trait is named, which a qualified call would have to keep to.
        let mut waits_for_selection = false;
        let can_wait = call_id.is_some() && required_trait.is_none();
        // A reference blanket's `&self` method, which answers where the
        // referent has no method of the name: both would read the same value,
        // and the referent's is the direct one. A `&mut self` one is not
        // adopted: it would write to a copy of the reference.
        let mut behind_referent = None;
        // The same of a choice among such methods the lookup left undecided:
        // the call waits for it only where the referent has no method.
        let mut undecided_behind_referent = None;
        if let Some(ref_kind) = subject_ref_kind
            && trait_answers_nearer(self, Some(ref_kind == RefKind::Mut))
        {
            let result = self.find_trait_method_for_type(
                &ImplTargetKey::Ref(ref_kind),
                method_name,
                receiver_type_args_for_trait.as_deref(),
                Some(base_type_id),
                span,
                required_trait,
                Some(ArgSource::Exprs(&mut probe)),
            );
            let subject = subject.expect("a reference kind is read off the subject");
            let ref_depth = self.tysys.type_table.borrow().spelled_ref_depth(subject);
            let result = if ref_depth == 1 && self.undecided_behind_referent(&result, method_name) {
                undecided_behind_referent = Some((ref_kind, subject, result));
                TraitLookup::Missing
            } else {
                result
            };
            let result = match self.wait_or_decide(
                result,
                can_wait,
                subject,
                base_type_id,
                method_name,
                span,
            ) {
                Ok((declared, mut info)) => {
                    waits_for_selection = true;
                    info.is_ref_impl = true;
                    trait_name = Some(declared);
                    matched_ref_kind = Some(ref_kind);
                    method_info = Some(info);
                    TraitLookup::Missing
                }
                Err(result) => result,
            };
            reported |= matches!(result, TraitLookup::Reported);
            if let Some(trait_match) = result.found() {
                if trait_match.answers_reference_receiver(ref_depth) {
                    let adopted = self.adopt_ref_match(trait_match, base_type_id);
                    matched_impl_decl = adopted.matched_impl_decl;
                    trait_impl_struct_name = adopted.trait_impl_struct_name;
                    matched_ref_kind = Some(ref_kind);
                    trait_name = Some(adopted.trait_name);
                    method_info = Some(adopted.info);
                    trait_impl_module_source = adopted.trait_impl_module_source;
                    blanket_binder = adopted.blanket_binder;
                } else if ref_depth == 1 && trait_match.answers_behind_referent() {
                    behind_referent = Some((ref_kind, trait_match));
                }
            }
        }

        // Reachable through both the `extends` chain and a trait impl: picking
        // either side rebinds call sites when the other grows the name. Asked
        // of the receiver alone, so no resolution order can hide one of them —
        // a `&T` impl resolves first, and is keyed by its reference kind
        // rather than by the receiver's declaration, so both keys are asked.
        // The qualified forms have returned above.
        let colliding_trait = |this: &Self| {
            let value_key = this.impl_target_of(base_type_id);
            this.tysys
                .trait_impl_declaring(&value_key, method_name)
                .or_else(|| {
                    let kind = RefKind::from_resolved(
                        &this.tysys.type_table.borrow().get(receiver).clone(),
                    )?;
                    this.tysys
                        .trait_impl_declaring(&ImplTargetKey::Ref(kind), method_name)
                })
        };
        if required_trait.is_none()
            && let Some(def) = self.tysys.type_table.borrow().nominal_def(base_type_id)
            && self.tysys.type_table.borrow().is_unrestricted_resource(def)
            && let Some((declaring, _)) = self.tysys.resource_instance_method(def, method_name)
            && let Some(trait_name) = colliding_trait(self)
        {
            let _ = self.emit(TypeError::AmbiguousResourceMethod {
                method: method_name.to_string(),
                resource: self.tysys.resolutions.defs().name(declaring).to_string(),
                trait_name,
                span,
            });
        }

        // Look up method info based on receiver type (inherent + base type trait methods)
        if method_info.is_none() && inherent.is_some() && !trait_answers_nearer(self, None) {
            method_info = inherent.map(|(_, info)| info);
            if let Some(def) = method_info.as_ref().and_then(|info| info.impl_block) {
                self.require_selected_impl_bounds(def, base_type_id, span);
            }
        }

        // Fall back to base type trait methods
        let lookup = if method_info.is_none() && !reported {
            self.find_trait_method_for_type(
                &self.impl_target_of(base_type_id),
                method_name,
                receiver_type_args_for_trait.as_deref(),
                Some(base_type_id),
                span,
                required_trait,
                Some(ArgSource::Exprs(&mut probe)),
            )
        } else {
            TraitLookup::Missing
        };
        let lookup = match self.wait_or_decide(
            lookup,
            can_wait,
            base_type_id,
            base_type_id,
            method_name,
            span,
        ) {
            Ok((declared, info)) => {
                waits_for_selection = true;
                trait_name = Some(declared);
                method_info = Some(info);
                TraitLookup::Missing
            }
            Err(lookup) => lookup,
        };
        reported |= matches!(lookup, TraitLookup::Reported);
        if let Some(trait_match) = lookup.found() {
            let adopted = self.adopt_trait_match(trait_match, base_type_id, required_trait);
            matched_impl_decl = adopted.matched_impl_decl;
            trait_impl_struct_name = adopted.trait_impl_struct_name;
            trait_name = Some(adopted.trait_name);
            method_info = Some(adopted.info);
            trait_impl_module_source = adopted.trait_impl_module_source;
            blanket_binder = adopted.blanket_binder;
        }

        // `T: Ord` gives `T` its `cmp`, and `type Seq: SerializeSeq` gives
        // `S::Seq` its `element`.
        if method_info.is_none() {
            let bounds = self.carried_bounds(base_type_id);
            if !bounds.is_empty()
                && let Some((found_trait, info)) = self.find_method_in_trait_bounds(
                    call_id,
                    is_ref,
                    &bounds,
                    method_name,
                    base_type_id,
                    span,
                    required_trait,
                    ArgSource::Exprs(&mut probe),
                )
            {
                trait_name = Some(found_trait);
                method_info = Some(info);
            }
        }

        if method_info.is_none()
            && !reported
            && let Some((ref_kind, trait_match)) = behind_referent
        {
            for tie in &trait_match.tie_behind_referent {
                let _ = self.emit(tie.clone());
            }
            let adopted = self.adopt_ref_match(trait_match, base_type_id);
            matched_impl_decl = adopted.matched_impl_decl;
            trait_impl_struct_name = adopted.trait_impl_struct_name;
            matched_ref_kind = Some(ref_kind);
            trait_name = Some(adopted.trait_name);
            method_info = Some(adopted.info);
            trait_impl_module_source = adopted.trait_impl_module_source;
            blanket_binder = adopted.blanket_binder;
        }
        if method_info.is_none()
            && !reported
            && let Some((ref_kind, subject, lookup)) = undecided_behind_referent
        {
            match self.wait_or_decide(lookup, can_wait, subject, base_type_id, method_name, span) {
                Ok((declared, mut info)) => {
                    waits_for_selection = true;
                    info.is_ref_impl = true;
                    trait_name = Some(declared);
                    matched_ref_kind = Some(ref_kind);
                    method_info = Some(info);
                }
                Err(decided) => {
                    assert!(
                        matches!(decided, TraitLookup::Reported),
                        "an undecided lookup that cannot wait is reported"
                    );
                    reported = true;
                }
            }
        }

        // Selection is over; the classes come out of the probe so the arguments
        // can be elaborated (which needs `ctx` mutably) and then checked. A
        // waiting call selects later from every class.
        if waits_for_selection {
            for index in 0..probe.len() {
                probe.class(self, index);
            }
        }
        let synthesized = probe.take_classes();

        // Get method info (error if method not found)
        // Track whether the lookup actually found a real method. The
        // error-recovery branch below fabricates a placeholder MethodInfo
        // so resolution can continue past a diagnostic, but the
        // FunctionRef we then build mangles a non-existent method
        // against the receiver's struct module — we MUST NOT record that
        // as a successful dispatch in `sem.types.method_dispatch`, or
        // reify would try to lower a call to a function that does not exist.
        let method_found = method_info.is_some();
        let MethodInfo {
            method_def: dispatched_method_def,
            impl_block: dispatched_impl_block,
            mut return_type,
            self_kind,
            param_types,
            param_is_mut,
            owner,
            cm_name,
            is_ref_impl,
            method_type_param_ids,
            method_own_params,
            impl_module: inherent_impl_module,
            from_concrete_impl,
            param_defaults,
            param_names,
            consumes_self,
            inherent,
            defaults_module,
            impl_type_bindings,
            inferred_impl_slots,
            impl_slot_args,
            trait_args,
        } = if let Some(info) = method_info {
            info
        } else {
            if !reported
                && !self.report_unmet_impl_bound(receiver, span, |s, def| {
                    s.impl_offers_method(def, method_name, required_trait)
                })
            {
                let type_name = self.tysys.type_table.borrow().name(base_type_id);
                let hint = [OnBoundTrait::Ord, OnBoundTrait::Hash]
                    .into_iter()
                    .find_map(|tr| {
                        let trait_ = self.tysys.compiler_trait_def(tr.compiler_item());
                        self.tysys
                            .trait_declares_method(trait_, method_name, |_| true)
                            .then(|| self.tysys.comparison_withheld_note(tr, base_type_id))?
                    });
                let _ = self.emit(TypeError::MethodNotFound {
                    type_name,
                    method_name: method_name.to_string(),
                    hint: hint.unwrap_or_default(),
                    span,
                });
            }
            let error = self.resolve_args_without_callee(args_ast, ctx);
            return MethodCallOutcome::no_dispatch(error);
        };

        // Whether the receiver is read or written is the method's to say, so it
        // is settled here, before the arguments. A `&mut self` method writes
        // it, so a subscript the receiver place passes through is the `&mut`
        // subscript an assignment takes: a copy would take the mutation and
        // throw it away. The indexing traits a container implements at one key
        // agree on the element, so the place written is of the type the
        // method was found on.
        if let Some(place) = receiver_ast {
            if self_kind == ast::SelfKind::MutRef && !is_ref_impl {
                self.resolve_written(Write::Receiver(place), ctx);
            } else if self.refuse_unread_receiver(place, ctx) {
                let error = self.resolve_args_without_callee(args_ast, ctx);
                return MethodCallOutcome::no_dispatch(error);
            }
        }

        // An `#[unavailable]` reserves a name, not a signature, so checking the
        // arguments against its parameters would report on a shape that means
        // nothing.
        if let Some(def) = dispatched_method_def
            && self.report_unavailable(def, span)
        {
            let error = self.resolve_args_without_callee(args_ast, ctx);
            return MethodCallOutcome::no_dispatch(error);
        }

        // Before anything counts slots, since a pack's arguments are one per
        // element until they are grouped.
        let mut type_args = type_args;
        if self.group_variadic_type_args_of(method_name, &method_own_params, &mut type_args, span) {
            return MethodCallOutcome::no_dispatch(TypeTable::ERROR);
        }
        // An argument reaches a pack through a parameter and an expected type
        // through the return, so closing either empty answers the call first.
        let mut reached = self.tysys.packs_args_reach(&param_types, args_ast.len());
        if expected_type.is_some() {
            reached.extend(self.tysys.type_table.borrow().packs(return_type));
        }
        self.settle_unreached_packs(
            &method_own_params,
            &method_type_param_ids,
            &mut type_args,
            &reached,
        );

        self.check_inherent_member_visibility(
            dispatched_method_def.filter(|_| inherent),
            MemberOwner::Type(base_type_id),
            method_name,
            ImplMemberKind::Method,
            call_id,
            span,
        );

        // `Tuple.len()` needs no call: reify folds it to a literal, or leaves
        // the fold to monomorphization when a `..T` pack makes the arity
        // unknown. Either way the type is the same.
        if method_name == "len" && self.tysys.type_table.borrow().is_tuple(base_type_id) {
            return MethodCallOutcome::no_dispatch(TypeTable::I32);
        }

        // `Tuple.zip()` transposes a tuple-of-tuples,
        // `[[A0, A1], [B0, B1]]` → `[[A0, B0], [A1, B1]]`. Reify expands it,
        // or leaves the expansion to monomorphization when a `..T` pack is
        // present; `return_type` already says what it yields.
        if method_name == "zip" && self.tysys.type_table.borrow().is_tuple(base_type_id) {
            if let Some(row) = self.tysys.zip_row_of_unprovable_arity(base_type_id) {
                let _ = self.emit(TypeError::ZipOverUnequalPacks { row, span });
                return MethodCallOutcome::no_dispatch(TypeTable::ERROR);
            }
            return MethodCallOutcome::no_dispatch(return_type);
        }

        // Static methods (no self parameter) cannot be called with instance method syntax.
        // e.g., `obj.static_method()` should be `Type::static_method()` instead.
        if self_kind == ast::SelfKind::None {
            let type_name = self.tysys.type_table.borrow().name(base_type_id);
            let _ = self.emit(TypeError::MethodNotFound {
                type_name: type_name.clone(),
                method_name: method_name.to_string(),
                hint: format!(
                    "'{method_name}' is a static method; use {type_name}::{method_name}() instead"
                ),
                span,
            });
            return MethodCallOutcome::no_dispatch(TypeTable::ERROR);
        }

        // A method inherited from a newtype's base reads the base as the newtype:
        // `Point::clone_point() -> Point` is `Location::clone_point() -> Location`.
        // The method's own slots are solved at the base first, so an occurrence
        // only the solve makes the base becomes the newtype too.
        let inherited = owner.newtype_base().map(|base| InheritedFrame {
            base,
            newtype: self.tysys.get_base_type(receiver),
        });
        let mut expected_param_types = param_types;
        if let Some(frame) = inherited {
            frame.to_newtype_in(&self.tysys, &mut expected_param_types);
        }
        self.answer_frame_projections_in(&mut expected_param_types);
        return_type = self.answer_frame_projections(return_type);
        let expected_at_base = expected_type
            .map(|expected| inherited.map_or(expected, |f| f.to_base(&self.tysys, expected)));
        let solve_params = InheritedFrame::solved_at(inherited, &self.tysys, &expected_param_types);

        let impl_args = settled_impl_args(&impl_type_bindings);
        // Only the method's own slots: the lookup instantiated the declaring
        // level already, so `Self::Item` is concrete here and `Acc` is not.
        let (mut args, inst) = self.resolve_args_through_slots(
            ctx,
            args_ast,
            &expected_param_types,
            &method_type_param_ids,
            &method_own_params,
            &Instantiation {
                kind: InstanceKind::Method,
                name: method_name,
                span,
                type_args: &type_args,
                self_binding: Some(self.tysys.base_self_binding(
                    receiver,
                    trait_name.as_ref().and_then(FqTraitName::canonical),
                )),
                impl_args: &impl_args,
            },
            expected_at_base.map(|expected| ExpectedReturn {
                declared: return_type,
                expected,
            }),
        );

        // The module that declares this method: the scope its own defaults —
        // parameter values and type-parameter defaults alike — resolve in,
        // since a default may name a type the call site cannot (WEP
        // 2026-04-11). The chain `method_module_source` takes below, without
        // its inherited-owner steps. A default the method did not write itself,
        // a trait's on an impl of it, names its own declaring module.
        let callee_module = defaults_module
            .clone()
            .or_else(|| trait_impl_module_source.clone())
            .or_else(|| inherent_impl_module.clone())
            .unwrap_or_else(|| struct_module.clone());

        let defaults: Vec<(String, Option<Expr>)> = param_names
            .iter()
            .cloned()
            .zip(param_defaults.iter().cloned())
            .collect();
        // The selected impl's own target: a `&A` impl's `Self` is the
        // reference it matched over the base type, which a receiver read
        // through more references than that does not spell.
        let self_type = match matched_ref_kind {
            Some(kind) => self
                .tysys
                .type_table
                .borrow_mut()
                .make_ref_of(kind, base_type_id),
            None => base_type_id,
        };
        let self_binding = SelfBinding::of_static(
            self_type,
            trait_name.as_ref().and_then(FqTraitName::canonical),
        );
        // Solved only where the call leaves a default out. `Iterator::collect`
        // would otherwise resolve `= List<Self::Item>` here, before the call's
        // own inference settles the receiver.
        let mut known = Vec::new();
        if !method_type_param_ids.is_empty() && omits_a_default(args.len(), &defaults) {
            let inst = inst
                .as_ref()
                .expect("a method with slots instantiates them");
            // The arguments meet the parameters at the base, which a newtype
            // receiver's arguments meet.
            let param_types = self.instantiate_types(&solve_params, inst);
            let solve_args = InheritedFrame::solved_at(inherited, &self.tysys, &args);
            known = self.solve_call_in_context(CallSolve {
                slots: &inst.vars,
                param_types: &param_types,
                args: &solve_args,
                raw_args: args_ast,
                ret: None,
            });
            // A pack the arguments did not reach is one the call left nothing
            // over for.
            let reached = self
                .tysys
                .packs_args_reach(&expected_param_types, args.len());
            self.settle_unreached_packs(
                &method_own_params,
                &method_type_param_ids,
                &mut known,
                &reached,
            );
        }
        let default_expected = match &inst {
            Some(inst) => self.instantiate_types(&expected_param_types, inst),
            None => expected_param_types.clone(),
        };
        // A call no source spells and no caller files, such as a for-of's
        // `into_iter()`, has no site to fill a default at, so its every
        // parameter is required.
        let site = defaults_site.or(call_id);
        if let Some(id) = site {
            self.fill_trailing_defaults(
                &mut args,
                &default_expected,
                &defaults,
                callee_module.clone(),
                DefaultCallee::Method {
                    receiver: self_binding,
                    frame: SettledFrame {
                        impl_bindings: impl_type_bindings,
                        trait_args: trait_args.clone(),
                    },
                    own: OwnSlots {
                        params: &method_own_params,
                        ids: &method_type_param_ids,
                        known,
                    },
                },
                DefaultsAt { id, span },
            );
        }

        // Arity, once the declared defaults have filled what they can. A
        // defaulted parameter a spelled call leaves out is optional and the
        // rest are required; the receiver is neither, so `args` and
        // `expected_param_types` count the same list.
        //
        // Here rather than beside the per-argument check below, which waits for
        // inference: a call of the wrong length has no operand list to infer
        // from, and reaches codegen as an invalid module. `method_found`
        // guards it because the recovery `MethodInfo` above declares no
        // parameters, and "expected 0 arguments" is not "no method of that
        // name".
        let optional = match site {
            Some(_) => param_defaults.iter().filter(|d| d.is_some()).count(),
            None => 0,
        };
        let required = expected_param_types.len().saturating_sub(optional);
        if method_found && (args.len() < required || args.len() > expected_param_types.len()) {
            // A qualified call writes the receiver among its arguments; a
            // for-of writes none.
            let receiver_written = usize::from(defaults_site.is_some() && receiver_ast.is_some());
            let _ = self.emit(TypeError::ArgumentCountMismatch {
                expected: expected_param_types.len() + receiver_written,
                found: args.len() + receiver_written,
                span,
            });
            return MethodCallOutcome::no_dispatch(TypeTable::ERROR);
        }

        // Pin a deferred hole that rode a prior binding into an argument
        // (`let v = gen()?; out.push(v)`) against the parameter type.
        //
        // Argument *types* are not checked here: the parameter types still name
        // the method's own slots, which are opaque until inference — which needs
        // these argument types — has run. That check happens once below,
        // against the substituted parameter types.
        for (arg, &expected_type) in args.iter_mut().zip(expected_param_types.iter()) {
            self.pin_arg_hole_against(arg, expected_type);
        }

        self.verify_arg_synthesis(&synthesized, args_ast, ctx, &args, span);

        // Address-taken tracking for an implicit `&mut self` on a
        // primitive local receiver is owned by reify (`reify.rs` method-call
        // arm marks `address_taken_locals` on the TIR it emits); the body walk
        // has no node to mark, since `resolve_ident` answers with a type.

        if self_kind == ast::SelfKind::MutRef && !is_ref_impl {
            self.check_mut_receiver(receiver, receiver_ast, method_name, span, ctx);
        }

        // An impl the reference lookup adopted is for `&X`, whose `Self` holds
        // one reference.
        receiver = adjusted_receiver_type(
            receiver,
            self_kind,
            usize::from(is_ref_impl),
            &self.tysys.type_table,
        );

        let solve_args = InheritedFrame::solved_at(inherited, &self.tysys, &args);
        let (method_type_args, subst_ctx) = self.bind_method_type_args(
            type_args,
            MethodInferenceInput {
                slots: &method_type_param_ids,
                own_params: &method_own_params,
                param_types: &solve_params,
                args: &solve_args,
                raw_args: args_ast,
                decl_return_type: return_type,
                expected_return_type: expected_at_base,
                self_binding,
                declaring_module: Some(callee_module),
                impl_args: &impl_args,
                inst: inst.as_ref(),
                span,
            },
        );

        if !subst_ctx.is_empty() {
            return_type = self.substitute_map_in_frame(&subst_ctx, return_type);
        }
        if let Some(frame) = inherited {
            return_type = frame.to_newtype(&self.tysys, return_type);
        }

        // Deferred-inference solve point: a hole that flowed in from an
        // uninferred generic receiver (`p.get()` in `p.get().unwrap()`) is
        // solved against this call's expected type and concretised *before* the
        // mangling/recording below embeds the receiver type in a name a later
        // TypeId sweep could not fix.
        if let Some(expected) = expected_type
            && (self.type_has_infer_hole(return_type) || self.type_has_infer_hole(receiver))
        {
            self.equate(return_type, expected);
            receiver = self.apply_infer_holes(receiver);
            return_type = self.apply_infer_holes(return_type);
            base_type_id = self.tysys.get_base_type(receiver);
        }
        // A hole may still ride the receiver (a deep chain's intermediate call,
        // `gen().keep().unwrap()`): the recorded name embeds `Type<?hole>`, but
        // the monomorphizer rebuilds names from the receiver type, which the
        // body's sweep concretises once the hole is solved further out.

        // The one place arguments are checked: against the parameter types with
        // this call's type arguments substituted in. Doing it here rather than
        // before inference is what lets `h.two_method<T>(1 as i64, 2 as i32)`
        // report that `T` cannot be both — and what keeps a generic method's
        // own slots, opaque until solved, out of the comparison.
        let mut substituted_param_types: Vec<TypeId> = if method_type_args.is_empty() {
            expected_param_types.clone()
        } else {
            let mut solved: Vec<TypeId> = expected_param_types
                .iter()
                .map(|&t| self.substitute_map_in_frame(&subst_ctx, t))
                .collect();
            if let Some(frame) = inherited {
                frame.to_newtype_in(&self.tysys, &mut solved);
            }
            solved
        };
        if let Some(block) = dispatched_impl_block {
            let given = self.receiver_slots(block, &impl_slot_args, base_type_id);
            self.settle_trait_arg_slots(
                block,
                &given,
                &inferred_impl_slots,
                &mut substituted_param_types,
                &args,
                &mut return_type,
                span,
            );
        }
        if !method_type_args.is_empty() {
            self.recoerce_literal_args(args_ast, &mut args, &substituted_param_types);
        }
        for (i, arg) in args.iter().enumerate() {
            if let Some(&expected) = substituted_param_types.get(i) {
                let value = args_ast.get(i);
                self.typecheck_into_callee(
                    *arg,
                    expected,
                    value.map_or(span, Expr::span),
                    value.map_or(Settles::Variables, Settles::of),
                );
                if let Some(value) = args_ast.get(i) {
                    self.record_widening(value.id(), *arg, expected);
                }
            }
        }

        let func = self.dispatch_function_ref(DispatchSite {
            owner,
            base_type_id,
            method_name,
            trait_name,
            matched_impl_decl,
            matched_ref_kind,
            trait_impl_struct_name,
            trait_impl_module_source,
            inherent_impl_module,
            struct_module,
            blanket_binder,
            dispatched_method_def,
            dispatched_impl_block,
            from_concrete_impl,
            is_ref_impl,
            cm_name,
            impl_slot_args,
            trait_args,
            method_type_args: method_type_args.clone(),
        });

        // Record use->def for jump-to-definition on the method name token.
        // Synthetic call sites (e.g. for-of's `.into_iter()` / `.next()`) pass
        // `method_id == None` so no edge is recorded — the call has no
        // source-level method name to navigate from.
        // The target is the declaration dispatch selected, carried on its
        // signature. A name scan cannot stand in: two impls on one type can
        // declare the same method, and only dispatch knows which answered.
        if let (Some(method_id), Some(def)) = (method_id, dispatched_method_def) {
            self.record_reference_to_decl(method_id, def, span);
        }
        // Record the dispatch decision so reify can emit the same TIR without
        // re-running trait lookup or mangling. Only a caller that files the
        // call under its own site, a qualified call or a for-of, reads the
        // signature facts back, so an ordinary call skips the clones.
        let signature = (method_found && defaults_site.is_some()).then(|| MethodSignatureFacts {
            param_is_mut: param_is_mut.clone(),
            param_names: param_names.clone(),
            param_defaults: param_defaults.clone(),
            param_types: substituted_param_types.clone(),
            type_args: method_type_args.clone(),
            self_kind,
            defaults_module: defaults_module.clone(),
        });
        let dispatch = if method_found {
            // The receiver, a reference, where that `self` is read out of what
            // it points to: the method is the referent's, not one of an impl
            // written for the reference.
            let self_out_of_reference = (consumes_self
                && !is_ref_impl
                && self
                    .tysys
                    .type_table
                    .borrow()
                    .ref_kind(named_receiver)
                    .is_some())
            .then_some(named_receiver);
            let self_copied_out = self_out_of_reference.and_then(|receiver| {
                let (kinds, referent) = self.tysys.type_table.borrow().reference_path(receiver);
                let copies = kinds.contains(&RefKind::Mut)
                    && !self
                        .tysys
                        .is_affine(referent, &self.annotate_ctx.trait_ctx.affine_params());
                copies.then(|| SelfCopiedOut {
                    method: method_name.to_string(),
                    receiver,
                    at: receiver_ast.map_or(span, ast::Expr::span),
                })
            });
            self.record_method_dispatch(
                call_id,
                dispatched_method_def,
                &func,
                self_kind,
                through_wrapped || matches!(owner, MethodOwner::Referent(_)),
                param_is_mut,
                defaults,
                substituted_param_types.clone(),
                return_type,
                method_type_args,
                self_copied_out,
            );
            if waits_for_selection {
                self.wait_for_selection(PendingCall {
                    call: call_id.expect("a call waits only where its dispatch is recorded"),
                    method_id,
                    receiver: base_type_id,
                    ref_kind: matched_ref_kind,
                    method_name: method_name.to_string(),
                    args,
                    classes: synthesized
                        .into_iter()
                        .map(|class| class.expect("a waiting call classed every argument"))
                        .collect(),
                    param_types: substituted_param_types,
                    return_type,
                    expected: expected_type,
                    span,
                });
            }
            // The `method_found` gate keeps the error-recovery placeholder
            // from leaking into the returned dispatch.
            Some(DispatchedMethod {
                self_kind,
                func,
                method_def: dispatched_method_def,
            })
        } else {
            None
        };

        MethodCallOutcome {
            type_id: return_type,
            dispatch,
            signature,
        }
    }

    /// The function `site` names through a blanket over a reference
    /// (`impl<T: Bound> Tr for &T`), which its pointee names: the name
    /// monomorphization gives the same call in a generic body.
    fn ref_blanket_function_ref(&self, site: &DispatchSite<'_>) -> Option<FunctionRef> {
        let block = site.dispatched_impl_block?;
        let blanket = self.tysys.trait_env.blanket_of_block(block)?;
        if !matches!(blanket.receiver, BlanketReceiver::Ref { .. }) {
            return None;
        }
        let generic = LocalMethodName::new_ref(
            site.matched_ref_kind?,
            site.trait_name.clone(),
            site.method_name.to_string(),
        );
        let (info, monomorph_info) = ref_blanket_instance(
            generic,
            site.base_type_id,
            self.apply_infer_holes_each(&site.trait_args),
            self.apply_infer_holes_each(&site.method_type_args),
            &self.tysys.type_table.borrow(),
        );
        Some(FunctionRef {
            module_source: blanket.module.clone(),
            name: info.to_mangled_name(),
            template: self.tysys.trait_env.call_template(block, &info),
            monomorph_info: Some(monomorph_info),
            method_info: Some(info),
        })
    }

    /// The function a call dispatches to once its declaration is chosen,
    /// named after the receiver and the impl that answers it.
    pub(super) fn dispatch_function_ref(&mut self, site: DispatchSite<'_>) -> FunctionRef {
        if let Some(func) = self.ref_blanket_function_ref(&site) {
            return func;
        }
        let DispatchSite {
            owner,
            base_type_id,
            method_name,
            trait_name,
            matched_impl_decl,
            matched_ref_kind,
            trait_impl_struct_name,
            trait_impl_module_source,
            inherent_impl_module,
            struct_module,
            blanket_binder,
            dispatched_method_def,
            dispatched_impl_block,
            from_concrete_impl,
            is_ref_impl,
            cm_name,
            impl_slot_args,
            trait_args,
            method_type_args,
        } = site;
        // For inherited methods (Newtype/Flags), use the actual implementation type's name,
        // since the function is defined on the base type (e.g., Point::sum, not Location::sum).
        let method_impl_type_id = owner.declaring(base_type_id);
        let (
            mut receiver_struct_name,
            mut base_struct_name,
            impl_type_arg_names,
            receiver_type_args,
        ) = match self
            .tysys
            .type_table
            .borrow()
            .get(method_impl_type_id)
            .clone()
        {
            ResolvedType::Struct { .. }
            | ResolvedType::Variant { .. }
            | ResolvedType::Resource { .. }
            | ResolvedType::Tuple(_)
            | ResolvedType::BuiltinArray(_)
            | ResolvedType::Shared(_)
                if let Some(type_args) = self
                    .tysys
                    .type_table
                    .borrow()
                    .nominal_type_args(method_impl_type_id) =>
            {
                let tt = self.tysys.type_table.borrow();
                // Qualify the base and the arguments alike, so a concrete-generic
                // impl's method name matches its definition (issue #1348). A
                // tuple keeps the `[a,b]` spelling every other namespace gives it.
                let type_arg_names: Vec<FqTypeName> = type_args
                    .iter()
                    .map(|t| tt.fq_type_name_solved(*t))
                    .collect();
                let base = if tt.is_tuple(method_impl_type_id) {
                    FqTypeName::tuple(Vec::new())
                } else {
                    tt.fq_base_type_name(method_impl_type_id)
                };
                let mangled = base.clone().with_args(type_arg_names.clone());
                (mangled, base, type_arg_names, Some(type_args))
            }
            // Named by its declaring module: a bare head names no definition,
            // and re-resolution would peel past the impl to the base. A block
            // written at one instantiation is named at it, as a struct's is.
            ResolvedType::Newtype { def, .. } if matched_impl_decl == Some(def) => {
                let tt = self.tysys.type_table.borrow();
                let base = tt.fq_base_type_name(method_impl_type_id);
                let name = if from_concrete_impl {
                    tt.fq_type_name(method_impl_type_id)
                } else {
                    base.clone()
                };
                (name, base, vec![], None)
            }
            // The newtype's own arguments, not the base's: a base may re-shape
            // them, and the `impl` header names the newtype.
            ResolvedType::Newtype { type_args, .. } if !type_args.is_empty() => {
                let head = self
                    .tysys
                    .type_table
                    .borrow()
                    .fq_base_type_name(method_impl_type_id);
                let type_arg_names: Vec<FqTypeName> = type_args
                    .iter()
                    .map(|t| self.tysys.type_table.borrow().fq_type_name_solved(*t))
                    .collect();
                let mangled = head.clone().with_args(type_arg_names.clone());
                (mangled, head, type_arg_names, Some(type_args))
            }
            _ => {
                let name = self
                    .tysys
                    .type_table
                    .borrow()
                    .fq_type_name(method_impl_type_id);
                let head = name.head_only();
                (name, head, vec![], None)
            }
        };

        // A trait impl on a head the owner does not name (a `&T` impl, or one
        // no newtype link of the receiver carries) names the call after the
        // impl's target.
        if let Some(impl_name) = trait_impl_struct_name {
            receiver_struct_name.clone_from(&impl_name);
            base_struct_name = impl_name;
        }

        let mangled_method_name =
            MethodName::format_local(&receiver_struct_name, trait_name.as_ref(), method_name);
        // The block's slots name the instance, so the receiver, a projection
        // included, waits on no substitution to pick one.
        let keyed_by_slots = !impl_slot_args.is_empty();
        let trait_args = self.apply_infer_holes_each(&trait_args);

        // Build monomorph_info for method calls on generic types or with method type args
        let monomorph_info = if from_concrete_impl {
            // A method from a concrete instantiation impl (`impl List<u8>`) is a
            // per-instantiation concrete function (`List<u8>::method`), not an
            // impl-level template. If the method has NO type params of its own,
            // it is fully concrete — call it directly (no monomorph_info) so
            // cross-module inclusion / DCE / WIR resolution handle it and
            // distinct instantiations stay distinct. If it DOES have method-level
            // type params (`impl List<u8> { fn f<T>() }`), it still needs
            // monomorphization over those — keyed by the per-instantiation
            // template name with NO impl type args (the receiver is concrete).
            if method_type_args.is_empty() {
                None
            } else {
                let generic_name = MethodName::format_local(
                    &receiver_struct_name,
                    trait_name.as_ref(),
                    method_name,
                );
                Some(MonomorphInfo {
                    generic_name,
                    impl_type_args: vec![],
                    method_type_args: method_type_args.clone(),
                    is_blanket: false,
                })
            }
        } else if keyed_by_slots {
            Some(MonomorphInfo {
                generic_name: MethodName::format_local(&base_struct_name, None, method_name),
                impl_type_args: self.apply_infer_holes_each(&impl_slot_args),
                method_type_args: method_type_args.clone(),
                is_blanket: false,
            })
        } else if let Some(binder) = blanket_binder {
            Some(self.blanket_monomorph_info(
                MethodName::format_local(&binder, trait_name.as_ref(), method_name),
                dispatched_impl_block,
                base_type_id,
                &trait_args,
                method_type_args.clone(),
            ))
        } else if receiver_type_args.is_some() || !method_type_args.is_empty() {
            let generic_name = MethodName::format_local(&base_struct_name, None, method_name);
            Some(MonomorphInfo {
                generic_name,
                impl_type_args: receiver_type_args.unwrap_or_default(),
                method_type_args: method_type_args.clone(),
                is_blanket: false,
            })
        } else {
            None
        };

        // Convert method type args to string names for method_info
        // Use inferred type args if available, otherwise use explicit type args
        let method_type_arg_names: Vec<FqTypeName> = method_type_args
            .iter()
            .map(|t| self.tysys.type_table.borrow().fq_type_name(*t))
            .collect();

        // Build method_info with base struct name, then apply impl and method type args
        let base_receiver = match matched_ref_kind {
            Some(kind) => Receiver::of_ref_impl(kind, &receiver_struct_name),
            None => Receiver::Type(base_struct_name),
        };
        let mut method_info =
            LocalMethodName::of(base_receiver, trait_name, method_name.to_string())
                .with_type_args(&impl_type_arg_names, &method_type_arg_names);
        // A receiver that is a type parameter is dispatched again at each
        // instance, and the trait arguments set the slots of the block found
        // there that only they name.
        if keyed_by_slots {
            method_info.trait_type_args = trait_args;
        } else {
            self.tysys.type_table.borrow().mark_receiver(
                &mut method_info,
                base_type_id,
                &trait_args,
            );
        }
        method_info.is_ref_impl = is_ref_impl;
        method_info.cm_name = cm_name;

        let template = match (dispatched_method_def, dispatched_impl_block) {
            (Some(def), Some(block)) => Some(TemplateId::in_block(def, block)),
            // A resource's own method, which no impl block holds.
            (Some(def), None) => Some(self.tysys.signatures.declared_template(def)),
            (None, _) => trait_impl_module_source
                .clone()
                .map(|module| TemplateId::derived(module, &method_info)),
        };

        // `module_source` is the body's home module. The body lives:
        //   1. In the trait-impl block's module for cross-module trait impls
        //      (e.g. `impl Display for String` in `core:prelude/format`).
        //   2. In the declaring type's module when the method was inherited —
        //      through a newtype (`type MyArray<T> = List<T>`; `arr.len()`
        //      reaches `List::len` in `core:prelude/array`, not the newtype's
        //      module) or through an `extends` chain.
        //   3. In the receiver type's module otherwise — inherent methods
        //      live alongside the type they're declared on.
        let method_module_source = trait_impl_module_source
            // Inherent methods: the body lives in the module that declares the
            // `impl` block, which may differ from the receiver type's module
            // (a user-written `impl List<u8>` on the prelude `List`). Prefer
            // that so cross-module inherent impls resolve.
            .or_else(|| inherent_impl_module.clone())
            .or_else(|| {
                owner
                    .inherited()
                    .and_then(|base_id| self.tysys.type_table.borrow().impl_home(base_id))
            })
            .unwrap_or(struct_module);

        FunctionRef {
            module_source: method_module_source,
            name: mangled_method_name,
            template,
            monomorph_info,
            method_info: Some(method_info),
        }
    }

    /// The link of `receiver`'s newtype chain whose inherent impl declares the
    /// method `owner` says answered: 0 for the receiver's own. A reference a
    /// newtype wraps is no link of its own.
    pub(super) fn inherent_link(&self, receiver: TypeId, owner: MethodOwner) -> u32 {
        let declaring = match owner {
            MethodOwner::Receiver => return 0,
            MethodOwner::InheritedFrom(ty) | MethodOwner::Referent(ty) => Some(ty),
            // A resource ends its newtype chain.
            MethodOwner::Ancestor(_) => None,
        };
        let mut link = 0;
        let mut ty = receiver;
        loop {
            if Some(ty) == declaring {
                return link;
            }
            let ResolvedType::Newtype { base_type, .. } =
                self.tysys.type_table.borrow().get(ty).clone()
            else {
                return link;
            };
            ty = self.tysys.get_base_type(base_type);
            link += 1;
        }
    }

    /// What `Type::method(…)` names. The spelled type answers the name once,
    /// with declarations of both kinds, in the order a method call ranks them:
    /// the nearest link of its newtype chain, and there the type's own
    /// declaration before a trait's. The kind of what answers decides whether
    /// the call selects as `recv.method(…)` does or as a static; traits there
    /// answering with both kinds leave nothing to select.
    pub(super) fn qualified_answer(
        &mut self,
        receiver: &ReceiverId,
        method_name: &str,
    ) -> QualifiedAnswer {
        if self.declares_case_named(receiver.key(), method_name) {
            return QualifiedAnswer::Static;
        }
        let kind = |takes_receiver: bool| {
            if takes_receiver {
                QualifiedAnswer::Method
            } else {
                QualifiedAnswer::Static
            }
        };
        let own = [true, false].map(|takes_receiver| {
            self.own_link(receiver.key(), method_name, takes_receiver)
                .map(|link| ((link, false), Vec::new(), takes_receiver))
        });
        // The type's own declaration at its own link answers before any trait.
        if let Some((_, _, takes_receiver)) = own.iter().flatten().find(|(order, ..)| order.0 == 0)
        {
            return kind(*takes_receiver);
        }
        // A trait the call site cannot name answers only where nothing it can
        // name does, so an import it lacks never hides what it reaches.
        let mut supplied = self.trait_answer(receiver, method_name, Reach::InScope);
        if supplied.is_none() && own.iter().all(Option::is_none) {
            supplied = self.trait_answer(receiver, method_name, Reach::OutOfScope);
        }
        let supplied = supplied.map(|(link, blocks)| ((link, true), blocks, false));
        let Some((_, blocks, takes_receiver)) = own
            .into_iter()
            .chain([supplied])
            .flatten()
            .min_by_key(|(order, _, _)| *order)
        else {
            // A derived `eq` / `cmp` has no block, and takes a receiver.
            return kind(self.tysys.auto_derive_by_method(method_name).is_some());
        };
        let kinds: IndexSet<bool> = blocks
            .iter()
            .filter_map(|&block| self.block_takes_receiver(block, method_name))
            .collect();
        match kinds.len() {
            0 => kind(takes_receiver),
            1 => kind(kinds[0]),
            _ => {
                // A receiver-taking trait first: the diagnostic's example
                // spelling, `Trait::m(&value)`, is that kind's.
                let mut blocks = blocks;
                blocks.sort_by_key(|&block| {
                    self.block_takes_receiver(block, method_name) != Some(true)
                });
                let defs = self.tysys.resolutions.defs();
                let traits: IndexSet<String> = blocks
                    .iter()
                    .filter_map(|&block| self.tysys.signatures.impl_trait(block))
                    .map(|decl| defs.name(decl).to_string())
                    .collect();
                QualifiedAnswer::Ambiguous(traits.into_iter().collect())
            }
        }
    }

    /// The link of `key`'s newtype chain whose own declaration of
    /// `method_name` takes a receiver, or takes none: an inherent method or a
    /// resource's.
    fn own_link(
        &mut self,
        key: &ImplTargetKey,
        method_name: &str,
        takes_receiver: bool,
    ) -> Option<u32> {
        let mut key = key.clone();
        for link in 0.. {
            let inherent = self
                .impl_method_entries(&key, method_name)
                .any(|entry| entry.inherent && entry.has_self == takes_receiver);
            // The nearest resource of the `extends` chain declaring the name
            // answers, so a child's static shadows its parent's method.
            let resource = key.decl().is_some_and(|def| {
                self.tysys
                    .resource_chain_of(def)
                    .into_iter()
                    .find_map(|resource| {
                        self.tysys
                            .signatures
                            .resource_method_sig(resource, method_name)
                    })
                    .is_some_and(|sig| (sig.self_kind != ast::SelfKind::None) == takes_receiver)
            });
            if inherent || resource {
                return Some(link);
            }
            key = self.newtype_link_target(&key)?.0;
        }
        unreachable!("a chain ends")
    }

    /// The link of the spelled type's chain where trait impls answer
    /// `method_name`, and those impls. The order asks the spelled type, by
    /// value and through each reference, with a variable for each argument
    /// the spelling omits: an impl answers where it can at some instance, so
    /// a blanket answers where its bounds hold or may. Where nothing can, the
    /// impls written for its chain answer, for the call to report.
    fn trait_answer(
        &mut self,
        receiver: &ReceiverId,
        method_name: &str,
        reach: Reach,
    ) -> Option<(u32, Vec<DefId>)> {
        self.spelled_at_vars(receiver)
            .and_then(|ty| self.ordered_impls(ty, method_name, reach))
            .or_else(|| self.written_impls(receiver, method_name, reach))
    }

    /// [`Self::spelled_type`] with a fresh variable for each argument the
    /// spelling omits.
    pub(super) fn spelled_at_vars(&mut self, receiver: &ReceiverId) -> Option<TypeId> {
        if !self.omits_type_args(receiver) {
            return self.spelled_type(receiver);
        }
        if let Some(ty) = receiver.ty() {
            let written = self
                .tysys
                .type_table
                .borrow()
                .declared_type_args(ty)
                .expect("an omitted argument is a generic instance's");
            let args: Vec<TypeId> = written
                .into_iter()
                .map(|arg| {
                    if self.is_bare_written_hole(arg) {
                        self.mint_infer_var()
                    } else {
                        arg
                    }
                })
                .collect();
            return Some(self.with_written_args(ty, &args));
        }
        let def = receiver.key().decl()?;
        let arity = self
            .receiver_generic_arity(receiver)
            .expect("a bare spelling omitting arguments names a generic");
        let args: Vec<TypeId> = (0..arity).map(|_| self.mint_infer_var()).collect();
        Some(if self.lookup_generic_newtype_of_decl(def).is_some() {
            self.generic_newtype_instance(def, args)
        } else {
            self.tysys
                .type_table
                .borrow_mut()
                .make_generic_instance(def, args)
        })
    }

    /// The trait arguments a turbofish on trait `head` writes. A `_` is a
    /// variable the call may settle, and asks for itself where nothing does,
    /// as an omitted trait argument does.
    fn resolve_trait_turbofish(
        &mut self,
        args: &[ast::Type],
        trait_params: &[ast::GenericParam],
        head: &str,
        method: &str,
        span: Span,
    ) -> Vec<TypeId> {
        let mut trait_args = self.resolve_turbofish_args(args);
        let holding: Vec<usize> = (0..trait_args.len())
            .filter(|&i| self.holds_written_hole(trait_args[i]))
            .collect();
        if holding.is_empty() {
            return trait_args;
        }
        let written: Vec<&ast::GenericParam> = ast::written_params(trait_params).collect();
        let pack = written.iter().position(|p| p.is_pack);
        let runs = param_runs(trait_args.len(), written.len(), pack);
        let param_at = |i: usize| {
            let param = runs.iter().position(|run| run.contains(&i));
            written[param.expect("a written argument fills a parameter")]
        };
        let names: Vec<String> = holding.iter().map(|&i| param_at(i).name.clone()).collect();
        let message = TypeError::cannot_infer_message(
            &names,
            &format!("trait `{head}`"),
            &format!("`{head}::<...>::{method}()`"),
        );
        for (&i, name) in holding.iter().zip(names) {
            self.blame_in_slot(&mut trait_args[i], span, &message, name);
        }
        trait_args
    }

    /// The variables of each `_` in `target`'s turbofish, which a later use may
    /// settle. One standing for a whole argument is blamed on the call
    /// `head::method(…)`, with the position it fills. Only a generic
    /// declaration's instance has arguments to fill: a turbofish on anything
    /// else is reported where it was resolved.
    pub(super) fn mint_receiver_holes(
        &mut self,
        target: &mut TypeId,
        head: &str,
        method: &str,
        span: Span,
    ) -> Vec<TypeId> {
        if !self.applies_written_args(*target) {
            return Vec::new();
        }
        let Some(mut args) = self.tysys.type_table.borrow().declared_type_args(*target) else {
            return Vec::new();
        };
        let vars = self.vars_holding_written_holes(&args);
        let holding: Vec<usize> = (0..args.len())
            .filter(|&i| self.holds_written_hole(args[i]))
            .collect();
        if !holding.is_empty() {
            self.blame_receiver_holes(&mut args, &holding, *target, [head, method], span);
            *target = self.with_written_args(*target, &args);
        }
        vars.into_iter()
            .map(|var| self.apply_infer_holes(var))
            .collect()
    }

    /// Blame each `_` in `args` at `holding` on the call `head::method(…)`, as
    /// the argument of `target` it fills. One for a whole argument is replaced
    /// by the blamed variable.
    fn blame_receiver_holes(
        &mut self,
        args: &mut [TypeId],
        holding: &[usize],
        target: TypeId,
        [head, method]: [&str; 2],
        span: Span,
    ) {
        let params = self
            .type_decl_key(target)
            .and_then(|def| self.type_lookup().declared_generic_params(def))
            .expect("a `_` fills a parameter its declaration writes");
        let names: Vec<String> = holding.iter().map(|&i| params[i].name.clone()).collect();
        let message = TypeError::receiver_args_uninferred_message(&names, head, method);
        for (&i, name) in holding.iter().zip(names) {
            self.blame_in_slot(&mut args[i], span, &message, name);
        }
    }

    /// Whether `receiver` spells a generic type without one of its arguments:
    /// bare, or with `_` in its turbofish.
    fn omits_type_args(&self, receiver: &ReceiverId) -> bool {
        let Some(ty) = receiver.ty() else {
            return self.receiver_generic_arity(receiver).is_some();
        };
        self.tysys
            .type_table
            .borrow()
            .declared_type_args(ty)
            .is_some_and(|args| args.iter().any(|&arg| self.is_bare_written_hole(arg)))
    }

    /// Whether the trait `block` implements is one the call site names, as
    /// `reach` asks.
    fn block_in_reach(&self, block: DefId, reach: Reach) -> bool {
        let in_scope = self.tysys.signatures.impl_trait(block).is_some_and(|decl| {
            self.tysys
                .resolutions
                .decl_in_scope(self.frame_module(), decl)
        });
        in_scope == (reach == Reach::InScope)
    }

    /// [`SolverBridge::nearest_impls`] at `ty`, by value and through each
    /// reference. A reference blanket (`impl<T: B> Tr for &T`) answers a
    /// reference receiver only, so a spelled type reaches the impls written
    /// for a reference to it and none of those.
    fn ordered_impls(
        &self,
        ty: TypeId,
        method_name: &str,
        reach: Reach,
    ) -> Option<(u32, Vec<DefId>)> {
        let bridge = self.tysys.built_solver()?;
        let module = self.frame_module();
        nearest_link(
            [None, Some(false), Some(true)]
                .into_iter()
                .filter_map(|through_ref| {
                    let (link, mut blocks) = bridge.nearest_impls(
                        &self.tysys,
                        &self.annotate_ctx,
                        module,
                        ty,
                        through_ref,
                        method_name,
                        reach,
                    )?;
                    blocks.retain(|block| {
                        !is_blanket_ref_impl(&self.tysys.trait_env.impl_headers[block])
                    });
                    (!blocks.is_empty()).then_some((link, blocks))
                })
                .collect(),
        )
    }

    /// The trait impls written for a link of `receiver`'s chain that declare
    /// `method_name`, among those `reach` names, at the nearest link any does.
    fn written_impls(
        &mut self,
        receiver: &ReceiverId,
        method_name: &str,
        reach: Reach,
    ) -> Option<(u32, Vec<DefId>)> {
        // A link keyed by no declaration (`&Point`) is told apart by its whole
        // type, which the chain declares.
        let (mut key, mut declared) = (receiver.key().clone(), receiver.ty());
        for link in 0.. {
            let blocks: Vec<DefId> = self
                .trait_impls_for_receiver(&ReceiverId::keyed(key.clone(), declared), &[])
                .into_iter()
                .chain(self.ref_impls_of_head(&key))
                .filter(|&block| {
                    self.block_takes_receiver(block, method_name).is_some()
                        && self.block_in_reach(block, reach)
                })
                .collect();
            if !blocks.is_empty() {
                return Some((link, blocks));
            }
            let (next, ty) = self.newtype_link_target(&key)?;
            (key, declared) = (next, Some(ty));
        }
        unreachable!("a chain ends")
    }

    /// The trait impls written for a reference to `key`'s declaration, at any
    /// instance: `impl<T> Tr for &Pair<T>` for `Pair`.
    fn ref_impls_of_head(&self, key: &ImplTargetKey) -> Vec<DefId> {
        let Some(decl) = key.decl() else {
            return Vec::new();
        };
        let defs = self.tysys.resolutions.defs();
        let table = self.tysys.type_table.borrow();
        [RefKind::ImmutableReference, RefKind::Mut]
            .into_iter()
            .flat_map(|kind| {
                self.tysys
                    .trait_env
                    .entries_by_receiver_vec(&ImplTargetKey::Ref(kind).receiver(defs))
            })
            .filter(|&block| {
                table.nominal_def(table.peel_spelled_refs(table.impl_target_whole(block)))
                    == Some(decl)
            })
            .collect()
    }

    /// Whether the declaration that impl block `block` answers `method_name`
    /// with takes a receiver: the body it writes, else its trait's. `None`
    /// where neither declares the name.
    fn block_takes_receiver(&self, block: DefId, method_name: &str) -> Option<bool> {
        let header = &self.tysys.trait_env.impl_headers[&block];
        let self_kind = if let Some(method) = header.methods.iter().find(|m| m.name == method_name)
        {
            self.tysys.signatures.method_sig(method.def)?.self_kind
        } else {
            let trait_decl = self.tysys.signatures.impl_trait(block)?;
            let declared = self
                .tysys
                .signatures
                .trait_sig(trait_decl)?
                .method(method_name)?;
            declared.sig.self_kind
        };
        Some(self_kind != ast::SelfKind::None)
    }

    /// The type `receiver` spells: the one the call settled, else its
    /// declaration's, a generic one at its own parameters.
    fn spelled_type(&mut self, receiver: &ReceiverId) -> Option<TypeId> {
        receiver.ty().or_else(|| match receiver.key() {
            ImplTargetKey::Decl(def) => self.declared_self_type(*def),
            ImplTargetKey::Builtin(name) => TypeTable::primitive_by_name(name),
            ImplTargetKey::Undeclared(..)
            | ImplTargetKey::Ref(_)
            | ImplTargetKey::TypeParam { .. }
            | ImplTargetKey::Function { .. } => None,
        })
    }

    /// Which instance of the generic type `receiver` spells without arguments
    /// a call of a value blanket's static `method_name` means. The expected
    /// type or an argument says, where the blanket's signature places `Self`.
    pub(super) fn unapplied_static_instance(
        &self,
        receiver: &ReceiverId,
        method_name: &str,
        args: &[TypeId],
        expected_type: Option<TypeId>,
    ) -> UnappliedStatic {
        let decl = receiver
            .key()
            .decl()
            .expect("an unapplied generic is a declaration");
        let trait_env = Arc::clone(&self.tysys.trait_env);
        let statics: Vec<(TypeId, &MethodSig)> = self
            .value_blanket_statics(&trait_env, method_name)
            .into_iter()
            .map(|(blanket, sig)| {
                let slot = self
                    .tysys
                    .type_table
                    .borrow()
                    .impl_target_whole(blanket.def);
                (slot, sig)
            })
            .collect();
        if statics.is_empty() {
            return UnappliedStatic::AsSpelled;
        }
        let mut instances: IndexSet<TypeId> = IndexSet::default();
        {
            let mut table = self.tysys.type_table.borrow_mut();
            for &(slot, sig) in &statics {
                let ResolvedType::TypeParam { id } = *table.get(slot) else {
                    unreachable!("a value blanket targets its own parameter")
                };
                let mut slots = TypeArgMap::default();
                table.bind_each_into(&sig.value_param_types(), args, &mut slots);
                if let (Some(declared), Some(expected)) = (sig.decl.return_type, expected_type) {
                    table.bind_each_into(&[declared], &[expected], &mut slots);
                }
                if let Some(&instance) = slots.get(&id)
                    && table.nominal_def(instance) == Some(decl)
                {
                    instances.insert(instance);
                }
            }
        }
        if instances.len() == 1 {
            UnappliedStatic::Settled(instances[0])
        } else {
            UnappliedStatic::Open
        }
    }

    /// Whether `receiver_type`, behind its references, is the type `spelled`
    /// names, or a resource extending it. A `_` the spelling writes meets
    /// what the receiver has there.
    fn receiver_is_spelled(&mut self, spelled: &ReceiverId, receiver_type: TypeId) -> bool {
        if receiver_type == TypeTable::ERROR || receiver_type == TypeTable::UNKNOWN {
            return true;
        }
        let mut pointee = self
            .tysys
            .type_table
            .borrow()
            .peel_spelled_refs(receiver_type);
        let spelled = &match spelled.ty() {
            Some(ty) => {
                self.equate(pointee, ty);
                pointee = self.apply_infer_holes(pointee);
                spelled.at_type(Some(self.apply_infer_holes(ty)))
            }
            None => spelled.clone(),
        };
        let table = self.tysys.type_table.borrow();
        if let (Some(sub), Some(sup)) = (table.nominal_def(pointee), spelled.key().decl()) {
            // Where the spelling writes the type's arguments, they are the
            // receiver's too.
            let args_agree = |ty| match (
                table.declared_type_args(ty),
                table.declared_type_args(pointee),
            ) {
                (Some(written), Some(held)) => {
                    written.len() == held.len()
                        && written.iter().zip(held.iter()).all(|(&w, &h)| w == h)
                }
                (Some(written), None) => written.is_empty(),
                (None, _) => true,
            };
            let instance_agrees = sub != sup
                || spelled
                    .ty()
                    .is_none_or(|ty| ty == pointee || args_agree(ty));
            return table.is_resource_subtype(sub, sup) && instance_agrees;
        }
        drop(table);
        self.receiver_of(pointee).key() == spelled.key()
    }

    /// Whether a trait impl the call site can name answers `method_name` on
    /// `receiver` at a link nearer than `inherent_link`.
    pub(super) fn trait_answers_before(
        &self,
        receiver: TypeId,
        through_ref: Option<bool>,
        method_name: &str,
        inherent_link: u32,
    ) -> bool {
        inherent_link > 0
            && self
                .trait_answering_link(receiver, through_ref, method_name, None)
                .is_some_and(|link| link < inherent_link)
    }

    /// The nearest link of `receiver`'s newtype chain where an impl the call
    /// site can name answers `method_name`, blankets included: an impl of
    /// `trait_` where one is given.
    pub(super) fn trait_answering_link(
        &self,
        receiver: TypeId,
        through_ref: Option<bool>,
        method_name: &str,
        trait_: Option<DefId>,
    ) -> Option<u32> {
        self.tysys.built_solver()?.answering_link(
            &self.tysys,
            &self.annotate_ctx,
            self.frame_module(),
            receiver,
            through_ref,
            method_name,
            trait_,
        )
    }

    /// Whether the trait named at `head_site` declares `method_name` with a
    /// receiver, making a call on it the trait-qualified (UFCS) form
    /// `Trait::method(recv, args…)` (WEP 2026-07-31).
    pub(super) fn is_trait_instance_method_at(&self, head_site: AstId, method_name: &str) -> bool {
        self.tysys
            .trait_declares_method(self.decl_key_at(Some(head_site)), method_name, |kind| {
                kind != ast::SelfKind::None
            })
    }

    /// [`Self::is_trait_instance_method_at`] for the receiver-less kind — what
    /// `Trait::<Self = T>::method(…)` binds `Self` for, since it has no receiver
    /// argument to pin it.
    pub(super) fn is_trait_static_method_at(&self, head_site: AstId, method_name: &str) -> bool {
        self.tysys
            .trait_declares_method(self.decl_key_at(Some(head_site)), method_name, |kind| {
                kind == ast::SelfKind::None
            })
    }

    /// `Trait::method(recv, args…)` — the receiver is the first argument, so
    /// dispatch is the ordinary method-call path with the named trait as a
    /// constraint on which impl may answer.
    pub(super) fn resolve_trait_qualified_call(
        &mut self,
        head_site: Option<AstId>,
        trait_name: &str,
        method_name: &str,
        call: &ast::CallExpr,
        expected_type: Option<TypeId>,
        ctx: &mut FunctionContext,
    ) -> TypeId {
        let required = RequiredTrait {
            // The site's own answer. A prefix naming a type-parameter binder
            // is a `Binder`, which matches no trait declaration — the same
            // outcome the fabricated key produced, said rather than simulated.
            decl: head_site.map_or(Resolution::Unresolved, |site| {
                self.tysys.resolutions.get(site)
            }),
            args: None,
            display: self.declared_trait_name(head_site, trait_name),
        };
        let type_args: Vec<TypeId> = self.resolve_turbofish_args(&call.type_args);
        // The edge for jump-to-definition is recorded against the method name,
        // which is the path's last segment however many lead up to it.
        let method_id = match &call.callee {
            ast::Expr::Ident(ident) => ident.segments.last().map(|seg| seg.id),
            _ => None,
        };
        self.resolve_qualified_call_parts(
            Qualifier::Trait(required, None),
            method_name,
            &call.args,
            type_args,
            call.id,
            method_id,
            call.span,
            expected_type,
            ctx,
        )
    }

    /// The shared engine behind every spelling that passes the receiver first:
    /// the bare `Trait::method(recv, …)` ident form, the trait-turbofish
    /// `Take::<A>::take(recv, …)` static form whose `required_trait` carries
    /// the resolved trait arguments and thereby pins one argument list, and
    /// `Type::method(recv, …)`, which selects what `recv.method(…)` does.
    pub(super) fn resolve_qualified_call_parts(
        &mut self,
        qualifier: Qualifier<'_>,
        method_name: &str,
        args: &[ast::Expr],
        type_args: Vec<TypeId>,
        call_id: AstId,
        // The method-name token, for the use→def edge.
        method_id: Option<AstId>,
        span: Span,
        expected_type: Option<TypeId>,
        ctx: &mut FunctionContext,
    ) -> TypeId {
        let (required_trait, spelled, qualifier_display) = match qualifier {
            Qualifier::Trait(required, bound) => {
                let display = required.display.clone();
                (Some(required), bound, display)
            }
            Qualifier::Type(receiver) => (None, Some(receiver), self.receiver_display(receiver)),
        };
        let Some((receiver_ast, rest)) = args.split_first() else {
            let _ = self.emit(TypeError::TraitQualifiedCallNeedsReceiver {
                trait_name: qualifier_display,
                method: method_name.to_string(),
                span,
            });
            return TypeTable::ERROR;
        };
        let receiver_type = self.resolve_expr(receiver_ast, ctx, None);
        if let Some(spelled) = spelled
            && !self.receiver_is_spelled(spelled, receiver_type)
        {
            // The spelling names the receiver's type, not the mode it is
            // passed in, so both sides are compared behind their references.
            let pointee = self
                .tysys
                .type_table
                .borrow()
                .peel_spelled_refs(receiver_type);
            let _ = self.emit(TypeError::TypeMismatch {
                expected: self.receiver_display(spelled),
                found: self.tysys.type_id_to_string(pointee),
                dereference: Dereference::UNKNOWN,
                span: receiver_ast.span(),
            });
            return self.resolve_args_without_callee(rest, ctx);
        }
        // `call_id: None` — the dispatcher would file the decision under
        // `method_dispatch`, which reify only reads for a `MethodCallExpr`
        // node. A qualified call spells its receiver's mode itself (`&x` for
        // `&self`), so no receiver adjustment is owed and the call is an
        // ordinary one whose first argument happens to be the receiver: the
        // decision is recorded as a static dispatch, which reify's `Call` arm
        // already replays.
        let outcome = self.resolve_method_call_with(
            MethodCallInput {
                receiver: receiver_type,
                receiver_ast: Some(receiver_ast),
                method_name,
                method_id,
                call_id: None,
                // Reify pads this call under the `CallExpr`, where the static
                // dispatch below is filed, so the walk is keyed there.
                defaults_site: Some(call_id),
                type_args,
                args: rest,
                expected_type,
                span,
                required_trait,
            },
            ctx,
        );
        if let (Some(dispatched), Some(sig)) = (outcome.dispatch, outcome.signature) {
            // `self` as the method declares it, which a reference's own impl
            // (`impl IntoIterator for &List<T>`) takes one layer deeper.
            let self_layers = impl_self_layers(
                &dispatched.func,
                receiver_type,
                &self.tysys.type_table.borrow(),
            );
            // The mode may be spelled against `Self`, which such an impl's own
            // reference is part of: `Tr::m(r)` passes `r: &P` by value to an
            // `impl Tr for &P`'s `fn m(self)`.
            let as_self = (0..self_layers).fold(receiver_type, |ty, _| {
                self.tysys
                    .type_table
                    .borrow()
                    .spelled_ref_pointee(ty)
                    .unwrap_or(ty)
            });
            if !self.receiver_mode_fits(sig.self_kind, as_self) {
                self.check_trait_qualified_receiver_mode(
                    &qualifier_display,
                    method_name,
                    sig.self_kind,
                    receiver_type,
                    receiver_ast.span(),
                );
            }
            let self_type = adjusted_receiver_type(
                receiver_type,
                sig.self_kind,
                self_layers,
                &self.tysys.type_table,
            );
            let (type_args, params) = sig.into_dispatch_parts(self_type);
            self.record_call_param_types(call_id, params.param_types.clone());
            self.sem.types.static_method_dispatch.insert(
                call_id,
                StaticMethodDispatch::of_params(
                    dispatched.method_def,
                    dispatched.func,
                    type_args,
                    params,
                ),
            );
        }
        outcome.type_id
    }

    /// Whether a receiver of `receiver_type` spells `self_kind`'s mode.
    fn receiver_mode_fits(&self, self_kind: ast::SelfKind, receiver_type: TypeId) -> bool {
        if receiver_type == TypeTable::ERROR || receiver_type == TypeTable::UNKNOWN {
            return true;
        }
        let (is_ref, is_mut_ref) = match self.tysys.type_table.borrow().get(receiver_type) {
            ResolvedType::Ref(_) => (true, false),
            ResolvedType::MutRef(_) => (false, true),
            _ => (false, false),
        };
        match self_kind {
            ast::SelfKind::Value => !(is_ref || is_mut_ref),
            ast::SelfKind::Ref => is_ref || is_mut_ref,
            ast::SelfKind::MutRef => is_mut_ref,
            ast::SelfKind::None => true,
        }
    }

    /// The receiver of a qualified call spells its own mode (WEP 2026-07-31);
    /// enforce that the spelling agrees with the method's `self` parameter.
    /// Without this, a by-value receiver against `&mut self` mutates a copy
    /// and silently drops the change. A `&mut` receiver still answers a
    /// `&self` method — the one reference coercion the language has.
    fn check_trait_qualified_receiver_mode(
        &self,
        trait_name: &str,
        method: &str,
        self_kind: ast::SelfKind,
        receiver_type: TypeId,
        span: Span,
    ) {
        if self.receiver_mode_fits(self_kind, receiver_type) {
            return;
        }
        let (expected, spelled) = match self_kind {
            ast::SelfKind::Value => ("self", "value"),
            ast::SelfKind::Ref => ("&self", "&value"),
            ast::SelfKind::MutRef => ("&mut self", "&mut value"),
            ast::SelfKind::None => return,
        };
        let _ = self.emit(TypeError::TraitQualifiedReceiverMode {
            trait_name: trait_name.to_string(),
            method: method.to_string(),
            expected: expected.to_string(),
            spelled: spelled.to_string(),
            span,
        });
    }

    /// The instance a call on `receiver` reaches through the blanket `block`,
    /// whose template `generic_name` names by the blanket's binder where the
    /// call site names the concrete receiver. It is keyed by the receiver, or
    /// by the block's parameters in order where a trait argument settles one
    /// the receiver does not.
    pub(super) fn blanket_monomorph_info(
        &mut self,
        generic_name: String,
        block: Option<DefId>,
        receiver: TypeId,
        trait_args: &[TypeId],
        method_type_args: Vec<TypeId>,
    ) -> MonomorphInfo {
        let impl_type_args = match block {
            Some(block) if self.tysys.type_table.borrow().impl_trait_sets_params(block) => {
                let trait_env = Arc::clone(&self.tysys.trait_env);
                let blanket = trait_env
                    .blanket_of_block(block)
                    .expect("a match through a blanket names its block");
                let args = blanket_impl_args(
                    &trait_env,
                    blanket,
                    receiver,
                    trait_args,
                    &mut self.tysys.type_table.borrow_mut(),
                );
                if let Some(args) = args {
                    args
                } else {
                    self.close_open_trait_args(trait_args);
                    Vec::new()
                }
            }
            _ => vec![receiver],
        };
        MonomorphInfo {
            generic_name,
            impl_type_args,
            method_type_args,
            is_blanket: true,
        }
    }

    /// `written`, the arguments `target` spells, as the block declaring `sig`
    /// names its receiver: a newtype calling its base's static passes the
    /// base's, which a re-shaping one (`type Wl<T> = Wrap<List<T>>`) does not
    /// share with its own.
    pub(super) fn args_at_callee(
        &mut self,
        target: TypeId,
        written: &[TypeId],
        sig: Option<&MethodSig>,
    ) -> Vec<TypeId> {
        if written.is_empty() || !self.applies_written_args(target) {
            return written.to_vec();
        }
        let receiver = self.with_written_args(target, written);
        self.tysys
            .receiver_args_at_impl(Some(receiver), &[], sig.and_then(|s| s.declaring_impl))
            .unwrap_or_else(|| written.to_vec())
    }

    /// Whether `target` is a generic declaration applied to arguments, which
    /// [`Self::with_written_args`] can apply to others.
    pub(super) fn applies_written_args(&self, target: TypeId) -> bool {
        match self.tysys.type_table.borrow().get(target) {
            ResolvedType::Struct {
                def: StructDef::Decl(_),
                type_args,
            }
            | ResolvedType::Resource { type_args, .. }
            | ResolvedType::Variant { type_args, .. }
            | ResolvedType::Newtype { type_args, .. } => !type_args.is_empty(),
            _ => false,
        }
    }

    /// `target` with its written arguments replaced by `args`, which fill the
    /// `_`s its turbofish wrote.
    pub(super) fn with_written_args(&mut self, target: TypeId, args: &[TypeId]) -> TypeId {
        let shape = self.tysys.type_table.borrow().get(target).clone();
        match shape {
            ResolvedType::Struct {
                def: StructDef::Decl(def),
                ..
            }
            | ResolvedType::Variant { def, .. }
            | ResolvedType::Resource { def, .. } => self
                .tysys
                .type_table
                .borrow_mut()
                .make_generic_instance(def, args.to_vec()),
            ResolvedType::Newtype { def, .. } => self.generic_newtype_instance(def, args.to_vec()),
            // A turbofish with a `_` applies a generic declaration: a struct,
            // variant or resource instance, or a newtype.
            _ => unreachable!("a turbofish with a `_` names a generic instance"),
        }
    }

    /// `ReflectStruct::<T>::members()`: a call on a reflection trait, which
    /// reaches `T`'s synthesized `T^Trait::method`.
    pub(super) fn resolve_reflection_trait_call(
        &mut self,
        head: &WrittenHead<'_>,
        dispatch: ReflectDispatch,
        static_call: &ast::StaticMethodCallExpr,
        ctx: &mut FunctionContext,
    ) -> TypeId {
        let [self_ty_ast] = head.args else {
            let _ = self.emit(TypeError::TypeArgumentCount {
                name: head.name.clone(),
                expected: 1,
                found: head.args.len(),
                span: static_call.span,
            });
            return TypeTable::ERROR;
        };
        let self_ty = self.resolve_type(self_ty_ast);
        match dispatch {
            ReflectDispatch::Root => {
                self.resolve_reflect_root_static_call(self_ty, static_call, ctx)
            }
            ReflectDispatch::Struct => self.resolve_reflect_static_call(self_ty, static_call, ctx),
            ReflectDispatch::Variant => {
                self.resolve_reflect_variant_static_call(self_ty, static_call, ctx)
            }
            ReflectDispatch::Template => {
                self.resolve_reflect_template_static_call(self_ty, static_call, ctx)
            }
            ReflectDispatch::Scalar(spec) => {
                self.resolve_reflect_scalar_static_call(spec, self_ty, static_call, ctx)
            }
        }
    }

    /// A call whose head names a trait, not a type: `Take::<A>::take(recv, …)`
    /// or `Tagged::<Self = V>::tag(…)`.
    pub(super) fn resolve_trait_headed_call(
        &mut self,
        head: &WrittenHead<'_>,
        static_call: &ast::StaticMethodCallExpr,
        ctx: &mut FunctionContext,
        expected_type: Option<TypeId>,
    ) -> TypeId {
        // `Take::<A>::take(recv, …)` — the trait-turbofish qualified call
        // (WEP 2026-07-31): the turbofish pins one argument list by the
        // *types* its arguments resolve to, so an aliased spelling still
        // names the impl written under the original name; the head
        // resolves past any `use … as` alias to its declaration. Gated on
        // the turbofish matching the trait's declared arity: on a
        // zero-parameter trait the turbofish cannot be trait arguments
        // (`Shape::<Sq>::area` writes the receiver — a pre-existing
        // misuse), so that shape keeps its unknown-function error.
        let trait_params = self
            .decl_key_at(Some(head.site))
            .and_then(|key| self.tysys.trait_decl_type_params_of(&key))
            .unwrap_or_default();
        let trait_arity = ast::written_params(&trait_params).count();
        // The turbofish is the trait's argument list, all of it or none;
        // `Self = T` beside it binds the receiver.
        let writes_trait_args = trait_arity != 0
            && !head.args.is_empty()
            && ast::takes_written_args(&trait_params, head.args.len());
        let takes_receiver = self.is_trait_instance_method_at(head.site, &static_call.method);
        let self_type = static_call.self_type.as_ref();
        if self_type.is_some() && !head.args.is_empty() && !writes_trait_args {
            let _ = self.emit(TypeError::TypeArgumentCount {
                name: self.declared_trait_name(Some(head.site), &head.name),
                expected: trait_arity,
                found: head.args.len(),
                span: static_call.span,
            });
            return self.resolve_args_without_callee(&static_call.args, ctx);
        }
        // A binding naming no type was reported where it is written.
        if self_type.is_some_and(|ty| {
            matches!(self.resolve_type(ty), TypeTable::UNKNOWN | TypeTable::ERROR)
        }) {
            return self.resolve_args_without_callee(&static_call.args, ctx);
        }
        if takes_receiver && (writes_trait_args || self_type.is_some()) {
            let declared_head = self.declared_trait_name(Some(head.site), &head.name);
            // A `_` for every argument writes none of them, and the
            // receiver selects the impl as an unqualified call's does.
            let writes_trait_args = writes_trait_args
                && !head
                    .args
                    .iter()
                    .all(|arg| matches!(arg, ast::Type::Infer(_)));
            let trait_args = if writes_trait_args {
                self.resolve_trait_turbofish(
                    head.args,
                    &trait_params,
                    &declared_head,
                    &static_call.method,
                    static_call.span,
                )
            } else {
                Vec::new()
            };
            let args_spelled: Vec<String> = head
                .args
                .iter()
                .map(|a| self.get_type_name_full(a))
                .collect();
            let required = RequiredTrait {
                decl: self.tysys.resolutions.get(head.site),
                args: writes_trait_args.then_some(trait_args),
                display: display_generic_name(&declared_head, &args_spelled),
            };
            let bound = self_type.map(|ty| {
                let self_ty = self.resolve_type(ty);
                self.receiver_of(self_ty)
            });
            let method_type_args: Vec<TypeId> = self.resolve_turbofish_args(&static_call.type_args);
            return self.resolve_qualified_call_parts(
                Qualifier::Trait(required, bound.as_ref()),
                &static_call.method.clone(),
                &static_call.args,
                method_type_args,
                static_call.id,
                Some(static_call.method_id),
                static_call.span,
                expected_type,
                ctx,
            );
        }
        // `Tagged::<Self = V>::tag(…)` — the static counterpart. A
        // receiver-less declaration has no receiver argument to pin
        // `Self`, so the binding supplies it and the call reads as
        // `V::tag(…)`.
        if let Some(self_ty_ast) = self_type
            && self.is_trait_static_method_at(head.site, &static_call.method)
        {
            let declared_head = self.declared_trait_name(Some(head.site), &head.name);
            let trait_args = self.resolve_trait_turbofish(
                head.args,
                &trait_params,
                &declared_head,
                &static_call.method,
                static_call.span,
            );
            let mut on_self = static_call.clone();
            on_self.target_type = self_ty_ast.clone();
            on_self.self_type = None;
            // Restricted to the named trait: the rewritten spelling reads
            // as `V::tag(…)`, and without it a case or an inherent static
            // `V` declares of that name answers in the trait's place.
            let required = self.tysys.resolutions.declared(head.site);
            return self.resolve_static_method_call_restricted_to_trait(
                &on_self,
                (required, &trait_args),
                ctx,
                expected_type,
            );
        }
        // A receiver-less declaration named with no binding: the turbofish
        // is the trait's, so say that rather than let the call read as an
        // unknown function.
        if self.is_trait_static_method_at(head.site, &static_call.method)
            && static_call.self_type.is_none()
        {
            let _ = self.emit(TypeError::StaticNeedsWrittenReceiver {
                trait_name: self.declared_trait_name(Some(head.site), &head.name),
                method: static_call.method.clone(),
                span: static_call.span,
            });
            return TypeTable::ERROR;
        }
        let _ = self.emit(TypeError::UnknownFunction {
            name: static_call_symbol_name(static_call),
            span: static_call.span,
        });
        TypeTable::ERROR
    }

    /// Whether `args` arguments fill a callee declaring `params` parameters,
    /// `optional` of them defaulted. A defaulted parameter may be omitted and is
    /// filled at reify; nothing may be passed beyond the declared list, or the
    /// extra argument is dropped along with whatever its expression did.
    pub(super) fn arg_count_fits(args: usize, params: usize, optional: usize) -> bool {
        args >= params.saturating_sub(optional) && args <= params
    }

    /// The receiver `ty` names by its shape alone.
    pub(super) fn receiver_shape(&self, ty: TypeId) -> Option<QualifiedReceiver> {
        let table = self.tysys.type_table.borrow();
        match table.get(ty) {
            ResolvedType::Struct { .. }
            | ResolvedType::Resource { .. }
            | ResolvedType::Enum { .. }
            | ResolvedType::Variant { .. }
            | ResolvedType::Tuple(_)
            | ResolvedType::Flags { .. }
            | ResolvedType::Newtype { .. } => Some(nominal_receiver(&table, ty)),
            ResolvedType::Primitive(prim) => Some(primitive_receiver(*prim)),
            // `()` has its impl blocks in core:prelude/primitive, as a method
            // call on it finds them.
            ResolvedType::Unit => Some((
                UNIT_TYPE_NAME.to_string(),
                ModuleSource::primitive(),
                FqTypeName::builtin(UNIT_TYPE_NAME),
                vec![],
            )),
            &ResolvedType::BuiltinArray(elem) => Some((
                ARRAY_TYPE_NAME.to_string(),
                ModuleSource::array(),
                FqTypeName::builtin(ARRAY_TYPE_NAME).with_args(vec![table.fq_type_name(elem)]),
                vec![elem],
            )),
            &ResolvedType::Shared(held) => Some((
                SHARED_TYPE_NAME.to_string(),
                table.impl_home(ty).expect("a cell has a declaring module"),
                FqTypeName::builtin(SHARED_TYPE_NAME).with_args(vec![table.fq_type_name(held)]),
                vec![held],
            )),
            _ => None,
        }
    }

    /// Whether a static's owning `link` is a newtype or a `flags`, whose
    /// statics are mangled under the link itself rather than the base it
    /// represents.
    pub(super) fn is_declaring_link(&self, link: TypeId) -> bool {
        matches!(
            self.tysys.type_table.borrow().get(link),
            ResolvedType::Newtype { .. } | ResolvedType::Flags { .. }
        )
    }

    /// The name that keys the impl indices for the newtype chain's link
    /// `link`, and the head its statics are hosted under.
    pub(super) fn link_receiver_names(&self, link: TypeId) -> (String, FqTypeName) {
        if self.is_declaring_link(link) {
            let link_name = self.tysys.type_table.borrow().name(link);
            let link_fq = self.qualified_receiver_name(&link_name, link);
            return (link_name, link_fq);
        }
        let table = self.tysys.type_table.borrow();
        // `impl … for &Point` hosts its functions under the whole reference,
        // which the base's head leaves out.
        if RefKind::from_resolved(table.get(link)).is_some() {
            return (table.name(link), table.fq_type_name(link));
        }
        drop(table);
        let link_name = self.tysys.get_ultimate_base_struct_name(link);
        (link_name, self.tysys.fq_receiver_head(link))
    }

    /// The type the declaration `key` reaches declares, if it reaches one
    /// declaring a type.
    pub(super) fn type_declared_by(&mut self, key: Option<&ImplTargetKey>) -> Option<TypeId> {
        let def = key?.decl()?;
        self.declared_self_type(def)
    }

    /// The trait impl blocks on `receiver` at `receiver_args`,
    /// current-module-first.
    pub(super) fn trait_impls_for_receiver(
        &self,
        receiver: &ReceiverId,
        receiver_args: &[TypeId],
    ) -> Vec<DefId> {
        let defs = self.tysys.resolutions.defs();
        let (target, receiver_type) = (receiver.key(), receiver.ty());

        let env = &self.tysys.trait_env;
        let declared = env.entries_by_receiver_vec(&target.receiver(defs));
        let (mut keys, elsewhere): (Vec<DefId>, Vec<DefId>) = declared
            .iter()
            .partition(|&&k| *defs.module(k) == self.current_module_source);
        keys.extend(elsewhere);
        // A key naming no declaration holds blocks of different shapes (`&A`
        // and `&B`, `[..T]` and `[A, B, A]`), which no declaration's arguments
        // tell apart, so the receiver is matched against each whole target.
        assert!(
            target.ref_kind().is_none() || receiver_type.is_some(),
            "a reference key is asked with the reference it keys"
        );
        let shaped = target.decl().is_none().then_some(receiver_type).flatten();
        keys.retain(|key| {
            !self.impl_at_other_instantiation(*key, receiver_args)
                && shaped.is_none_or(|receiver| {
                    self.tysys
                        .impl_reaches_whole(&self.annotate_ctx, *key, receiver)
                })
        });
        keys
    }

    /// Whether an impl's parameters admit the call's argument classes, each
    /// against the one written for it. A call supplying fewer than the
    /// declaration takes is checked as far as it goes: the rest are defaults.
    pub(super) fn params_admit(&self, params: &[TypeId], classes: &[ArgClass]) -> bool {
        classes.len() <= params.len()
            && params.iter().zip(classes).all(|(&param, class)| {
                param != TypeTable::UNKNOWN
                    && param != TypeTable::ERROR
                    && self.class_admits(param, class)
            })
    }

    /// The `Default::default` no declaration backs, which bound-driven
    /// synthesis emits on demand. It is not a candidate: nothing declares it,
    /// so no rule has anything to read, and it answers only where the rules
    /// found nothing. Answers the reference and the struct type it returns.
    pub(super) fn auto_derived_default_ref(
        &self,
        key: &ImplTargetKey,
        method_name: &str,
    ) -> Option<(StaticMethodRef, TypeId)> {
        if method_name == "default"
            && let ImplTargetKey::Decl(def) = key
            && let Some(struct_type) = self
                .tysys
                .auto_derive_default_struct_type(&self.type_lookup(), *def)
        {
            let default_trait_name = self
                .tysys
                .type_table
                .borrow()
                .compiler_trait_fq(CompilerItem::Default);
            let (struct_name, module_source) = self
                .tysys
                .type_table
                .borrow()
                .nominal_head(struct_type)
                .expect("a derivable struct names its declaration");
            self.tysys
                .type_table
                .borrow_mut()
                .record_bound_driven_synth_request_for(
                    struct_type,
                    &module_source,
                    &default_trait_name
                        .canonical()
                        .expect("a compiler trait item names a declaration"),
                );
            let method_ref = StaticMethodRef::new(
                module_source,
                &struct_name,
                method_name,
                Some(default_trait_name),
                None,
            );
            return Some((method_ref, struct_type));
        }

        None
    }
}

impl TypeSystem {
    /// A requirement naming the trait `decl`, with no argument list pinned.
    pub(super) fn required_trait(&self, decl: DefId) -> RequiredTrait {
        RequiredTrait {
            decl: Resolution::Def(decl),
            args: None,
            display: self.resolutions.defs().name(decl).to_string(),
        }
    }

    /// The impl block a selection came from, when written for one instantiation.
    /// Read off target arguments: `impl Default for List<T>` declares no parameters.
    /// A block inheriting its trait's default supplies it without declaring it.
    fn concrete_impl_of(&self, selected: Option<&StaticMethodRef>) -> Option<DefId> {
        let impl_def = self.block_of(selected?)?;
        let table = self.type_table.borrow();
        let open = table
            .impl_target_args(impl_def)
            .iter()
            .any(|&arg| table.contains_type_param(arg));
        (!open).then_some(impl_def)
    }

    /// What a static call on `receiver` instantiates: the selected declaration
    /// in its block, else the derived body; `None` where the instance decides.
    pub(super) fn static_template(
        &self,
        selected: &StaticMethodRef,
        receiver: &FqTypeName,
    ) -> Option<TemplateId> {
        let Some(def) = selected.method_id else {
            let info = LocalMethodName::new(
                receiver.clone(),
                selected.trait_name.clone(),
                selected.method_name.clone(),
            );
            return Some(TemplateId::derived(selected.module.clone(), &info));
        };
        Some(TemplateId::in_block(def, self.block_of(selected)?))
    }

    /// The impl block a static selection's body is emitted for: the one
    /// supplying it, else the one declaring it.
    pub(super) fn block_of(&self, selected: &StaticMethodRef) -> Option<DefId> {
        selected
            .supplying_block
            .or_else(|| self.declaring_block(selected.method_id?))
    }

    /// The impl block declaring method `def`, `None` for a trait's own.
    pub(super) fn declaring_block(&self, def: DefId) -> Option<DefId> {
        self.signatures.method_sig(def)?.declaring_impl
    }

    /// The module a concrete block hosts its function in — its own.
    pub(super) fn concrete_impl_module_of(
        &self,
        selected: Option<&StaticMethodRef>,
    ) -> Option<ModuleSource> {
        let impl_def = self.concrete_impl_of(selected)?;
        Some(self.resolutions.defs().module(impl_def).clone())
    }

    /// The head a concrete block over a generic target wrote, arguments
    /// included: `Cell<i32>` for `impl … for Cell<i32>`.
    pub(super) fn concrete_impl_head_of(
        &self,
        selected: Option<&StaticMethodRef>,
    ) -> Option<FqTypeName> {
        let impl_def = self.concrete_impl_of(selected)?;
        let table = self.type_table.borrow();
        let written = table.impl_target_args(impl_def);
        if written.is_empty() {
            return None;
        }
        let args: Vec<FqTypeName> = written.iter().map(|&arg| table.fq_type_name(arg)).collect();
        let target_fq = &self.signatures.impl_sig(impl_def).target_fq;
        Some(target_fq.clone().with_args(args))
    }

    /// Whether the trait `trait_key` declares `method_name` with a `self` kind
    /// `of_kind` accepts.
    pub(super) fn trait_declares_method(
        &self,
        trait_key: Option<DefId>,
        method_name: &str,
        of_kind: impl Fn(ast::SelfKind) -> bool,
    ) -> bool {
        trait_key.is_some_and(|key| {
            self.trait_env.declares_trait(&key)
                && self
                    .trait_sig_of(&key)
                    .and_then(|sig| sig.method(method_name))
                    .is_some_and(|m| of_kind(m.sig.self_kind))
        })
    }

    /// A static-method receiver's key for impl / parameter lookups: newtypes
    /// follow to the base, arrays to `core:array`.
    pub(super) fn static_receiver_key(&self, target_type_id: TypeId) -> Option<ImplTargetKey> {
        let table = self.type_table.borrow();
        // A reference buckets by its kind, as an `impl … for &A` header does.
        if let Some(kind) = RefKind::from_resolved(table.get(target_type_id)) {
            return Some(ImplTargetKey::Ref(kind));
        }
        // Keyed on what a newtype wraps, not on itself: its impls are looked up
        // on its base. A `flags` wraps nothing it inherits from.
        let head = table.reflect_structure_head(target_type_id);
        match table.get(head) {
            ResolvedType::BuiltinArray(_) => {
                Some(ImplTargetKey::Builtin(ARRAY_TYPE_NAME.to_string()))
            }
            ResolvedType::Shared(_) => Some(ImplTargetKey::Builtin(SHARED_TYPE_NAME.to_string())),
            ResolvedType::Unit => Some(ImplTargetKey::Builtin(UNIT_TYPE_NAME.to_string())),
            _ => table
                .nominal_def(head)
                .map(|def| ImplTargetKey::of_decl(self.resolutions.defs(), def)),
        }
    }

    /// The first row of a tuple `zip` whose layout differs from row zero's.
    /// Two distinct packs are never provably equal in length (variadic WEP §6).
    fn zip_row_of_unprovable_arity(&self, tuple: TypeId) -> Option<String> {
        let table = self.type_table.borrow();
        let rows = table.as_tuple(tuple)?;
        // A row that is no tuple has no layout, and is no transpose either.
        let layouts: Vec<Vec<TupleSlot>> = rows
            .iter()
            .map(|&row| table.tuple_layout(row))
            .collect::<Option<_>>()?;
        // Only a pack leaves two rows' lengths unprovable. Without one, the
        // "no method" message already said everything.
        if !layouts
            .iter()
            .flatten()
            .any(|slot| matches!(slot, TupleSlot::Pack(_)))
        {
            return None;
        }
        let first = &layouts[0];
        let odd = layouts.iter().position(|l| l != first)?;
        Some(table.name(rows[odd]))
    }
}

/// What [`Elaborator::preselect_static_args`] settled about a static call,
/// before the callee is resolved.
pub(super) enum PreselectedArg {
    /// The parameter types of the impl the arguments' classes picked. They
    /// shape the arguments *and* key the resolution, so both name one
    /// declaration.
    Types(Vec<TypeId>),
    /// Nothing to pick between, or classes that pick none: the resolution
    /// decides on its own.
    Undecided,
    /// Reported as ambiguous. The caller stops.
    Reported,
}

impl PreselectedArg {
    pub(super) fn picked(self) -> Option<Vec<TypeId>> {
        match self {
            Self::Types(params) => Some(params),
            Self::Undecided | Self::Reported => None,
        }
    }

    /// Install the picked parameters as the arguments' expected types. Only as
    /// far as the picked list goes: a callee may declare further parameters the
    /// defaults fill, and truncating the list left their arity unchecked and
    /// defaults unpadded.
    pub(super) fn shape(param_types: &mut Vec<TypeId>, picked: &[TypeId]) {
        param_types.resize(param_types.len().max(picked.len()), TypeTable::UNKNOWN);
        param_types[..picked.len()].copy_from_slice(picked);
    }
}

/// See [`Elaborator::static_arg_preselect`].
pub(super) enum ArgPreselect {
    /// Exactly one impl admits the arguments: elaborate them against these
    /// parameter types, and the name hint then finds the same impl.
    Selected(Vec<TypeId>),
    /// Several impls admit them — a literal never selects, so the call is
    /// reported with the admitted alternatives.
    Ambiguous(Vec<String>),
    /// The preselect does not apply (opaque arguments, no admitted candidate,
    /// or an unresolvable parameter type): the existing path decides.
    Pass,
}

/// One non-blanket impl's declared parameter list: the spelling for
/// diagnostics, the resolved types for admissibility, and the trait the impl
/// names so a report says which one it failed to match. See
/// [`Elaborator::static_arg_survey`].
pub(super) struct ArgCandidate {
    pub(super) spelling: String,
    pub(super) params: Vec<TypeId>,
    /// Its result at the receiver.
    pub(super) return_type: TypeId,
    pub(super) trait_name: String,
    pub(super) block: DefId,
}

/// A parameter or argument list as one spelling: the type alone where there is
/// one, a parenthesised list where there are several.
pub(super) fn render_type_list(table: &TypeTable, types: &[TypeId]) -> String {
    render_names(types.iter().map(|&t| table.name(t)).collect())
}

/// [`render_type_list`], each type qualified by its declaring module.
pub(super) fn render_type_list_qualified(table: &TypeTable, types: &[TypeId]) -> String {
    render_names(types.iter().map(|&t| table.canonical_name(t)).collect())
}

fn render_names(names: Vec<String>) -> String {
    match names.as_slice() {
        [one] => one.clone(),
        _ => format!("({})", names.join(", ")),
    }
}

/// The receiver a static call names, as the walks that ask about its impls
/// before the arguments are elaborated read it. The same facts
/// [`StaticQuery`] carries, so the survey and the rules see one receiver.
#[derive(Clone, Copy)]
pub(super) struct StaticReceiver<'a> {
    /// Its type, where known, is what a trait's default body reads `Self`
    /// from. Without it every `Self`-typed parameter instantiates to
    /// `unknown`, which no argument admits.
    pub(super) receiver: &'a ReceiverId,
    /// The type arguments the call carries, which the receiver's type may not.
    pub(super) args: &'a [TypeId],
    /// The trait a qualified spelling names; only its impls answer.
    pub(super) required_trait: Option<DefId>,
    /// The arguments that spelling writes on its trait; only an impl of the
    /// trait at those arguments answers.
    pub(super) required_args: &'a [TypeId],
    /// What the call's context expects of its result, which selects among
    /// the impls the arguments leave as an annotated argument does.
    pub(super) expected_return: Option<TypeId>,
}

impl<'a> StaticReceiver<'a> {
    /// The receiver alone. Every other fact is what a call site adds.
    pub(super) fn of(receiver: &'a ReceiverId) -> Self {
        Self {
            receiver,
            args: &[],
            required_trait: None,
            required_args: &[],
            expected_return: None,
        }
    }
}

/// What a receiver's trait impls accept as a static's arguments.
#[derive(Default)]
pub(super) struct StaticArgSurvey {
    pub(super) candidates: Vec<ArgCandidate>,
}
