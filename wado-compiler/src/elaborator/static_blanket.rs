//! A static call a value blanket (`impl<T: Bound> Trait for T`) answers: which
//! blankets cover a receiver, and the template instantiated at it.

use super::Elaborator;
use super::call::ArgSite;
use super::call::CalleeSignature;
use super::call::DefaultCallee;
use super::call::DefaultsAt;
use super::call::GivenSlots;
use super::call::OwnSlots;
use super::call::SettledFrame;
use super::instantiate::InstanceKind;
use super::method_call::UnappliedStatic;
use super::method_lookup::MethodInferenceInput;
use super::method_lookup::settled_args;
use super::sem::types::StaticMethodDispatch;
use super::sig::HeaderFill;
use super::sig::MethodSig;
use super::sig::Param;
use super::solver_bridge::ImplAsk;
use super::static_call::ReceiverId;
use super::static_call::StaticLookup;
use super::static_call::StaticQuery;
use super::trait_env::TraitEnv;
use super::trait_query::SelfBinding;
use super::trait_query::Unsettled;
use super::types::TypeError;
use super::tysys::TypeSystem;
use crate::Span;
use crate::ast;
use crate::ast::AstId;
use crate::ast::Expr;
use crate::compiler_host::CompilerHost;
use crate::defs::DefId;
use crate::elaborator::call::slot_type_bindings;
use crate::elaborator::trait_env::BlanketImpl;
use crate::elaborator::trait_env::BlanketReceiver;
use crate::module_source::ModuleSource;
use crate::name::FqTraitName;
use crate::name::FqTypeName;
use crate::name::LocalMethodName;
use crate::name::MethodName;
use crate::synthesis::template::blanket_impl_args;
use crate::synthesis::template::blanket_settled_slots;
use crate::tir::FunctionRef;
use crate::tir::MonomorphInfo;
use crate::tir::ResolvedType;
use crate::tir::TypeArgMap;
use crate::tir::TypeId;
use crate::type_table::TypeTable;

/// The value blanket a static call dispatches through.
pub(super) struct BlanketStatic {
    pub trait_name: FqTraitName,
    /// The receiver parameter as written (`T`) — what the static-method
    /// indices key on.
    pub param: String,
    pub binder: FqTypeName,
    pub module: ModuleSource,
    pub def: DefId,
}

impl<H: CompilerHost> Elaborator<'_, H> {
    /// Every value blanket supplying a static `method_name` that the receiver's
    /// bounds admit, in the order the blocks were written: those some instance
    /// meets, where the receiver leaves a variable open. The bounds are read
    /// at the receiver itself, not through its newtype chain: each link is
    /// asked on its own. Facts only: which of several answers is
    /// [`Elaborator::resolve_static_callee`]'s to decide.
    pub(super) fn applicable_blanket_statics(
        &self,
        receiver_type_id: TypeId,
        method_name: &str,
    ) -> Vec<(BlanketStatic, MethodSig)> {
        let is_newtype = (self.tysys.type_table.borrow()).is_newtype(receiver_type_id);
        let scope = self.type_lookup();
        self.value_blanket_statics(&self.tysys.trait_env, method_name)
            .into_iter()
            .filter(|(blanket, _)| {
                // What the base derives is the base link's to answer with.
                !is_newtype
                    || (blanket.bounds.iter().filter_map(|b| b.trait_.as_ref())).all(|bound| {
                        self.tysys.type_implements_trait_here(
                            &self.annotate_ctx,
                            &scope,
                            receiver_type_id,
                            bound,
                        )
                    })
            })
            .filter(|(blanket, _)| {
                let fill = self.blanket_fill(blanket.def, receiver_type_id);
                self.tysys
                    .unmet_slot_bound(&self.annotate_ctx, blanket.def, &fill, Unsettled::MayHold)
                    .is_none()
            })
            .filter_map(|(blanket, sig)| Some((self.blanket_static(blanket)?, sig)))
            .collect()
    }

    /// `None` where the impl names a trait that does not resolve.
    fn blanket_static(&self, blanket: &BlanketImpl) -> Option<BlanketStatic> {
        // The trait comes off the impl's own header, so the blanket index's
        // bare-name key never reaches a mangled name.
        let header = &self.tysys.trait_env.impl_headers[&blanket.def];
        Some(BlanketStatic {
            trait_name: self
                .tysys
                .trait_env
                .fq_trait_of_impl(header, &self.tysys.resolutions)?,
            param: blanket.param.clone(),
            binder: blanket.receiver_binder(self.tysys.resolutions.defs()),
            module: blanket.module.clone(),
            def: blanket.def,
        })
    }

    /// The value blanket impl `blanket` the resolution picked. Its bounds held
    /// at the link that owns the call, which need not be the receiver's head:
    /// a newtype may withhold a trait its base derives.
    fn picked_blanket_static(&self, blanket: DefId) -> BlanketStatic {
        self.blanket_static(self.picked_blanket(blanket))
            .expect("the resolution picks a blanket whose trait resolves")
    }

    fn picked_blanket(&self, blanket: DefId) -> &BlanketImpl {
        self.tysys
            .trait_env
            .blanket_of_block(blanket)
            .expect("the resolution picks a blanket the index holds")
    }

    fn picked_blanket_sig(&self, blanket: DefId, method: &str) -> MethodSig {
        self.tysys
            .blanket_static_sig(blanket, method)
            .expect("a blanket is a candidate only where it supplies the static")
    }

    /// The value parameters and the result of the blanket's static `method`
    /// with the block's parameters as `block_slots` settles them: the template
    /// is written against the receiver param, so `-> Self` / `-> T` lands on
    /// the receiver and the call site reads the types the instantiation will
    /// take.
    fn blanket_static_in(
        &mut self,
        blanket: DefId,
        method: &str,
        block_slots: &TypeArgMap,
    ) -> (Vec<TypeId>, TypeId) {
        let sig = self.picked_blanket_sig(blanket, method);
        let template_params = sig.value_param_types();
        let template_return = sig.decl.return_type.unwrap_or(TypeTable::UNIT);
        let param_types = template_params
            .iter()
            .map(|&pt| self.substitute_map_in_frame(block_slots, pt))
            .collect();
        (
            param_types,
            self.substitute_map_in_frame(block_slots, template_return),
        )
    }

    /// Whether `slot` is a parameter of `blanket` only its trait's arguments
    /// set (`A` in `impl<A, T: Marked> Put<A> for T`) that `settled` leaves
    /// for the call to answer.
    fn is_open_trait_arg_slot(&self, blanket: DefId, slot: TypeId, settled: &TypeArgMap) -> bool {
        let table = self.tysys.type_table.borrow();
        table.type_param_id(slot).is_some_and(|param| {
            table.impl_trait_arg_slots(blanket).contains(&param) && !settled.contains_key(&param)
        })
    }

    /// The blanket's block parameters at `receiver_type_id`, reached at
    /// `trait_args`: its own is the receiver, which settles others through its
    /// bounds (`A` in `impl<A, T: Holder<Item = A>> Trait<A> for T`), and the
    /// trait arguments settle the ones only they name.
    fn blanket_block_slots(
        &self,
        blanket: DefId,
        receiver_type_id: TypeId,
        trait_args: &[TypeId],
    ) -> TypeArgMap {
        blanket_settled_slots(
            self.picked_blanket(blanket),
            receiver_type_id,
            trait_args,
            &mut self.tysys.type_table.borrow_mut(),
        )
    }

    /// What `receiver_type_id` alone settles the blanket's header to.
    fn blanket_fill(&self, blanket: DefId, receiver_type_id: TypeId) -> HeaderFill {
        let slots = self.blanket_block_slots(blanket, receiver_type_id, &[]);
        self.tysys
            .header_fill(blanket, ImplAsk::receiver(receiver_type_id), slots)
    }

    /// The blanket's block parameters `receiver_type_id` settles: by itself,
    /// or by the one impl it has of a bound reading them (`A` in
    /// `impl<A, T: Src<A>> Tag<A> for T`, where it is a `Src` once).
    fn slots_settled_by_receiver(
        &mut self,
        blanket: DefId,
        receiver_type_id: TypeId,
    ) -> TypeArgMap {
        let settled = self.blanket_fill(blanket, receiver_type_id);
        let open = self.mint_trait_arg_slots(blanket, settled.slots());
        let mut slots = settled.slots().clone();
        self.settle_open_slots_by_sole_impl(blanket, &settled, &open);
        for (slot, var) in open {
            let answer = self.apply_infer_holes(var);
            if !self.tysys.type_table.borrow().is_infer_var(answer) {
                slots.insert(slot, answer);
            }
        }
        slots
    }

    /// The blanket's block parameters `receiver_type_id` and the `trait_args` a
    /// spelling writes settle. One a `_` among them stands for is left to the
    /// call, as the spelling that names no trait leaves them all.
    fn blanket_slots_at(
        &mut self,
        blanket: DefId,
        receiver_type_id: TypeId,
        trait_args: &[TypeId],
    ) -> TypeArgMap {
        let mut settled = self.blanket_block_slots(blanket, receiver_type_id, trait_args);
        {
            let table = self.tysys.type_table.borrow();
            let set_by_trait_args = table.impl_trait_arg_slots(blanket);
            settled.retain(|slot, &mut answer| {
                !set_by_trait_args.contains(slot) || !table.contains_infer_var(answer)
            });
        }
        for (slot, answer) in self.slots_settled_by_receiver(blanket, receiver_type_id) {
            settled.entry(slot).or_insert(answer);
        }
        settled
    }

    /// What writing `trait_args` on the trait of `blanket`, reached at
    /// `receiver_type_id`, settles of [`Self::picked_blanket_signature`]: each
    /// type of its frame with the written one standing for it.
    fn blanket_settled_by_spelling(
        &mut self,
        blanket: DefId,
        receiver_type_id: TypeId,
        trait_args: &[TypeId],
    ) -> Vec<(TypeId, TypeId)> {
        if trait_args.is_empty() {
            return Vec::new();
        }
        let settled = self.blanket_slots_at(blanket, receiver_type_id, trait_args);
        let declared = self
            .tysys
            .type_table
            .borrow()
            .impl_trait_args(blanket)
            .to_vec();
        declared
            .into_iter()
            .map(|arg| self.substitute_map_in_frame(&settled, arg))
            .zip(trait_args.iter().copied())
            .collect()
    }

    /// Resolve a `static` trait method reached through a value blanket impl
    /// (`impl<T: Bound> Trait for T`). The blanket has no per-type home, so its
    /// statics are indexed under the receiver param name (`T`) and the concrete
    /// receiver's bucket never sees them. Dispatch to the template of
    /// `blanket`, the one the resolution picked, the way an instance method
    /// reached through the same impl already does. `method_id` is the segment
    /// spelling the method, where the source writes one.
    pub(super) fn resolve_blanket_static_method(
        &mut self,
        receiver_type_id: TypeId,
        method: &str,
        blanket: DefId,
        call_id: AstId,
        method_id: Option<AstId>,
        method_type_args: &[TypeId],
        given: Option<GivenSlots<'_>>,
        required_args: &[TypeId],
        raw_args: &[Expr],
        args: &[TypeId],
        arg_sites: &[ArgSite],
        expected_type: Option<TypeId>,
        span: Span,
    ) -> Option<TypeId> {
        let BlanketStatic {
            trait_name,
            param: blanket_param,
            binder,
            module: blanket_module,
            def: blanket_def,
        } = self.picked_blanket_static(blanket);

        let template_name = MethodName::format_local(&binder, Some(&trait_name), method);
        let sig = self.picked_blanket_sig(blanket_def, method);
        let method_def = sig.def;
        if let Some(use_id) = method_id {
            let node = self.tysys.resolutions.defs().ast_id(method_def);
            self.record_reference_to_def(use_id, node);
        }
        if self.report_unavailable(method_def, span) {
            return Some(TypeTable::ERROR);
        }
        self.require_selected_impl_bounds(blanket_def, receiver_type_id, span);
        // Its defaults come from the template's own signature: no receiver-keyed
        // lookup reaches a blanket, so the call site brings none.
        let static_method_defaults = Param::named_defaults(&sig.params);
        let defaults_module = sig.defaults_module.clone();
        // The method's own slots are solved as an instance call's are: from
        // the turbofish, the arguments, and the type expected of the call.
        let own_params = sig.own_params.clone();
        let slots = sig.own_type_param_ids();
        if sig.decl.return_type == Some(TypeTable::UNKNOWN) {
            return None;
        }
        let blanket_slot = self.tysys.blanket_param_slot(blanket_def, &blanket_param);
        let trait_decl = trait_name.canonical();
        let self_binding = SelfBinding::of_static(receiver_type_id, trait_decl);
        // A bound on the block's own parameters may name the blanket's, which
        // the receiver settles.
        let receiver_arg = settled_args(&slot_type_bindings(
            &self.tysys.type_table,
            &[blanket_slot],
            &[receiver_type_id],
        ));
        let qualified = format!(
            "{}::{method}",
            self.tysys.type_table.borrow().name(receiver_type_id)
        );
        let sets_params = self
            .tysys
            .type_table
            .borrow()
            .impl_trait_sets_params(blanket_def);
        let trait_args = if sets_params {
            let mut answered = self.blanket_slots_at(blanket_def, receiver_type_id, required_args);
            if let Some(given) = given {
                for (&slot, &var) in given.slots.iter().zip(&given.inst.vars) {
                    if self.is_open_trait_arg_slot(blanket_def, slot, &answered) {
                        let param = self.tysys.type_table.borrow().type_param_id(slot);
                        answered.insert(
                            param.expect("an open slot is a parameter"),
                            self.apply_infer_holes(var),
                        );
                    }
                }
            }
            // One the call typed its arguments without is solved from them
            // now, as the method's own slots are below.
            let owners = self.slot_decls(&sig);
            let (open_slots, open_params): (Vec<TypeId>, Vec<ast::GenericParam>) =
                sig.decl.type_params[..sig.declaring_split()]
                    .iter()
                    .map(|(_, slot)| *slot)
                    .zip(owners)
                    .filter(|(slot, _)| self.is_open_trait_arg_slot(blanket_def, *slot, &answered))
                    .unzip();
            if !open_slots.is_empty() {
                let (param_types, return_type) =
                    self.blanket_static_in(blanket_def, method, &answered);
                let (_, solved) = self.bind_static_type_args(
                    Vec::new(),
                    InstanceKind::Static {
                        declaring: open_slots.len(),
                    },
                    &qualified,
                    None,
                    MethodInferenceInput {
                        slots: &open_slots,
                        own_params: &open_params,
                        param_types: &param_types,
                        args,
                        raw_args,
                        decl_return_type: return_type,
                        expected_return_type: expected_type,
                        self_binding,
                        declaring_module: Some(blanket_module.clone()),
                        impl_args: &receiver_arg,
                        inst: None,
                        span,
                    },
                );
                answered.extend(solved);
            }
            let written = self
                .tysys
                .type_table
                .borrow()
                .impl_trait_args(blanket_def)
                .to_vec();
            written
                .iter()
                .map(|&arg| self.substitute_map_in_frame(&answered, arg))
                .collect()
        } else {
            Vec::new()
        };
        let from_receiver = self.blanket_fill(blanket_def, receiver_type_id);
        let fill = from_receiver.with_slots(self.blanket_block_slots(
            blanket_def,
            receiver_type_id,
            &trait_args,
        ));
        if sets_params {
            let from_trait_args: TypeArgMap = (fill.slots())
                .iter()
                .filter(|(slot, _)| !from_receiver.slots().contains_key(*slot))
                .map(|(&slot, &arg)| (slot, arg))
                .collect();
            self.owe_trait_arg_bounds(blanket_def, &from_receiver, &from_trait_args, span);
        }
        let (param_types, return_type) = self.blanket_static_in(blanket_def, method, fill.slots());
        // The template is written against the blanket parameter, which the
        // monomorphizer binds to the receiver. A default and a bound of the
        // method read the block's parameters as the call solved them.
        let frame =
            SettledFrame::of_block(&mut self.tysys.type_table.borrow_mut(), blanket_def, &fill);
        let impl_args = self.tysys.frame_args(trait_decl, &frame);

        let mut written = method_type_args.to_vec();
        if self.group_variadic_type_args_of(method, &own_params, &mut written, span) {
            return Some(TypeTable::ERROR);
        }
        let (method_type_args, subst) = self.bind_static_type_args(
            written,
            InstanceKind::Method,
            &qualified,
            Some(&sig.trait_frame),
            MethodInferenceInput {
                slots: &slots,
                own_params: &own_params,
                param_types: &param_types,
                args,
                raw_args,
                decl_return_type: return_type,
                expected_return_type: expected_type,
                self_binding,
                declaring_module: Some(blanket_module.clone()),
                impl_args: &impl_args,
                inst: None,
                span,
            },
        );
        // The variables the call typed its arguments by are answered by this
        // solve: left open, a slot only its default settles is reported.
        if let Some(given) = given {
            let solved: Vec<TypeId> = given
                .slots
                .iter()
                .zip(&given.inst.vars)
                .map(|(&slot, &var)| {
                    if let Some(&answer) = slots
                        .iter()
                        .zip(&method_type_args)
                        .find_map(|(&own, answer)| (own == slot).then_some(answer))
                    {
                        return answer;
                    }
                    let at_receiver = self.substitute_map_in_frame(fill.slots(), slot);
                    if at_receiver == slot {
                        var
                    } else {
                        at_receiver
                    }
                })
                .collect();
            self.record_instantiation(given.inst, &solved);
        }
        let param_types: Vec<TypeId> = param_types
            .iter()
            .map(|&t| self.substitute_map_in_frame(&subst, t))
            .collect();
        let return_type = self.substitute_map_in_frame(&subst, return_type);

        // The arguments were resolved before the blanket was found, so a
        // literal among them takes its parameter's type only now.
        let mut args = args.to_vec();
        self.recoerce_literal_args(raw_args, &mut args, &param_types);
        let args = &args[..];
        // Unchecked, a mis-arity or mis-typed call reaches codegen and surfaces
        // as a Wasm validation failure.
        if !self.check_static_call_args(
            &param_types,
            args,
            arg_sites,
            &static_method_defaults,
            span,
        ) {
            return Some(TypeTable::ERROR);
        }

        let receiver_arg_name = self
            .tysys
            .type_table
            .borrow()
            .fq_type_name(receiver_type_id);
        let method_type_arg_names: Vec<FqTypeName> = method_type_args
            .iter()
            .map(|t| self.tysys.type_table.borrow().fq_type_name(*t))
            .collect();
        let mut method_info = LocalMethodName::new(
            self.tysys.fq_receiver_head(receiver_type_id),
            Some(trait_name),
            method.to_string(),
        )
        .with_type_args(&[receiver_arg_name], &method_type_arg_names);
        let trait_args = self.apply_infer_holes_each(&trait_args);
        // The receiver, then whatever its bounds project and the trait
        // arguments set: what an instance call through the same impl keys on.
        let impl_type_args = if sets_params {
            blanket_impl_args(
                &self.tysys.trait_env,
                self.picked_blanket(blanket_def),
                receiver_type_id,
                &trait_args,
                &mut self.tysys.type_table.borrow_mut(),
            )
            .unwrap_or_else(|| vec![receiver_type_id])
        } else {
            vec![receiver_type_id]
        };
        method_info.trait_type_args.clone_from(&trait_args);

        let func_ref = FunctionRef {
            module_source: blanket_module,
            name: method_info.to_mangled_name(),
            template: self.tysys.trait_env.method_template(blanket_def, method),
            monomorph_info: Some(MonomorphInfo {
                generic_name: template_name,
                impl_type_args,
                method_type_args: method_type_args.clone(),
                is_blanket: true,
            }),
            method_info: Some(method_info),
        };
        self.record_default_walk(
            DefaultsAt { id: call_id, span },
            args,
            &param_types,
            &static_method_defaults,
            defaults_module,
            DefaultCallee::Method {
                receiver: self_binding,
                frame,
                own: OwnSlots {
                    params: &own_params,
                    ids: &slots,
                    known: method_type_args.clone(),
                },
            },
        );
        self.sem.types.static_method_dispatch.insert(
            call_id,
            StaticMethodDispatch {
                method_def: Some(method_def),
                function_ref: func_ref,
                param_is_mut: Vec::new(),
                type_args: method_type_args,
                param_defaults: static_method_defaults,
                param_types,
                self_in_args: false,
            },
        );

        // A `_` among the trait's arguments is answered by the checks above.
        Some(self.apply_infer_holes(return_type))
    }

    /// The signature of the static the resolution hands a value blanket, read
    /// at `receiver`: the blanket's own parameter is the receiver, which leaves
    /// the method's slots for the call site to instantiate.
    pub(super) fn blanket_static_signature(
        &mut self,
        receiver: &ReceiverId,
        method_name: &str,
    ) -> Option<CalleeSignature> {
        let Some(receiver_type) = receiver.ty() else {
            return self.unapplied_blanket_static_signature(receiver, method_name);
        };
        let blanket = self
            .resolve_static_callee(StaticQuery::of(receiver, method_name))
            .blanket()?;
        Some(self.picked_blanket_signature(blanket, method_name, receiver_type, &[]))
    }

    /// [`Self::blanket_static_signature`] of the blanket the resolution picked,
    /// reached at the `trait_args` a spelling writes.
    pub(super) fn picked_blanket_signature(
        &mut self,
        blanket: DefId,
        method_name: &str,
        receiver_type: TypeId,
        trait_args: &[TypeId],
    ) -> CalleeSignature {
        // A block parameter only the trait's arguments set, which the
        // receiver leaves open, is the call's to settle beside the method's
        // own: `A` in `impl<A, T: Marked> Put<A> for T`.
        let settled = self.blanket_slots_at(blanket, receiver_type, trait_args);
        let (param_types, return_type) = self.blanket_static_in(blanket, method_name, &settled);
        let sig = self.picked_blanket_sig(blanket, method_name);
        let split = sig.declaring_split();
        let owners = self.slot_decls(&sig);
        assert_eq!(
            owners.len(),
            sig.decl.type_params.len(),
            "a signature's slots and their declarations are parallel"
        );
        let open: Vec<bool> = sig
            .decl
            .type_params
            .iter()
            .enumerate()
            .map(|(index, (_, slot))| {
                index >= split || self.is_open_trait_arg_slot(blanket, *slot, &settled)
            })
            .collect();
        let kept = |index: &usize| open[*index];
        CalleeSignature {
            param_types,
            slots: (0..open.len())
                .filter(kept)
                .map(|index| sig.decl.type_params[index].1)
                .collect(),
            declaring_slot_count: (0..split).filter(kept).count(),
            return_type: Some(return_type),
            slot_decls: (0..open.len())
                .filter(kept)
                .map(|index| owners[index].clone())
                .collect(),
            trait_frame: (sig.trait_frame.iter())
                .map(|(&param, &arg)| (param, self.substitute_map_in_frame(&settled, arg)))
                .collect(),
            settled: self.blanket_settled_by_spelling(blanket, receiver_type, trait_args),
        }
    }

    /// The signature of a blanket's static called on a generic type spelled
    /// without its arguments (`Bx::collect(bx, [1, 2])`): the block's
    /// parameters are slots the arguments settle, so one of them names the
    /// instance while the rest take their parameters' types. Only where
    /// nothing the receiver declares answers the name and a single value
    /// blanket does whose bounds some instance may meet.
    fn unapplied_blanket_static_signature(
        &mut self,
        receiver: &ReceiverId,
        method_name: &str,
    ) -> Option<CalleeSignature> {
        self.receiver_generic_arity(receiver)?;
        if self.declares_case_named(receiver.key(), method_name)
            || !matches!(
                self.resolve_static_callee(StaticQuery::of(receiver, method_name)),
                StaticLookup::NotStatic
            )
        {
            return None;
        }
        let some_instance = self
            .spelled_at_vars(receiver)
            .expect("an unapplied generic is a declaration");
        let admitting = self.applicable_blanket_statics(some_instance, method_name);
        let [(_, sig)] = &admitting[..] else {
            return None;
        };
        Some(CalleeSignature::of_method(sig, self.slot_decls(sig)))
    }

    /// Each value blanket supplying a static `method_name`, with its signature.
    pub(super) fn value_blanket_statics<'e>(
        &self,
        trait_env: &'e TraitEnv,
        method_name: &str,
    ) -> Vec<(&'e BlanketImpl, MethodSig)> {
        trait_env
            .blanket_impls
            .values()
            .flatten()
            .filter(|blanket| blanket.receiver == BlanketReceiver::Value)
            .filter_map(|blanket| {
                Some((
                    blanket,
                    self.tysys.blanket_static_sig(blanket.def, method_name)?,
                ))
            })
            .collect()
    }

    pub(super) fn resolve_named_type_blanket_static(
        &mut self,
        receiver: &ReceiverId,
        method: &str,
        call_id: AstId,
        method_id: Option<AstId>,
        method_type_args: &[TypeId],
        given: Option<GivenSlots<'_>>,
        args: &[TypeId],
        raw_args: &[Expr],
        expected_type: Option<TypeId>,
        span: Span,
    ) -> Option<TypeId> {
        // A generic type spelled without its arguments names no instance, so
        // the call's context settles one before the rules are asked. One it
        // leaves open is asked at a variable for each argument, as a `_`
        // written for it is.
        let instance = match self.receiver_generic_arity(receiver) {
            Some(_) => self.unapplied_static_instance(receiver, method, args, expected_type),
            None => UnappliedStatic::AsSpelled,
        };
        let at_instance;
        let receiver = match instance {
            UnappliedStatic::Settled(instance) => {
                at_instance = receiver.at_type(Some(instance));
                &at_instance
            }
            UnappliedStatic::Open => {
                let at_vars = self.spelled_at_vars(&receiver.at_type(None));
                at_instance = receiver.at_type(at_vars);
                &at_instance
            }
            UnappliedStatic::AsSpelled => receiver,
        };
        let receiver_ty = receiver
            .ty()
            .expect("a blanket static is asked at the type the call resolved");
        // The rules first, since a blanket is a candidate among the rest: two
        // traits blanketing one receiver supply the name and separate nothing,
        // which is the ambiguity every other spelling of that shape reports.
        let ranked = self.resolve_static_callee(StaticQuery {
            arg_types: Some(args),
            expected_return: expected_type,
            ..StaticQuery::of(receiver, method)
        });
        // Impls of one trait no argument separates may be told apart by the
        // instance the call settles, which the static call's own resolution
        // waits for, and reports where it cannot.
        if matches!(instance, UnappliedStatic::Open)
            && matches!(ranked, StaticLookup::Overloaded { .. })
        {
            return None;
        }
        if self.report_unresolved_static(&ranked, method, args, span) {
            return Some(TypeTable::ERROR);
        }
        let blanket = ranked.blanket()?;
        if matches!(instance, UnappliedStatic::Open) {
            let head = receiver.spelled(self.tysys.resolutions.defs()).to_string();
            self.blame_omitted_args(receiver_ty, [&head, method], span);
        }
        // Built here rather than on the caller's hot path: only a call that
        // actually reaches a blanket static needs the per-argument sites.
        let arg_sites = self.arg_sites_of(call_id, raw_args, args.len(), span);
        self.resolve_blanket_static_method(
            receiver_ty,
            method,
            blanket,
            call_id,
            method_id,
            method_type_args,
            given,
            &[],
            raw_args,
            args,
            &arg_sites,
            expected_type,
            span,
        )
    }

    /// `receiver::suffix` answered by a value blanket's static, indexed under
    /// the blanket's receiver param, or the diagnostic for a name reaching no
    /// function. `receiver` carries the type the call resolved it to.
    pub(super) fn blanket_static_or_unknown(
        &mut self,
        receiver: &ReceiverId,
        suffix: &str,
        ident: &ast::IdentExpr,
        call: &ast::CallExpr,
        given: Option<GivenSlots<'_>>,
        args: &[TypeId],
        expected_type: Option<TypeId>,
    ) -> TypeId {
        let method_id = ident.segments.last().map(|seg| seg.id);
        let method_type_args = self.resolve_turbofish_args(&call.type_args);
        if let Some(return_type) = self.resolve_named_type_blanket_static(
            receiver,
            suffix,
            call.id,
            method_id,
            &method_type_args,
            given,
            args,
            &call.args,
            expected_type,
            call.span,
        ) {
            return return_type;
        }
        let prefix = receiver.spelled(self.tysys.resolutions.defs());
        let _ = self.emit(TypeError::UnknownFunction {
            name: format!("{prefix}::{suffix}"),
            span: call.span,
        });
        TypeTable::ERROR
    }
}

impl TypeSystem {
    /// The static `method` value blanket `blanket` supplies: the one it writes,
    /// or the trait default it inherits.
    fn blanket_static_sig(&self, blanket: DefId, method: &str) -> Option<MethodSig> {
        let sig = if let Some(written) = self.declared_method(blanket, method) {
            self.signatures
                .method_sig(written)
                .expect("the decl pass records every impl-declared method's signature")
                .clone()
        } else {
            self.inherited_default_sig(blanket, method)?
        };
        (sig.self_kind == ast::SelfKind::None).then_some(sig)
    }

    /// The type parameter the blanket impl `blanket` targets, `T` in
    /// `impl<A, T: Holder<Item = A>> Trait for T`: its declared slot, which
    /// need not be the first.
    pub(super) fn blanket_param_slot(&self, blanket: DefId, blanket_param: &str) -> TypeId {
        let table = self.type_table.borrow();
        let slot = table.impl_target_whole(blanket);
        assert!(
            matches!(table.get(slot), ResolvedType::TypeParam { id }
                if id.owner == blanket && table.param_name(*id) == blanket_param),
            "a blanket impl targets its own parameter"
        );
        slot
    }
}
