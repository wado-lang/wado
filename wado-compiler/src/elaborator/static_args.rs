//! A static call's arguments: the impl they preselect, the type arguments
//! they settle, and the check of each against the callee's parameters.

use super::Elaborator;
use super::call::ArgSite;
use super::call::ArgsSite;
use super::call::CallSolve;
use super::call::CalleeSignature;
use super::call::GivenSlots;
use super::call::InheritedStatic;
use super::call::SettledFrame;
use super::call::SigChoice;
use super::call::StaticCallee;
use super::call::StaticTypeArgs;
use super::call::slot_names;
use super::infer_hole::{BoundRows, BoundSite};
use super::instantiate::InstanceKind;
use super::instantiate::Instantiation;
use super::instantiate::static_slot_owner;
use super::method_call::ArgCandidate;
use super::method_call::ArgPreselect;
use super::method_call::PreselectedArg;
use super::method_call::StaticArgSurvey;
use super::method_call::StaticReceiver;
use super::method_call::render_type_list;
use super::method_call::render_type_list_qualified;
use super::method_lookup::MethodInferenceInput;
use super::sig::MethodSig;
use super::static_call::ReceiverId;
use super::static_call::Selector;
use super::static_call::StaticLookup;
use super::static_call::StaticOffer;
use super::static_call::StaticQuery;
use super::synth::ArgClass;
use super::trait_env::ImplTargetKey;
use super::trait_query::Unsettled;
use super::types::FunctionContext;
use super::types::TypeError;
use crate::Span;
use crate::ast;
use crate::ast::Expr;
use crate::compiler_host::CompilerHost;
use crate::defs::DefId;
use crate::elaborator::SelfBinding;
use crate::tir::EffectRows;
use crate::tir::TraitFrame;
use crate::tir::TypeArgMap;
use crate::tir::TypeId;
use crate::token;
use crate::type_table::TypeTable;
use std::ops::ControlFlow;
use std::sync::Arc;

/// A static call as [`Elaborator::solve_static_slots`] reads it.
pub(super) struct StaticSolve<'a> {
    /// The receiver at the link of a newtype chain the callee is declared on.
    pub(super) receiver: &'a ReceiverId,
    /// What `Self` means in a slot's default, where not the type `receiver`
    /// declares.
    pub(super) self_type: Option<TypeId>,
    pub(super) method_name: &'a str,
    pub(super) raw_args: &'a [Expr],
    pub(super) args: &'a [TypeId],
    pub(super) expected_type: Option<TypeId>,
    pub(super) span: Span,
    /// The variables the arguments were typed by, where the call instantiated
    /// the callee's slots before them.
    pub(super) given: Option<GivenSlots<'a>>,
}

impl<H: CompilerHost> Elaborator<'_, H> {
    /// The type arguments a `Type::method(..)` call dispatches with: the impl
    /// level inferred from the receiver, and the `written` turbofish with
    /// inference filling each `_`. One function, so the bare and namespaced
    /// spellings cannot drift apart. `None` once a pack's grouping is reported.
    /// `picked` is the declaration the call reaches; where it is none yet, any
    /// of the name's stands in, and says nothing of its own block's slots.
    #[expect(clippy::too_many_arguments)]
    pub(super) fn static_call_type_args(
        &mut self,
        callee: StaticCallee<'_>,
        picked: Option<&MethodSig>,
        raw_args: &[Expr],
        args: &[TypeId],
        expected_type: Option<TypeId>,
        span: token::Span,
        mut written: Vec<TypeId>,
        given: Option<GivenSlots<'_>>,
    ) -> Option<StaticTypeArgs> {
        // An unwritten turbofish leaves the impl level to infer as well, which
        // the method's own slot count says nothing about.
        let expected_args =
            self.expected_receiver_args(callee.receiver, callee.method_name, expected_type);
        let sig = picked.cloned().or_else(|| {
            self.owner_static_sig(
                callee.receiver,
                callee.method_name,
                SigChoice::Any,
                &expected_args,
            )
        });
        // The method's own parameters, in the dense space its type arguments
        // are indexed by — an effect parameter holds no slot in one.
        let params: Vec<ast::GenericParam> = (sig.iter())
            .flat_map(|sig| sig.own_params.iter().cloned())
            .filter(ast::GenericParam::is_real_type_param)
            .collect();
        // Before anything counts slots, since a pack's arguments are one per
        // element until they are grouped.
        if self.group_variadic_type_args_of(callee.method_name, &params, &mut written, span) {
            return None;
        }
        let own_slots = sig.as_ref().map_or(0, |sig| sig.own_type_params().len());
        let block_declares_none =
            (sig.as_ref()).is_none_or(|sig| sig.declaring_type_params().is_empty());
        let names_own = !written.is_empty() && !self.turbofish_leaves_slot(&written, own_slots);
        // A turbofish names only the method's own slots, so the receiver's are
        // inferred wherever it declares any.
        let solved = if names_own && block_declares_none {
            (Vec::new(), written)
        } else {
<<<<<<< HEAD
            let (mut impl_args, inferred) = self.infer_static_method_type_args(
||||||| e47d91f21524
            let (impl_args, inferred) = self.infer_static_method_type_args(
=======
            let (impl_args, inferred) = self.infer_static_method_type_args(
                callee,
>>>>>>> origin/main
                callee.receiver,
<<<<<<< HEAD
                callee.method_name,
                picked,
||||||| e47d91f21524
                callee.method_name,
=======
>>>>>>> origin/main
                raw_args,
                args,
                expected_type,
                span,
                given,
            );
            if picked.is_none()
                && let Some(block) = sig.as_ref().and_then(|sig| sig.declaring_impl)
            {
                let table = self.tysys.type_table.borrow();
                impl_args.truncate(table.impl_target_args(block).len());
            }
            if !names_own {
                self.merge_turbofish_type_args(&mut written, &inferred);
            }
            (impl_args, written)
        };
        Some(self.settled_static_type_args(params, sig, solved, args))
    }

    /// `solved`, what a static call settled its callee `sig`'s slots to, with
    /// what the bounds of `params`, the method's own, then project.
    pub(super) fn settled_static_type_args(
        &mut self,
        params: Vec<ast::GenericParam>,
        sig: Option<MethodSig>,
        (impl_args, mut method_args): (Vec<TypeId>, Vec<TypeId>),
        args: &[TypeId],
    ) -> StaticTypeArgs {
        // A method-level parameter bound only through another's associated
        // type (`..V` off `Holes`) is projected once the owner is inferred, as
        // the free-function path does; the bound check then sees it concrete.
        if !method_args.is_empty() {
            let method_def = sig.as_ref().map(|sig| sig.def);
            self.project_assoc_bound_args(method_def, &params, &mut method_args);
        }
        let effect_rows = sig.as_ref().map_or_else(EffectRows::default, |sig| {
            let table = self.tysys.type_table.borrow();
            table.call_effect_binding(&sig.decl.param_types, args)
        });
        StaticTypeArgs {
            params,
            sig,
            impl_args,
            method_args,
            effect_rows,
        }
    }

    /// Holds a static call's own type arguments to the method's bounds.
    /// `Self` is the receiver at the call, so a bound written
    /// `Assoc = Self::Item` projects off it as it does on a method call.
    pub(super) fn enforce_static_method_bounds(
        &mut self,
        callee: StaticCallee,
        type_args: &StaticTypeArgs,
        receiver_type: TypeId,
        span: token::Span,
    ) {
<<<<<<< HEAD
        let declaring_trait =
            (type_args.sig.as_ref()).and_then(|sig| self.tysys.signatures.declaring_trait(sig));
        let self_binding =
            receiver.map(|receiver| SelfBinding::of_static(receiver, declaring_trait));
||||||| e47d91f21524
        let self_binding = receiver.map(|receiver| SelfBinding::of_static(receiver, None));
=======
        let receiver =
            self.static_receiver_at_call(callee, receiver_type, &type_args.impl_args, span);
>>>>>>> origin/main
        // A call that infers nothing settles no argument of the block.
        let impl_args = (type_args.sig.as_ref()).map_or_else(Vec::new, |sig| {
            self.static_frame_args(sig, &type_args.impl_args)
        });
        let site = BoundSite {
            self_binding: Some(SelfBinding::of_static(receiver, None)),
            impl_args: &impl_args,
            rows: BoundRows::All(&type_args.effect_rows),
        };
        self.enforce_type_arg_bounds(&type_args.params, &type_args.method_args, site, span);
    }

    /// The type a static call is made on: `receiver_type` as written, or where
    /// it is a generic one spelled without its arguments, the instance at the
    /// `impl_args` the call inferred. They start with the arguments of the type
    /// that owns the static, which a newtype inheriting it is solved from.
    fn static_receiver_at_call(
        &mut self,
        callee: StaticCallee,
        receiver_type: TypeId,
        impl_args: &[TypeId],
        span: token::Span,
    ) -> TypeId {
        let owner = self.static_owner_key(callee.receiver, callee.method_name);
        if let Some(inherited) =
            self.inherited_static(callee.receiver.key(), &owner, impl_args, span)
        {
            return inherited.newtype;
        }
        self.receiver_at_impl_args(callee.receiver, receiver_type, impl_args, span)
    }

    /// `receiver_type`, the type `receiver` names, at the `impl_args` a call to
    /// a static it owns settled, which start with its own.
    fn receiver_at_impl_args(
        &mut self,
        receiver: &ReceiverId,
        receiver_type: TypeId,
        impl_args: &[TypeId],
        span: token::Span,
    ) -> TypeId {
        let arity = self.receiver_generic_arity(receiver).unwrap_or(0);
        match (receiver.key().decl(), impl_args.get(..arity)) {
            (Some(def), Some(own @ [_, ..])) => {
                self.generic_instance_of(def, own.to_vec(), Some(span))
            }
            _ => receiver_type,
        }
    }

    /// Infer a generic static method's type arguments at `receiver`, the one
    /// `callee` names or the base it inherits the static from, in the call's
    /// own variables: `given` where the call instantiated this signature's
    /// slots before its arguments resolved, fresh ones otherwise. Returns
    /// `(declaring_args, method_args)` — the first from `impl Container<T>`, the
    /// second from `fn make<U>()` — either possibly empty. A slot nothing
    /// answers comes back as the declaration's own parameter. `picked` is as
    /// [`Self::static_call_type_args`] takes it.
    #[expect(clippy::too_many_arguments)]
    fn infer_static_method_type_args(
        &mut self,
        callee: StaticCallee,
        receiver: &ReceiverId,
<<<<<<< HEAD
        method_name: &str,
        picked: Option<&MethodSig>,
||||||| e47d91f21524
        method_name: &str,
=======
>>>>>>> origin/main
        raw_args: &[Expr],
        args: &[TypeId],
        expected_type: Option<TypeId>,
        span: token::Span,
        given: Option<GivenSlots<'_>>,
    ) -> (Vec<TypeId>, Vec<TypeId>) {
        let method_name = callee.method_name;
        let expected_args = self.expected_receiver_args(receiver, method_name, expected_type);
        // The resolution reads these arguments and finds nothing to call.
        if self.declared_by_no_reaching_block(receiver, method_name, &expected_args) {
            return (expected_args, vec![]);
        }
        let key = receiver.key();
        if let Some(owner) = self.newtype_static_target(receiver, method_name) {
            return self.infer_through_newtype(
                callee,
                owner,
<<<<<<< HEAD
                method_name,
                picked,
||||||| e47d91f21524
                method_name,
=======
>>>>>>> origin/main
                raw_args,
                args,
                expected_type,
                span,
                given,
            );
        }
        let Some(sig) = picked.cloned().or_else(|| {
            self.static_call_sig_or_inherited(key, method_name, SigChoice::Any, &expected_args)
        }) else {
            return (self.derived_impl_args(key, method_name, args), vec![]);
        };
        self.solve_static_slots(
            &sig,
            StaticSolve {
                receiver,
                self_type: None,
                method_name,
                raw_args,
                args,
                expected_type,
                span,
                given,
            },
        )
    }

    /// What a static call settles the slots of `sig`, its callee, to: the
    /// receiver, the arguments and the type expected of the call first, then
    /// the slots' defaults and what their bounds project. Every spelling asks
    /// it. Answers as [`Self::infer_static_method_type_args`] does.
    pub(super) fn solve_static_slots(
        &mut self,
        sig: &MethodSig,
        solve: StaticSolve<'_>,
    ) -> (Vec<TypeId>, Vec<TypeId>) {
        let StaticSolve {
            receiver,
            self_type,
            method_name,
            raw_args,
            args,
            expected_type,
            span,
            given,
        } = solve;
        if sig.decl.type_params.is_empty() {
            return (vec![], vec![]);
        }

        let all_param_ids = sig.decl.type_param_ids();
        let decl_return_type = sig.decl.return_type;

        // `args` are the arguments as written, so they begin with the receiver
        // when the method declares one. Dropping it here would slide every pair
        // one position left and solve each slot from the wrong argument.
<<<<<<< HEAD
        let (names, owners) = self.sig_slots(sig);
||||||| e47d91f21524
        let (names, owners) = self.sig_slots(&sig);
=======
        let owners = self.slot_decls(&sig);
>>>>>>> origin/main
        let fresh;
        let given = given.filter(|given| given.slots == all_param_ids);
        let inst = if let Some(given) = given {
            given.inst
        } else {
            fresh = self.instantiate(
                &all_param_ids,
                &Instantiation {
                    trait_frame: Some(&sig.trait_frame),
                    ..Instantiation::of(InstanceKind::Method, method_name, span)
                },
            );
            &fresh
        };
        // A receiver spelled with its type, as `Self` is, is the declaring
        // block's target at the call's slots.
        if let (Some(receiver_type), Some(block)) = (receiver.ty(), sig.declaring_impl) {
            let target = self.tysys.type_table.borrow().impl_target_whole(block);
            let target = self.instantiate_type(target, inst);
            self.equate(target, receiver_type);
        }
        let param_types = self.instantiate_types(&sig.decl.param_types, inst);
        let ret = decl_return_type.map(|declared| self.instantiate_type(declared, inst));
        let solved = self.solve_call_in_context(CallSolve {
            slots: &inst.vars,
            param_types: &param_types,
            args,
            raw_args,
            ret: ret.zip(expected_type),
        });
        // A given slot still open stays the call's own variable, which the
        // arguments were typed by and a literal among them may wait at. One of
        // this solve's stands as its own parameter, which in the block's own
        // body is an answer too (`Self::one()`), so which are open is kept.
        let left_open: Vec<bool> = {
            let table = self.tysys.type_table.borrow();
            (solved.iter())
                .map(|&answer| given.is_none() && table.is_infer_var(answer))
                .collect()
        };
        if given.is_none() {
            // The site reports the slot each parameter below stands for.
            self.abandon(inst);
        }
        let mut inferred: Vec<TypeId> = (solved.iter().zip(&all_param_ids).zip(&left_open))
            .map(|((&answer, &param), &open)| if open { param } else { answer })
            .collect();
        let split = sig.declaring_split();

        // A method-level slot the arguments do not pin takes the default its
        // declaration wrote (WEP 2026-04-11), as the instance spelling does.
<<<<<<< HEAD
        self.fill_static_default_type_args(
            sig,
            &receiver.at_type(self_type),
            &mut inferred[split..],
        );
||||||| e47d91f21524
        let defaulted = self.fill_static_default_type_args(
            &sig,
            &receiver.at_type(None),
            &mut inferred[split..],
        );
        if !defaulted && !answered_any {
            return (vec![], vec![]);
        }
=======
        let defaulted = self.fill_static_default_type_args(&sig, callee, &mut inferred, args, span);
        if !defaulted && !answered_any {
            return (vec![], vec![]);
        }
>>>>>>> origin/main
        // A slot the arguments reach only through a bound's associated type
        // (`impl<T> W<T> { fn of<S: AsSlice<Elem = T>>(s: &S) }`, or the
        // block's own `impl<T: Tr<Out = U>, U>`) is projected off the owner
        // the arguments did settle.
<<<<<<< HEAD
        self.resolve_assoc_bounds_in(&owners, 0, &names, &mut inferred);
        let reached = (self.tysys).packs_args_reach(&sig.decl.param_types, args.len());
        let mut own = inferred.split_off(split);
        self.settle_unreached_packs(
            &sig.own_params,
            &sig.own_type_param_ids(),
            &mut own,
            &reached,
        );
        inferred.extend(own);
        let still_open = |i: usize| left_open[i] && inferred[i] == all_param_ids[i];
        if (0..inferred.len()).all(still_open) {
            return (vec![], vec![]);
||||||| e47d91f21524
        self.resolve_assoc_bounds_in(&owners, 0, &names, &mut inferred);
        // The arguments were typed by the given variables, which a default or
        // a projection above answers too.
        if given.is_some() {
            self.record_instantiation(inst, &inferred);
=======
        self.resolve_assoc_bound_args(&owners, &mut inferred);
        // The arguments were typed by the given variables, which a default or
        // a projection above answers too.
        if given.is_some() {
            self.record_instantiation(inst, &inferred);
>>>>>>> origin/main
        }
        // An argument's type may hold these variables, or one they met, which a
        // default or a projection above answers too.
        let answers: Vec<TypeId> = (inferred.iter().zip(&inst.vars).enumerate())
            .map(|(i, (&answer, &var))| if still_open(i) { var } else { answer })
            .collect();
        self.record_instantiation(inst, &answers);
        (
<<<<<<< HEAD
            self.declaring_slot_values(sig, &inferred[..split]),
||||||| e47d91f21524
            self.declaring_slot_values(&sig, &inferred[..split]),
=======
            self.declaring_slot_values(&sig, &inferred[..split], args),
>>>>>>> origin/main
            inferred[split..].to_vec(),
        )
    }

    /// [`Self::infer_static_method_type_args`] on a newtype declaring nothing of
    /// the name, which calls its base's at `base`: solved there, then held to
    /// the shape the newtype gives the base's arguments, so
    /// `type Wl<T> = Wrap<List<T>>` takes a `List<i32>` for `Wrap`'s slot and
    /// never an `i32`. A slot that shape leaves open comes back as a bare
    /// variable nothing answers, which the uninferred report then names. An
    /// expected instance of the newtype is read at the base, as the arguments
    /// are.
    #[expect(clippy::too_many_arguments)]
    fn infer_through_newtype(
        &mut self,
        callee: StaticCallee,
        base_key: ImplTargetKey,
<<<<<<< HEAD
        method_name: &str,
        picked: Option<&MethodSig>,
||||||| e47d91f21524
        method_name: &str,
=======
>>>>>>> origin/main
        raw_args: &[Expr],
        args: &[TypeId],
        expected_type: Option<TypeId>,
        span: token::Span,
        given: Option<GivenSlots<'_>>,
    ) -> (Vec<TypeId>, Vec<TypeId>) {
        let key = callee.receiver.key();
        let newtype = key
            .decl()
            .expect("a newtype receiver names its declaration");
        let (base_args, expected_at_base) =
            self.at_inherited_base(Some(newtype), base_key.decl(), args, expected_type);
        let base = ReceiverId::keyed(base_key.clone(), None);
        let (inferred, method_args) = self.infer_static_method_type_args(
            callee,
            &base,
<<<<<<< HEAD
            method_name,
            picked,
||||||| e47d91f21524
            method_name,
=======
>>>>>>> origin/main
            raw_args,
            &base_args,
            expected_at_base,
            span,
            given,
        );
        match self.newtype_at_base_args(key, base_key.decl(), &inferred, span) {
            Some((_, mut shaped)) => {
                // The base's slots are the call's own variables, which the
                // arguments were typed by: a shape the newtype fixes answers
                // them. One it leaves open is reported as the newtype's.
                for (&slot, &answer) in inferred.iter().zip(&shaped) {
                    if !self.tysys.type_table.borrow().contains_infer_var(answer) {
                        self.equate(slot, answer);
                    }
                }
                // The block's slots past its target's positions, which the
                // newtype shapes none of.
                let past = inferred.get(shaped.len()..).unwrap_or_default();
                shaped.extend(self.apply_infer_holes_each(past));
                (shaped, method_args)
            }
            None => (inferred, method_args),
        }
    }

    /// Defer the slots a static call left unanswered to the end of the body,
    /// as [`Self::defer_or_report_uninferred_fn_type_args`] does a free
    /// function's: a slot left as the callee's own binder would read as
<<<<<<< HEAD
    /// whatever the caller declares under that name. `receiver` is what `Self`
    /// means at the call, and `sig` the one signature that can answer it: none
    /// where several impls declare the name and the call has picked none yet,
    /// since complaining about one of their slots names a declaration the
    /// arguments may not even select.
||||||| e47d91f21524
    /// whatever the caller declares under that name. `receiver` is what `Self`
    /// means at the call.
=======
    /// whatever the caller declares under that name. `receiver_type` is the
    /// receiver as written.
>>>>>>> origin/main
    pub(super) fn defer_uninferred_static_method_type_args(
        &mut self,
        callee: StaticCallee,
        sig: Option<&MethodSig>,
        type_args: &mut StaticTypeArgs,
        receiver_type: TypeId,
        span: token::Span,
    ) {
        let StaticCallee {
            receiver: static_receiver,
            method_name: suffix,
        } = callee;
        let prefix = static_receiver
            .spelled(self.tysys.resolutions.defs())
            .to_string();
        let StaticTypeArgs {
            impl_args: impl_type_args,
            method_args: method_type_args,
            ..
        } = type_args;
        let Some(sig) = sig else {
            self.report_uninferred_derived_type_args(static_receiver, suffix, impl_type_args, span);
            return;
        };
        let (declaring_slots, method_slots) = (sig.declaring_type_params(), sig.own_type_params());
        if declaring_slots.is_empty() && method_slots.is_empty() {
            return;
        }

        let scope_params = self.scope_type_param_ids();
        let unresolved = |this: &Self, slot: Option<&TypeId>| -> bool {
            slot.is_none_or(|&t| this.slot_unanswered(t, &scope_params))
        };

        let impl_unresolved =
            self.receiver_slots_where(sig, impl_type_args, |this, slot| unresolved(this, slot));
        let method_unresolved: Vec<(usize, String)> = method_slots
            .iter()
            .enumerate()
            .filter(|&(i, _)| unresolved(self, method_type_args.get(i)))
            .map(|(i, (name, _))| (i, name.clone()))
            .collect();
        if impl_unresolved.is_empty() && method_unresolved.is_empty() {
            return;
        }
        let owner = static_slot_owner(&prefix, suffix, !impl_unresolved.is_empty());
        for (type_args, unresolved) in [
            (&mut *impl_type_args, &impl_unresolved),
            (&mut *method_type_args, &method_unresolved),
        ] {
            for (slot, name) in unresolved {
                let inferred = type_args.get(*slot).copied();
                if type_args.len() <= *slot {
                    type_args.resize(slot + 1, TypeTable::ERROR);
                }
                type_args[*slot] = self.defer_slot(inferred, span, owner.clone(), name);
            }
        }
<<<<<<< HEAD
        let (names, owners) = self.sig_slots(sig);
        let impl_slots = self.declaring_slots(sig);
||||||| e47d91f21524
        let (names, owners) = self.sig_slots(&sig);
        let impl_slots = self.declaring_slots(&sig);
=======
        let owners = self.slot_decls(&sig);
        let impl_slots = self.declaring_slots(&sig);
>>>>>>> origin/main
        let args: Vec<TypeId> = (impl_slots.iter())
            .map(|&(_, slot)| impl_type_args[slot])
            .chain(method_type_args.iter().copied())
            .collect();
        let opened: Vec<usize> = (impl_slots.iter().enumerate())
            .filter(|(_, (_, slot))| impl_unresolved.iter().any(|(open, _)| open == slot))
            .map(|(i, _)| i)
            .chain((method_unresolved.iter()).map(|(i, _)| impl_slots.len() + i))
            .collect();
<<<<<<< HEAD
        let trait_args = self.default_trait_args(sig, impl_type_args);
        let declaring_trait = self.tysys.signatures.declaring_trait(sig);
||||||| e47d91f21524
        let trait_args = self.default_trait_args(&sig, impl_type_args);
=======
        let trait_args = self.trait_args_of_sig(&sig, impl_type_args);
        let receiver = self.static_receiver_at_call(callee, receiver_type, impl_type_args, span);
>>>>>>> origin/main
        let site = BoundSite {
<<<<<<< HEAD
            self_binding: receiver
                .map(|receiver| SelfBinding::of_static(receiver, declaring_trait)),
||||||| e47d91f21524
            self_binding: receiver.map(|receiver| SelfBinding::of_static(receiver, None)),
=======
            self_binding: Some(SelfBinding::of_static(receiver, None)),
>>>>>>> origin/main
            impl_args: &trait_args,
            rows: BoundRows::Unbound,
        };
        self.hold_opened_slots(&owners, &args, &opened, site, span);
    }

    /// The newtype a static call's receiver is, where it inherits the static
    /// from the link `owner` below it, at the arguments `owner_args` give that
    /// link. The resolution retypes a newtype declaring no parameters itself;
    /// one declaring some is solved from `owner_args` here, as far as they
    /// answer it. `None` where the receiver owns the static.
    pub(super) fn inherited_static(
        &mut self,
        receiver: &ImplTargetKey,
        owner: &ImplTargetKey,
        owner_args: &[TypeId],
        span: Span,
    ) -> Option<InheritedStatic> {
        if owner == receiver {
            return None;
        }
        let link = owner.decl();
        let (newtype, _) = self.newtype_at_base_args(receiver, link, owner_args, span)?;
        let base = self.tysys.type_table.borrow().inherited_base(newtype, link);
        Some(InheritedStatic { newtype, base })
    }

    /// The signature a static call on the receiver `key` names.
    pub(super) fn static_call_sig(
        &self,
        key: &ImplTargetKey,
        method_name: &str,
        choice: SigChoice,
        receiver_args: &[TypeId],
    ) -> Option<MethodSig> {
        match choice {
            SigChoice::Any => self.qualified_method_sig_reaching(key, method_name, receiver_args),
            SigChoice::Unique => self.unique_qualified_method_sig(key, method_name),
        }
    }

    /// [`Self::static_call_sig`], or the trait default the receiver inherits
    /// without overriding it, which no impl block lists. An overloaded name has
    /// no [`SigChoice::Unique`] one, whether a block overloads it by writing it
    /// or by inheriting its trait's default beside another that writes it.
    pub(super) fn static_call_sig_or_inherited(
        &self,
        key: &ImplTargetKey,
        method_name: &str,
        choice: SigChoice,
        receiver_args: &[TypeId],
    ) -> Option<MethodSig> {
        let written = self.static_call_sig(key, method_name, choice, receiver_args);
        let overloaded = matches!(choice, SigChoice::Unique)
            && match &written {
                None => (self.qualified_method_decl_ids(key, method_name).next()).is_some(),
                Some(sig) => self.inherited_beside(key, method_name, sig),
            };
        if overloaded {
            return None;
        }
        written.or_else(|| self.inherited_default_method_sig(key, method_name, choice))
    }

    /// Whether another impl on `key` of the trait whose block writes `sig`
    /// inherits the trait's default of it.
    fn inherited_beside(&self, key: &ImplTargetKey, method_name: &str, sig: &MethodSig) -> bool {
        let trait_of = |block| self.tysys.signatures.impl_trait(block);
        let Some(trait_decl) = sig.declaring_impl.and_then(trait_of) else {
            return false;
        };
        let headers = &self.tysys.trait_env.impl_headers;
        (self
            .tysys
            .trait_env
            .impl_index
            .get(key)
            .into_iter()
            .flatten())
        .any(|&block| {
            trait_of(block) == Some(trait_decl)
                && !(headers[&block].methods.iter()).any(|m| m.name == method_name)
        })
    }

    /// [`Self::static_call_sig_or_inherited`] at the link of a newtype chain
    /// that owns the static, which [`Self::infer_through_newtype`] solves at.
    /// A link below the receiver is read at any arguments: `receiver_args`
    /// spell the receiver.
    pub(super) fn owner_static_sig(
        &mut self,
        receiver: &ReceiverId,
        method_name: &str,
        choice: SigChoice,
        receiver_args: &[TypeId],
    ) -> Option<MethodSig> {
        let key = receiver.key();
        match self.newtype_static_target(receiver, method_name) {
            Some(owner) => self.static_call_sig_or_inherited(&owner, method_name, choice, &[]),
            None => self.static_call_sig_or_inherited(key, method_name, choice, receiver_args),
        }
    }

    /// What writing `link`, the receiver at the link declaring `sig`, and
    /// `trait_args` on its trait settles of `sig`: each type of its frame with
    /// the written one standing for it. A trait argument the block writes
    /// without its parameters settles a `_` only where one of the call's
    /// `arg_count` arguments reads it, and so chose the impl by it: another
    /// impl may write another.
    pub(super) fn settled_by_spelling(
        &self,
        sig: &MethodSig,
        link: TypeId,
        method_name: &str,
        trait_args: &[TypeId],
        arg_count: usize,
    ) -> Vec<(TypeId, TypeId)> {
        let table = self.tysys.type_table.borrow();
        let Some(block) = sig.declaring_impl else {
            let args = table.declared_type_args(link).unwrap_or_default();
            let slots = sig.declaring_type_params().iter().map(|&(_, slot)| slot);
            return slots.zip(args).collect();
        };
        let read = self.trait_args_read(block, method_name, arg_count);
        let on_trait = (table.impl_trait_args(block).iter().copied())
            .zip(trait_args.iter().copied())
            .enumerate()
            .filter(|&(i, (declared, _))| table.contains_type_param(declared) || read.contains(&i))
            .map(|(_, pair)| pair);
        std::iter::once((table.impl_target_whole(block), link))
            .chain(on_trait)
            .collect()
    }

    /// The positions among the arguments of `block`'s trait that the first
    /// `arg_count` parameters of its `method_name` mention.
    fn trait_args_read(&self, block: DefId, method_name: &str, arg_count: usize) -> Vec<usize> {
        let trait_decl = self.tysys.signatures.impl_trait(block);
        let Some((frame, sig)) =
            trait_decl.and_then(|decl| self.typing_declaration(decl, method_name))
        else {
            return Vec::new();
        };
        let table = self.tysys.type_table.borrow();
        let params = &sig.decl.param_types;
        let read = |slot: TypeId| {
            (params.iter().take(arg_count)).any(|&param| table.mentions_any(param, &[slot]))
        };
        (0..frame.params.len())
            .filter(|&i| frame.params[i].is_some_and(read))
            .collect()
    }

    /// [`TypeSystem::trait_declaration`](super::tysys::TypeSystem::trait_declaration)
    /// where it can type the arguments of a call that has chosen no impl. A
    /// trait taking a pack cannot, since no one variable stands for its run.
    fn typing_declaration(
        &self,
        trait_decl: DefId,
        method_name: &str,
    ) -> Option<(Arc<TraitFrame>, &MethodSig)> {
        let (frame, declared) = self.tysys.trait_declaration(trait_decl, method_name)?;
        frame.pack.is_none().then_some((frame, &declared.sig))
    }

    /// The type parameters of the block `declaring_impl` as `receiver_args`,
    /// what the call settled them to, bind them, or the static's receiver
    /// `target` where it settled none.
    pub(super) fn static_impl_frame(
        &self,
        target: TypeId,
        receiver_args: &[TypeId],
        declaring_impl: Option<DefId>,
    ) -> SettledFrame {
        let Some(id) = declaring_impl else {
            return SettledFrame::default();
        };
        let spelled = self
            .tysys
            .receiver_args_at_impl(Some(target), receiver_args, declaring_impl)
            .unwrap_or_default();
        let slots = self
            .tysys
<<<<<<< HEAD
            .impl_spelled_slots(&self.annotate_ctx, id, &spelled);
        SettledFrame::of_block(&mut self.tysys.type_table.borrow_mut(), id, &slots)
||||||| e47d91f21524
            .impl_slots(&self.annotate_ctx, id, &declaring_args);
        slots.extend(written);
        let frame = SettledFrame::of_block(&mut self.tysys.type_table.borrow_mut(), id, &slots);
        (declaring_args, frame)
=======
            .impl_slots(&self.annotate_ctx, id, &declaring_args);
        slots.extend(written);
        let ask = ImplAsk::Positions(&declaring_args);
        let fill = self.tysys.header_fill(id, ask, slots);
        let frame = SettledFrame::of_block(&mut self.tysys.type_table.borrow_mut(), id, &fill);
        (declaring_args, frame)
>>>>>>> origin/main
    }

    /// Report an argument list a static method's signature cannot accept,
    /// returning `false` once a diagnostic was emitted. Shared by the three
    /// spellings that reach one: `Type::method(…)`, `Type::<T>::method(…)` and
    /// `ns::Type::method(…)`. A parameter still carrying a type param the
    /// caller does not declare belongs to a blanket's pack, which the call
    /// site cannot pin: it counts toward arity but its type is not compared.
    pub(super) fn check_static_call_args(
        &mut self,
        param_types: &[TypeId],
        args: &[TypeId],
        arg_sites: &[ArgSite],
        static_method_defaults: &[(String, Option<ast::Expr>)],
        span: Span,
    ) -> bool {
        assert_eq!(
            args.len(),
            arg_sites.len(),
            "every resolved argument carries the span it was written at"
        );
        let optional = static_method_defaults
            .iter()
            .filter(|(_, d)| d.is_some())
            .count();
        if !Self::arg_count_fits(args.len(), param_types.len(), optional) {
            let _ = self.emit(TypeError::ArgumentCountMismatch {
                expected: param_types.len(),
                found: args.len(),
                span,
            });
            return false;
        }
        let scope = self.scope_type_param_ids();
        for (i, (arg, &expected)) in args.iter().zip(param_types).enumerate() {
            if !self
                .tysys
                .type_table
                .borrow()
                .type_params_all_in(expected, scope.ids())
            {
                continue;
            }
            self.typecheck_arg(*arg, expected, arg_sites[i]);
        }
        true
    }

    /// Report why a static call's arguments matched no impl, when the
    /// receiver's impls explain it: a blanket impl this path cannot
    /// instantiate, or concrete impls none of which accept the arguments'
    /// types. Returns whether an error was emitted — the caller then stops
    /// instead of building an unresolvable mangled name (an ICE at WIR build).
    pub(super) fn report_unmatched_static_arg(
        &mut self,
        recv: StaticReceiver<'_>,
        method_name: &str,
        arg_types: &[TypeId],
        span: Span,
    ) -> bool {
        // A newtype inheriting the static answers with the impls of the link
        // that owns it, as the resolution does, so the survey reads them there.
        if let Some(owner_key) = self.newtype_static_target(recv.receiver, method_name) {
            let (owner_type, owner_arg_types) =
                self.at_owner_link(recv.receiver, &owner_key, arg_types);
            let owner = ReceiverId::keyed(owner_key, owner_type);
            let owner_recv = StaticReceiver {
                receiver: &owner,
                ..recv
            };
            return self.report_unmatched_static_arg(
                owner_recv,
                method_name,
                &owner_arg_types,
                span,
            );
        }
        let struct_name = recv
            .receiver
            .spelled(self.tysys.resolutions.defs())
            .to_string();
        let mut survey = self.static_arg_survey(recv, method_name);
        retain_one_per_param_list(&mut survey.candidates);
        let spelled = render_type_list(&self.tysys.type_table.borrow(), arg_types);
        // The trait the first candidate names. Where several traits supply the
        // name the call is an overload, reported before it reaches here.
        let Some(trait_name) = survey.candidates.first().map(|c| c.trait_name.clone()) else {
            return false;
        };
        // An impl the first argument matches is one the selection kept, so the
        // call did not fail on that argument: it failed on the list. Reporting
        // the unmatched case here named the argument as both unaccepted and
        // available.
        if survey
            .candidates
            .iter()
            .any(|c| c.params.first() == arg_types.first())
        {
            let _ = self.emit(TypeError::NoMatchingArgumentList {
                trait_name,
                receiver: struct_name,
                method: method_name.to_string(),
                span,
            });
            return true;
        }
        let mut candidates: Vec<String> = survey
            .candidates
            .iter()
            .map(|c| c.spelling.clone())
            .collect();
        let mut arg_type = spelled;
        // Two modules' same-named types spell alike, and the message would
        // name the argument as both unaccepted and available.
        if candidates.contains(&arg_type) {
            let table = self.tysys.type_table.borrow();
            arg_type = render_type_list_qualified(&table, arg_types);
            candidates = survey
                .candidates
                .iter()
                .map(|c| render_type_list_qualified(&table, &c.params))
                .collect();
        }
        let _ = self.emit(TypeError::NoMatchingTraitArgument {
            trait_name,
            receiver: struct_name,
            method: method_name.to_string(),
            arg_type,
            candidates,
            span,
        });
        true
    }

    /// The shared preselect entry for a static call (`Wrapper::from(42)`, in
    /// either its static-call or plain-call spelling). It runs before the
    /// callee is resolved, and its answer is what the resolution keys on:
    /// resolving without the arguments and mangling with them is two answers
    /// for one call.
    pub(super) fn preselect_static_args(
        &mut self,
        recv: StaticReceiver<'_>,
        method_name: &str,
        args: &[ast::Expr],
        span: Span,
        ctx: &FunctionContext,
    ) -> PreselectedArg {
        if args.is_empty() || self.has_inherent_static_method(recv.receiver.key(), method_name) {
            return PreselectedArg::Undecided;
        }
        let classes: Vec<ArgClass> = args
            .iter()
            .map(|arg| self.synthesize_arg_class(arg, ctx))
            .collect();
        // A trait's default body reads `Self` off the receiver's type. Resolved
        // here rather than asked of every caller: it costs a scope, and the
        // returns above are the calls that never survey (WEP: "Resolving is not
        // free").
        let Some(receiver_type) = self.static_receiver_instance(recv.receiver) else {
            return PreselectedArg::Undecided;
        };
        let typed = recv.receiver.at_type(Some(receiver_type));
        let recv = StaticReceiver {
            receiver: &typed,
            ..recv
        };
        match self.static_arg_preselect(recv, method_name, &classes) {
            ArgPreselect::Selected(params) => PreselectedArg::Types(params),
            ArgPreselect::Ambiguous(candidates) => {
                let _ = self.emit(TypeError::AmbiguousStaticArgument {
                    receiver: recv
                        .receiver
                        .spelled(self.tysys.resolutions.defs())
                        .to_string(),
                    method: method_name.to_string(),
                    candidates,
                    span,
                });
                PreselectedArg::Reported
            }
            ArgPreselect::Pass => PreselectedArg::Undecided,
        }
    }

    /// The type of a static's receiver, at variables where it is spelled
    /// without its arguments.
    pub(super) fn static_receiver_instance(&mut self, receiver: &ReceiverId) -> Option<TypeId> {
        if let Some(ty) = receiver.ty() {
            return Some(ty);
        }
        self.declared_type_at_variables(receiver.key())
            .map(|(instance, _)| instance)
            .or_else(|| self.static_receiver_type(receiver))
    }

    /// The types of the arguments of `site`, a call `lookup` leaves several
    /// impls of one trait to, read against the trait's own declaration of
    /// `method_name` at `trait_args`, open where none are written. The impls
    /// share that declaration, so what an argument settles of it types the
    /// others before any impl is chosen. `None` where `lookup` leaves no such
    /// choice, or no [`Self::typing_declaration`] does.
    pub(super) fn type_overloaded_args(
        &mut self,
        lookup: &StaticLookup,
        method_name: &str,
        trait_args: &[TypeId],
        mut site: ArgsSite<'_>,
        ctx: &mut FunctionContext,
    ) -> ControlFlow<TypeId, Option<Vec<TypeId>>> {
        let StaticLookup::Overloaded {
            trait_decl: Some(trait_decl),
            ..
        } = lookup
        else {
            return ControlFlow::Continue(None);
        };
        let declared = self.typing_declaration(*trait_decl, method_name);
        let (Some((frame, sig)), Some(self_type)) = (declared, site.self_type) else {
            return ControlFlow::Continue(None);
        };
        let mut sig = sig.clone();
        let trait_args: Vec<TypeId> = if trait_args.is_empty() {
            frame.params.iter().map(|_| self.mint_infer_var()).collect()
        } else {
            trait_args.to_vec()
        };
        sig.trait_frame =
            (self.tysys.type_table.borrow_mut()).frame_slots(&frame, self_type, &trait_args);
        let at_frame = (sig.decl).instantiate_slots(&self.tysys.type_table, &sig.trait_frame);
        if self.group_variadic_type_args_of(
            method_name,
            &sig.own_params,
            &mut site.type_args,
            site.span,
        ) {
            return ControlFlow::Break(TypeTable::ERROR);
        }
        let slot_names = slot_names(&sig.own_params, &self.tysys.resolutions);
        let signature = CalleeSignature {
            param_types: at_frame.param_types,
            slots: sig.own_type_param_ids(),
            declaring_slot_count: 0,
            return_type: sig.decl.return_type.map(|_| at_frame.return_type),
            slot_decls: (slot_names, sig.own_params),
            trait_frame: sig.trait_frame,
            settled: Vec::new(),
        };
        let resolved = self.resolve_args_against(Some(signature), site, None, ctx)?;
        // The impl the arguments select has slots of its own, which answer
        // these through the arguments and report what stays open.
        if let Some(inst) = &resolved.slot_instantiation {
            self.abandon(inst);
        }
        ControlFlow::Continue(Some(resolved.args))
    }

    /// Whether an inherent impl (`impl Type { … }`) declares a no-self method
    /// of this name. A conversion-call guard needs the distinction: a trait
    /// lookup returning `None` is a failure only when no inherent static can
    /// answer instead.
    pub(super) fn has_inherent_static_method(
        &self,
        target: &ImplTargetKey,
        method_name: &str,
    ) -> bool {
        self.tysys.inherent_shadows(target, method_name, false)
    }

    /// The argument preselect over a receiver's impls: `Selected` and
    /// `Ambiguous` short-circuit resolution, so it decides calls. It must run
    /// *before* the argument is elaborated — the expected type shaping a literal
    /// comes from the selected impl. Admissibility is [`Elaborator::class_admits`]
    /// over each impl's *resolved* parameter type, since spelling under-admits.
    pub(super) fn static_arg_preselect(
        &self,
        recv: StaticReceiver<'_>,
        method_name: &str,
        classes: &[ArgClass],
    ) -> ArgPreselect {
        // An opaque argument admits every parameter, so the rest decide. Every
        // argument opaque selects nothing, and shapes the arguments only where
        // the impls all declare one parameter list.
        let mut admitted: Vec<ArgCandidate> = self
            .static_arg_survey(recv, method_name)
            .candidates
            .into_iter()
            .filter(|c| self.params_admit(&c.params, classes))
            .collect();
        if let Some(expected) = recv.expected_return {
            self.narrow_to_expected_return(&mut admitted, expected, |c| c.return_type);
        }
        // Impls agreeing on a parameter list shape the arguments alike, so
        // what is left to choose among is the lists.
        retain_one_per_param_list(&mut admitted);
        // An impl leaving a slot to the call is told from another by the
        // arguments' types, which the resolution reads once they are
        // elaborated; only a numeric literal, whose width it would choose,
        // leaves that question open.
        if let [_, _, ..] = admitted.as_slice()
            && !classes.iter().any(ArgClass::leaves_width_open)
            && admitted.iter().any(|c| {
                self.tysys
                    .type_table
                    .borrow()
                    .impl_trait_sets_params(c.block)
            })
        {
            return ArgPreselect::Pass;
        }
        match admitted.as_slice() {
            [] => ArgPreselect::Pass,
            [only] => ArgPreselect::Selected(only.params.clone()),
            // A `Head` names a family, not a type — `Pair { a: 5 }` is a
            // `Pair` of something — so several same-head impls are the expected
            // answer, not a tie. A literal leaves a tie only where the impls
            // take it at different types. Elaborating the arguments decides
            // the rest.
            [first, rest @ ..] => {
                // Impls each leaving the type to their method's own slot take
                // a literal alike, though no two slots are one type.
                let table = self.tysys.type_table.borrow();
                let own_slot = |c: &ArgCandidate, i: usize| {
                    let slots = table.type_params_in(c.params[i]);
                    slots.iter().any(|slot| slot.owner != c.block)
                };
                let literal_separates = classes.iter().enumerate().any(|(i, class)| {
                    let differs = |c: &ArgCandidate| {
                        c.params[i] != first.params[i] && !(own_slot(c, i) && own_slot(first, i))
                    };
                    class.is_literal() && rest.iter().any(differs)
                });
                if !literal_separates || classes.iter().any(|c| matches!(c, ArgClass::Head(_))) {
                    return ArgPreselect::Pass;
                }
                ArgPreselect::Ambiguous(admitted.into_iter().map(|c| c.spelling).collect())
            }
        }
    }

    /// The first-parameter types the receiver's trait impls declare for
    /// `method_name` (`From<String>`'s `String` beside `From<i64>`'s `i64`,
    /// `Enc<A>`'s `A` beside `Enc<B>`'s `B`), in candidate order, plus the
    /// trait of any blanket among them. The parameter is read from the
    /// declaration rather than off the trait reference: a conversion trait's
    /// source type is also its trait argument, but no other trait's is.
    ///
    /// It walks the impls directly rather than reading the resolution, because
    /// its consumers need every candidate and the resolution keeps one.
    pub(super) fn static_arg_survey(
        &self,
        recv: StaticReceiver<'_>,
        method_name: &str,
    ) -> StaticArgSurvey {
        let mut survey = StaticArgSurvey::default();
        let receiver = recv.receiver;
        let receiver_args = self
            .tysys
            .receiver_declaring_args(receiver.ty(), recv.args, receiver.key().decl())
            .unwrap_or_default();
        for impl_def in self.trait_impls_for_receiver(receiver, &receiver_args) {
            let Some(trait_decl) = self.tysys.signatures.impl_trait(impl_def) else {
                continue;
            };
            // A qualified spelling names a trait, so another trait's impl is
            // not a candidate to weigh against: the same rule the resolution
            // applies, asked where the arguments are surveyed.
            let answers = match recv.required_trait {
                Some(required) => required == trait_decl,
                // A trait's declarations answer only where the trait is in
                // scope, as the resolution reads them.
                None => self
                    .tysys
                    .resolutions
                    .decl_in_scope(self.frame_module(), trait_decl),
            };
            if !answers {
                continue;
            }
            if !recv.required_args.is_empty()
                && !self.tysys.impl_answers_trait_args(
                    &self.annotate_ctx,
                    impl_def,
                    receiver.ty(),
                    recv.required_args,
                )
            {
                continue;
            }
            let header = &self.tysys.trait_env.impl_headers[&impl_def];
            // The same walk the rules read, so a body the block inherits is a
            // candidate here too.
            let ctx = &self.annotate_ctx;
            let Some(StaticOffer {
                selector,
                return_type,
                ..
            }) = (self.tysys).impl_static_offer(ctx, impl_def, method_name, &receiver_args)
            else {
                continue;
            };
            let trait_name = || {
                header
                    .trait_head_name()
                    .expect("trait_impls_for_receiver yields trait impls alone")
                    .to_string()
            };
            // The selection's own question, asked through the selection's own
            // answer: a blanket accepts a family rather than a type, so the
            // blanket resolver answers such a call and it is never an unmatched
            // alternative worth listing. Asking it a second way here is what
            // let the two disagree.
            let params = match selector {
                Selector::Absent => continue,
                Selector::Blanket(_) => {
                    unreachable!("a block offers the body it wrote or inherits, never a blanket's")
                }
                Selector::Params(params) => params,
            };
            // By the types, as `Selector` is: two distinct types printing one
            // name are two candidates, not one.
            let spelling = render_type_list(&self.tysys.type_table.borrow(), &params);
            // The expected type selects among candidates by their result, so
            // two taking the same parameters are one only where they return
            // the same too.
            if survey
                .candidates
                .iter()
                .any(|c| c.params == params && c.return_type == return_type)
            {
                continue;
            }
            survey.candidates.push(ArgCandidate {
                spelling,
                params,
                return_type,
                trait_name: trait_name(),
                block: impl_def,
            });
        }
        survey
    }

<<<<<<< HEAD
    /// Enforce the bounds of the impl block a static call selected at `slots`,
    /// what the call settled its parameters to, which no lookup filtered the
    /// block by: now where they are decided, and once settled where they are
    /// open.
    fn enforce_static_block_bounds(&mut self, block: DefId, slots: &TypeArgMap, span: Span) {
        self.require_impl_bounds_of(block, slots, span);
        let unmet =
            self.tysys
                .unmet_slot_bound(&self.annotate_ctx, block, slots, Unsettled::MayHold);
||||||| e47d91f21524
    /// Enforce the bounds of the impl block a static call selected at the
    /// receiver arguments it names, which no lookup filtered the block by:
    /// now where they are decided, and once settled where they are open.
    fn enforce_static_block_bounds(
        &mut self,
        block: Option<DefId>,
        receiver_args: &[TypeId],
        span: Span,
    ) {
        let Some(block) = block else {
            return;
        };
        self.require_impl_bounds_at(block, ImplAsk::Positions(receiver_args), span);
        let unmet = self
            .tysys
            .unmet_impl_bound(
                &self.annotate_ctx,
                block,
                None,
                Some(receiver_args),
                Unsettled::MayHold,
            )
            .or_else(|| {
                // A list past the receiver's positions spells the slots only
                // the trait arguments name, whose bounds no position reaches.
                if !self.tysys.type_table.borrow().impl_trait_sets_params(block) {
                    return None;
                }
                let slots = self
                    .tysys
                    .impl_spelled_slots(&self.annotate_ctx, block, receiver_args);
                self.tysys
                    .unmet_slot_bound(&self.annotate_ctx, block, &slots, Unsettled::MayHold)
            });
=======
    /// Enforce the bounds of the impl block a static call selected at the
    /// receiver arguments it names, which no lookup filtered the block by:
    /// now where they are decided, and once settled where they are open.
    fn enforce_static_block_bounds(
        &mut self,
        block: Option<DefId>,
        receiver_args: &[TypeId],
        span: Span,
    ) {
        let Some(block) = block else {
            return;
        };
        let ask = ImplAsk::Positions(receiver_args);
        self.require_impl_bounds_at(block, ask, span);
        let unmet = self
            .tysys
            .unmet_impl_bound(
                &self.annotate_ctx,
                block,
                None,
                Some(receiver_args),
                Unsettled::MayHold,
            )
            .or_else(|| {
                // A list past the receiver's positions spells the slots only
                // the trait arguments name, whose bounds no position reaches.
                if !self.tysys.type_table.borrow().impl_trait_sets_params(block) {
                    return None;
                }
                let slots = self
                    .tysys
                    .impl_spelled_slots(&self.annotate_ctx, block, receiver_args);
                let fill = self.tysys.header_fill(block, ask, slots);
                self.tysys
                    .unmet_slot_bound(&self.annotate_ctx, block, &fill, Unsettled::MayHold)
            });
>>>>>>> origin/main
        if let Some(unmet) = unmet {
            self.report_unmet(unmet, span);
        }
    }

    /// The key of the instance a static call reaches in `block` at
    /// `positions`, what the call settled its slots to, its bounds enforced
    /// there. A slot past them is settled by the call's `args`
    /// ([`Self::slot_instance_args`]). A block whose target places every slot
    /// is keyed by `receiver_args`, what the receiver's type holds, which for a
    /// tuple are its elements and not the slots. `return_type` comes back with
    /// the caller's projections answered, as the parameters already are.
    #[expect(clippy::too_many_arguments)]
    pub(super) fn static_instance_args(
        &mut self,
        block: Option<DefId>,
        positions: &[TypeId],
        receiver_args: &[TypeId],
        params: &mut [TypeId],
        args: &[TypeId],
        return_type: &mut TypeId,
        span: Span,
    ) -> Vec<TypeId> {
        let instance_args = block
            .and_then(|block| {
<<<<<<< HEAD
                let given = (self.tysys).impl_spelled_slots(&self.annotate_ctx, block, positions);
                self.enforce_static_block_bounds(block, &given, span);
                self.slot_instance_args(block, given, params, args, return_type, span)
||||||| e47d91f21524
                let mut given =
                    (self.tysys).impl_spelled_slots(&self.annotate_ctx, block, positions);
                if !written.is_empty() {
                    let written: TypeArgMap = written
                        .iter()
                        .map(|(&slot, &arg)| (slot, self.apply_infer_holes(arg)))
                        .collect();
                    self.owe_trait_arg_bounds(block, &given, &written, span);
                    *return_type = (self.tysys.type_table.borrow_mut())
                        .substitute_type_params(*return_type, &written);
                    given.extend(written);
                }
                self.slot_instance_args(block, given, params, args, return_type, span)
=======
                let slots = (self.tysys).impl_spelled_slots(&self.annotate_ctx, block, positions);
                let mut given =
                    (self.tysys).header_fill(block, ImplAsk::Positions(positions), slots);
                if !written.is_empty() {
                    let written: TypeArgMap = written
                        .iter()
                        .map(|(&slot, &arg)| (slot, self.apply_infer_holes(arg)))
                        .collect();
                    self.owe_trait_arg_bounds(block, &given, &written, span);
                    *return_type = (self.tysys.type_table.borrow_mut())
                        .substitute_type_params(*return_type, &written);
                    given = given.beside(&written);
                }
                self.slot_instance_args(block, &given, params, args, return_type, span)
>>>>>>> origin/main
            })
            .unwrap_or_else(|| receiver_args.to_vec());
        *return_type = self.answer_frame_projections(*return_type);
        instance_args
    }

    /// [`Self::fill_defaulted_method_type_args`] for the own slots of the
    /// static `callee` names in `inferred`, which lists the declaring block's
    /// ahead of them: a default may name those, or the receiver they make
    /// ([`Self::static_receiver_at_call`]).
    fn fill_static_default_type_args(
        &mut self,
        sig: &MethodSig,
        callee: StaticCallee,
        inferred: &mut [TypeId],
<<<<<<< HEAD
    ) {
||||||| e47d91f21524
    ) -> bool {
=======
        args: &[TypeId],
        span: Span,
    ) -> bool {
>>>>>>> origin/main
        if !sig.own_params.iter().any(|p| p.default.is_some()) {
            return;
        }
<<<<<<< HEAD
        let Some(receiver_type) = self.static_receiver_type(receiver) else {
            return;
||||||| e47d91f21524
        let Some(receiver_type) = self.static_receiver_type(receiver) else {
            return false;
=======
        let Some(receiver_type) = self.static_receiver_type(&callee.receiver.at_type(None)) else {
            return false;
>>>>>>> origin/main
        };
        let declaring_module = Some(sig.defaults_module.clone());
        let trait_decl = self.tysys.signatures.declaring_trait(sig);
        let (declaring, own) = inferred.split_at_mut(sig.declaring_split());
        let impl_args = self.declaring_slot_values(sig, declaring, args);
        let receiver_type = self.static_receiver_at_call(callee, receiver_type, &impl_args, span);
        let frame = self.static_frame_args(sig, &impl_args);
        self.fill_defaulted_method_type_args(
            &sig.own_params,
            SelfBinding::of_static(receiver_type, trait_decl),
            &frame,
            &sig.own_type_param_ids(),
            declaring_module,
<<<<<<< HEAD
            inferred,
        );
||||||| e47d91f21524
            inferred,
        )
=======
            own,
        )
>>>>>>> origin/main
    }

    /// [`Self::bind_method_type_args`] for a static whose arguments resolved
    /// before its own slots were instantiated: they are instantiated here, so
    /// an unsolved one is blamed on `name`, worded as a slot of `kind`.
    pub(super) fn bind_static_type_args(
        &mut self,
        explicit: Vec<TypeId>,
        kind: InstanceKind,
        name: &str,
        trait_frame: Option<&TypeArgMap>,
        input: MethodInferenceInput<'_>,
    ) -> (Vec<TypeId>, TypeArgMap) {
        assert!(
            input.inst.is_none(),
            "the static's own slots are instantiated here"
        );
        let inst = (!input.slots.is_empty()).then(|| {
            self.instantiate(
                input.slots,
                &Instantiation {
                    kind,
                    name,
                    span: input.span,
                    type_args: &explicit,
                    self_binding: Some(input.self_binding),
                    impl_args: input.impl_args,
                    trait_frame,
                },
            )
        });
        self.bind_method_type_args(
            explicit,
            MethodInferenceInput {
                inst: inst.as_ref(),
                ..input
            },
        )
    }

    /// The lists a `Type::method(...)` call checks and pads against. Every
    /// static spelling asks this one question, so none of them differs on the
    /// arity it checks.
    pub(super) fn static_callee_params(
        &mut self,
        receiver: &ReceiverId,
        method_name: &str,
        arg_types: Option<&[TypeId]>,
        (required_trait, required_args): (Option<DefId>, &[TypeId]),
        expected_return: Option<TypeId>,
    ) -> StaticLookup {
        self.resolve_static_callee(StaticQuery {
            arg_types,
            required_trait,
            required_args,
            expected_return,
            ..StaticQuery::of(receiver, method_name)
        })
    }
}

/// Keep the first candidate of each parameter list.
fn retain_one_per_param_list(candidates: &mut Vec<ArgCandidate>) {
    let mut seen: Vec<Vec<TypeId>> = Vec::new();
    candidates.retain(|c| {
        let fresh = !seen.contains(&c.params);
        if fresh {
            seen.push(c.params.clone());
        }
        fresh
    });
}
