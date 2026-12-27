//! The instance a call reaches: the one answer collection queues and the call
//! rewrite looks up, keyed by the template the call recorded.

use crate::elaborator::trait_env::{BlanketImpl, BlanketParamSource, BlanketReceiver};
use crate::name::{FqTypeName, LocalMethodName, mangle_effect_args};
use crate::tir::{
    CallArg, EffectRef, FunctionRef, InstantiationKey, MonomorphInfo, ResolvedType, RowVar,
    TemplateId, TirExpr, TirExprKind, TirFunction, TypeArgMap, TypeId, canonicalize_row,
    impl_args_in_slot_order, impl_slot_end,
};
use crate::type_table::TypeTable;

use crate::synthesis::template::blanket_impl_args;

use super::func_inst::instance_substitution;
use super::state::Monomorphizer;
use super::{Templates, generic_function_name};

/// What a call site says about the instance it reaches.
struct CallSite<'a> {
    template: &'a TemplateId,
    monomorph: Option<&'a MonomorphInfo>,
    type_args: &'a [TypeId],
    /// The arguments of the trait a method call dispatches through.
    trait_args: &'a [TypeId],
    receiver: Option<TypeId>,
    args: &'a [CallArg],
}

impl<'a> CallSite<'a> {
    fn of(expr: &'a TirExpr) -> Option<Self> {
        match &expr.kind {
            TirExprKind::Call {
                func,
                type_args,
                args,
            } => {
                let FunctionRef {
                    template: Some(template),
                    monomorph_info,
                    method_info,
                    ..
                } = &**func
                else {
                    return None;
                };
                let (receiver, args) = args.split();
                let receiver = receiver.map(|r| r.expr.type_id);
                Some(Self {
                    template,
                    monomorph: monomorph_info.as_ref(),
                    type_args,
                    trait_args: method_info
                        .as_ref()
                        .map_or(&[], |info| info.trait_type_args.as_slice()),
                    receiver,
                    args,
                })
            }
            TirExprKind::FuncRef {
                template: Some(template),
                type_args,
                ..
            } => Some(Self {
                template,
                monomorph: None,
                type_args,
                trait_args: &[],
                receiver: None,
                args: &[],
            }),
            _ => None,
        }
    }
}

impl Monomorphizer {
    /// The instance the call or function reference `expr` reaches; `None` where
    /// its callee is emitted as written or its arguments leave the template open.
    pub(super) fn call_instance(
        &self,
        expr: &TirExpr,
        templates: &Templates,
        type_table: &mut TypeTable,
    ) -> Option<InstantiationKey> {
        let site = CallSite::of(expr)?;
        let template = templates.get(site.template)?.borrow();
        if site.receiver.is_some_and(|r| {
            type_table.receiver_head_awaits_substitution(type_table.peel_spelled_refs(r))
        }) {
            return None;
        }
        let impl_type_args =
            if template.impl_type_params.is_empty() && template.impl_effect_params.is_empty() {
                Vec::new()
            } else {
                let args = self.impl_args_at(&template, site.template, &site, type_table)?;
                // A written target takes one argument per position, and the slots
                // past them (nested in an argument, projected by a bound) are read
                // out of those; any other target takes one per scalar parameter.
                let positions = template
                    .impl_origin
                    .map_or(0, |block| type_table.impl_target_args(block).len());
                let required = if positions > 0 {
                    positions
                } else {
                    template
                        .impl_type_params
                        .iter()
                        .filter(|param| !param.is_pack)
                        .count()
                };
                if args.len() < required {
                    return None;
                }
                args
            };
        let method_type_args = method_args_at(&template, &site, type_table)?;
        let effect_args = effect_args_at(&template, expr, &site, type_table);
        Some(InstantiationKey {
            def: None,
            name: generic_function_name(
                template.is_method(),
                &template.module_source,
                &template.name,
            ),
            module_source: template.module_source.clone(),
            impl_type_args,
            method_type_args,
            effect_args,
            method_info: template.method_info.clone(),
            template: Some(site.template.clone()),
        })
    }

    /// The mangled name of the instance `key`, which [`Self::call_instance`]
    /// answered, names.
    pub(super) fn instance_name(
        &self,
        key: &InstantiationKey,
        templates: &Templates,
        type_table: &mut TypeTable,
    ) -> String {
        let template = key
            .template
            .as_ref()
            .and_then(|id| templates.get(id))
            .expect("an instance names a registered template")
            .borrow();
        let substitution = instance_substitution(&template, key, type_table)
            .expect("an instance binds each of its impl's parameters");
        match method_at_instance(&template, key, &substitution, type_table) {
            Some(method) => mangle_effect_args(method.to_mangled_name(), &key.effect_args),
            None => self.function_instantiation_name(key, type_table),
        }
    }

    /// The impl arguments `template` instantiates under at `site`, in the form
    /// its kind keys on: a blanket's own, a tuple's elements, else the head's.
    fn impl_args_at(
        &self,
        template: &TirFunction,
        id: &TemplateId,
        site: &CallSite<'_>,
        type_table: &mut TypeTable,
    ) -> Option<Vec<TypeId>> {
        let recorded = site
            .monomorph
            .map(|m| m.impl_type_args.as_slice())
            .filter(|args| !args.is_empty());
        let blanket = id
            .block()
            .and_then(|block| self.functions.trait_env.blanket_of_block(block).cloned());
        if let Some(blanket) = blanket {
            return self.blanket_args_at(&blanket, site, recorded, type_table);
        }
        if keyed_by_elements(template, type_table) {
            return site
                .receiver
                .and_then(|receiver| {
                    // A newtype over a tuple dispatches to the tuple's impl.
                    type_table.tuple_representation(type_table.peel_spelled_refs(receiver))
                })
                // An empty tuple records no elements.
                .or_else(|| site.monomorph.map(|m| m.impl_type_args.clone()));
        }
        let Some(receiver) = site.receiver else {
            return recorded.map(<[TypeId]>::to_vec);
        };
        let info = template.method_info.as_ref()?;
        let function_position = info
            .receiver()
            .is_function()
            .then(|| type_table.function_position(receiver))
            .flatten();
        let args = match function_position {
            Some(function) => Some(vec![function]),
            None => self.receiver_args_for_method(
                receiver,
                type_table,
                &info.method_name,
                info.trait_name.as_ref(),
            ),
        };
        // A block whose trait reference sets a slot is keyed by every slot
        // (`instantiate_function`), each as the solver binds it from the
        // receiver: a closure bound places one (`U` in `impl<F: fn(U), U>
        // Tr<U> for W<F>`) that no position holds.
        if let Some(block) = template.impl_origin
            && type_table.impl_trait_sets_params(block)
            && let Some(positions) = &args
        {
            let filled = type_table
                .solver()
                .impl_slots(type_table, None, block, positions);
            let end = impl_slot_end(&template.impl_type_params);
            if let Some(every) = impl_args_in_slot_order(block, end, &filled, &[]) {
                return Some(every);
            }
        }
        // A slot only the trait reference binds shows in no receiver argument,
        // so the call recorded every slot.
        match recorded {
            Some(recorded)
                if open_slots(template, args.as_deref().unwrap_or_default(), type_table)
                    .is_some() =>
            {
                Some(recorded.to_vec())
            }
            _ => args,
        }
    }

    /// A blanket's impl arguments: the receiver it serves, or the pointee a
    /// call through a blanket over a reference records, then what its bounds
    /// project off it and the call's trait arguments settle. A written
    /// receiver beats a recorded outer newtype link.
    fn blanket_args_at(
        &self,
        blanket: &BlanketImpl,
        site: &CallSite<'_>,
        recorded: Option<&[TypeId]>,
        type_table: &mut TypeTable,
    ) -> Option<Vec<TypeId>> {
        match blanket.receiver {
            BlanketReceiver::Ref { .. } => {
                let pointee = match recorded {
                    Some(&[pointee]) => pointee,
                    // A slot only the trait arguments set (`R` in
                    // `impl<T: Add<R>, R> Add<&R> for &T`) shows in no
                    // receiver, so the call recorded every slot.
                    Some(recorded)
                        if type_table.impl_trait_sets_params(blanket.def)
                            && recorded.len()
                                == self
                                    .functions
                                    .trait_env
                                    .blanket_param_sources(blanket)
                                    .len() =>
                    {
                        return Some(recorded.to_vec());
                    }
                    Some(recorded) => {
                        unreachable!("a `&T` blanket call records its pointee, not {recorded:?}")
                    }
                    None => match type_table.get(site.receiver?) {
                        ResolvedType::Ref(inner) | ResolvedType::MutRef(inner) => *inner,
                        _ => return None,
                    },
                };
                let trait_env = &self.functions.trait_env;
                blanket_impl_args(trait_env, blanket, pointee, site.trait_args, type_table)
            }
            BlanketReceiver::Value => {
                let sources = self.functions.trait_env.blanket_param_sources(blanket);
                let slot = sources
                    .iter()
                    .position(|source| matches!(source, BlanketParamSource::Receiver))
                    .expect("a value blanket's receiver is one of its type parameters");
                let from_record = recorded.and_then(|args| match args {
                    [only] => Some(*only),
                    _ => args.get(slot).copied(),
                });
                let subject = match (from_record, site.receiver) {
                    (Some(recorded), Some(receiver))
                        if is_newtype_link_above(
                            recorded,
                            type_table.peel_spelled_refs(receiver),
                            type_table,
                        ) =>
                    {
                        type_table.peel_spelled_refs(receiver)
                    }
                    (Some(recorded), _) => recorded,
                    (None, Some(receiver)) => type_table.peel_spelled_refs(receiver),
                    (None, None) => return None,
                };
                let trait_env = &self.functions.trait_env;
                blanket_impl_args(trait_env, blanket, subject, &[], type_table)
                    .or_else(|| recorded.map(<[TypeId]>::to_vec))
            }
        }
    }
}

/// The method `template` is, named at the instance `key` makes of it under
/// `substitution`: what the instance is defined as, and what its calls name.
/// The trait is named at the instance too (`W<T>^Mk<T>` at `T = i32` names
/// `Mk<i32>`). `None` for a free function.
pub(super) fn method_at_instance(
    template: &TirFunction,
    key: &InstantiationKey,
    substitution: &TypeArgMap,
    type_table: &mut TypeTable,
) -> Option<LocalMethodName> {
    let info = template.method_info.as_ref()?;
    let names = |args: &[TypeId], type_table: &TypeTable| -> Vec<FqTypeName> {
        args.iter().map(|&t| type_table.fq_type_name(t)).collect()
    };
    let method_type_args = names(&key.method_type_args, type_table);
    // No position of the target's own names a slot where the target is a
    // parameter, or where the trait reference sets one: the instance goes by
    // the type its target stands for.
    let whole_target = template.impl_origin.and_then(|block| {
        let target = type_table.impl_target_whole(block);
        (type_table.impl_trait_sets_params(block)
            || matches!(type_table.get(target), ResolvedType::TypeParam { .. }))
        .then_some(target)
    });
    let info = match whole_target {
        Some(target) => {
            let receiver = type_table.substitute_type_params(target, substitution);
            LocalMethodName {
                method_type_args,
                ..info.at_owner(&type_table.fq_type_name(receiver))
            }
        }
        // A block with no parameters names its target in full (`impl W<u8>`).
        None if key.impl_type_args.is_empty() => LocalMethodName {
            method_type_args,
            ..info.clone()
        },
        None => info.with_type_args(&names(&key.impl_type_args, type_table), &method_type_args),
    };
    let (Some(block), Some(_)) = (template.impl_origin, &info.trait_name) else {
        return Some(info);
    };
    let trait_args = type_table.impl_trait_args_at(block, &key.impl_type_args, substitution);
    Some(info.with_trait_type_args(&names(&trait_args, type_table)))
}

/// Whether an instance of `template` is keyed by the elements of the tuple its
/// block is written for. A block whose trait reference sets a slot is keyed by
/// every slot instead, as elements cannot tell its instances apart.
pub(super) fn keyed_by_elements(template: &TirFunction, type_table: &TypeTable) -> bool {
    template
        .method_info
        .as_ref()
        .is_some_and(|info| info.receiver().is_tuple())
        && !template
            .impl_origin
            .is_some_and(|block| type_table.impl_trait_sets_params(block))
}

/// The slots of `template`'s block `receiver_args` fill, where they leave one
/// open: one only its trait reference binds (`G` in `impl<G: Back> Shown<G>
/// for i32`), or every slot of a projection target (`impl<G: Back> Shown<G>
/// for G::T`). `None` where they fill every slot.
pub(super) fn open_slots(
    template: &TirFunction,
    receiver_args: &[TypeId],
    type_table: &mut TypeTable,
) -> Option<TypeArgMap> {
    let block = template.impl_origin?;
    // An instance's arguments are concrete: no frame's bounds are asked.
    let filled = type_table
        .solver()
        .impl_slots(type_table, None, block, receiver_args);
    template
        .impl_type_params
        .iter()
        .any(|param| !filled.contains_key(&param.id))
        .then_some(filled)
}

/// Whether `outer` is a newtype whose chain of bases passes `inner`.
fn is_newtype_link_above(outer: TypeId, inner: TypeId, type_table: &TypeTable) -> bool {
    let mut link = outer;
    while link != inner {
        let ResolvedType::Newtype { base_type, .. } = type_table.get(link) else {
            return false;
        };
        link = *base_type;
    }
    link != outer
}

/// The row each of `template`'s own effect parameters stands for at the call
/// or function reference `expr`: what the arguments' rows, or the reference's
/// type, meet them with. A parameter left in a row is one no frame binds,
/// which a call that determines nothing of a callee's `_` hands its caller: it
/// keys the instance as it is.
fn effect_args_at(
    template: &TirFunction,
    expr: &TirExpr,
    site: &CallSite<'_>,
    type_table: &mut TypeTable,
) -> Vec<Vec<EffectRef>> {
    if template.effect_params.is_empty() {
        return Vec::new();
    }
    let rows = if let TirExprKind::Call { .. } = &expr.kind {
        let receiver_slots = usize::from(site.receiver.is_some());
        let declared: Vec<TypeId> = template
            .params
            .iter()
            .skip(receiver_slots)
            .map(|param| param.type_id)
            .collect();
        let actual: Vec<TypeId> = site.args.iter().map(|arg| arg.expr.type_id).collect();
        type_table.call_effect_binding(&declared, &actual)
    } else {
        let params = template.params.iter().map(|param| param.type_id).collect();
        let declared =
            type_table.make_function(params, template.return_type, template.effects.clone());
        type_table.call_effect_binding(&[declared], &[expr.type_id])
    };
    template
        .effect_params
        .iter()
        .map(|param| {
            let mut row = rows
                .get(&RowVar::Param(param.binder))
                .cloned()
                .unwrap_or_default();
            canonicalize_row(&mut row);
            assert!(
                !row.iter().any(EffectRef::is_var),
                "the effect check's write-back leaves no row variable in the TIR"
            );
            row
        })
        .collect()
}

/// The method arguments `template` instantiates under at `site`: spelled, else
/// recorded, else shown by its arguments; `None` while one stays open.
fn method_args_at(
    template: &TirFunction,
    site: &CallSite<'_>,
    type_table: &mut TypeTable,
) -> Option<Vec<TypeId>> {
    if !template.has_real_type_params() {
        return Some(Vec::new());
    }
    if !site.type_args.is_empty() {
        return Some(site.type_args.to_vec());
    }
    if let Some(recorded) = site.monomorph.filter(|m| !m.method_type_args.is_empty()) {
        return Some(recorded.method_type_args.clone());
    }
    let receiver_slots = usize::from(site.receiver.is_some());
    let written: Vec<TypeId> = template
        .params
        .iter()
        .skip(receiver_slots)
        .map(|param| type_table.peel_spelled_refs(param.type_id))
        .collect();
    let concrete: Vec<TypeId> = site
        .args
        .iter()
        .map(|arg| type_table.peel_spelled_refs(arg.expr.type_id))
        .collect();
    let mut bound = TypeArgMap::default();
    type_table.bind_each_into(&written, &concrete, &mut bound);
    template
        .type_params
        .iter()
        .map(|param| bound.get(&param.id).copied())
        .collect()
}
