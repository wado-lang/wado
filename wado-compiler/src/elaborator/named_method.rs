//! What a method's name means on a receiver: the method, and the link of the
//! newtype chain it is found at.
//!
//! A call, the class of an argument that is a call, and a call selecting once
//! its receiver has settled all read [`Elaborator::named_method`].

use crate::ast::AstId;
use crate::compiler_host::CompilerHost;
use crate::defs::DefId;
use crate::module_source::ModuleSource;
use crate::name::{FqTraitName, FqTypeName};
use crate::tir::TypeId;
use crate::token::Span;
use crate::type_table::TypeTable;

use super::Elaborator;
use super::solver_bridge::Ordered;
use super::synth::ArgSource;
use super::types::{MethodInfo, RequiredTrait, TraitLookup, TypeError};

/// `receiver.method_name(…)`, as selection reads it.
#[derive(Clone, Copy)]
pub(super) struct MethodAsk<'a> {
    /// The receiver as written, references included.
    pub(super) receiver: TypeId,
    pub(super) method_name: &'a str,
    pub(super) span: Span,
    /// The call's node, where a default body's author may have selected
    /// through a bound ([`Elaborator::abstract_selection`]).
    pub(super) call: Option<AstId>,
    /// The trait a qualified call names, whose impls alone answer.
    pub(super) required_trait: Option<&'a RequiredTrait>,
}

/// What a [`MethodAsk`] names.
pub(super) struct NamedMethod {
    /// The trait a default body's author reached the call through.
    pub(super) declared_trait: Option<RequiredTrait>,
    pub(super) answer: MethodAnswer,
}

pub(super) enum MethodAnswer {
    Selected(Box<SelectedMethod>),
    Undecided(UndecidedMethod),
    Missing,
}

/// The method a call dispatches to.
pub(super) struct SelectedMethod {
    pub(super) info: MethodInfo,
    /// `None` for an inherent method, or one the compiler supplies.
    pub(super) trait_name: Option<FqTraitName>,
    pub(super) matched_impl_decl: Option<DefId>,
    pub(super) trait_impl_struct_name: Option<FqTypeName>,
    pub(super) trait_impl_module_source: Option<ModuleSource>,
    pub(super) blanket_binder: Option<FqTypeName>,
}

impl SelectedMethod {
    /// A method no trait impl was matched for.
    pub(super) fn unmatched(trait_name: Option<FqTraitName>, info: MethodInfo) -> Self {
        Self {
            info,
            trait_name,
            matched_impl_decl: None,
            trait_impl_struct_name: None,
            trait_impl_module_source: None,
            blanket_binder: None,
        }
    }

    /// The declaration a call of it is typed by: its trait, whichever impl
    /// answers, or the inherent method itself. `None` where none backs it.
    pub(super) fn declaration(&self) -> Option<DefId> {
        match &self.trait_name {
            Some(trait_name) => trait_name.canonical(),
            None => self.info.method_def,
        }
    }
}

/// A choice that waits on a variable.
pub(super) enum UndecidedMethod {
    /// [`TraitLookup::Undecided`] or [`TraitLookup::AwaitsClosureRow`].
    Impls(TraitLookup),
    /// The one method that may answer, whose inherent block applies at some
    /// instances of the receiver only. A parameter of the block that the
    /// receiver does not settle yet is a variable in its signature.
    Inherent(Box<MethodInfo>),
}

impl<H: CompilerHost> Elaborator<'_, H> {
    /// What `ask` names, `args` selecting among one trait's argument lists.
    ///
    /// An inherent method shadows the trait impls at its link of the newtype
    /// chain and every link past it.
    pub(super) fn named_method(
        &mut self,
        ask: MethodAsk<'_>,
        args: ArgSource<'_, '_>,
    ) -> NamedMethod {
        // A default body's author reached this call through a bound, which
        // names its trait as a qualified call names one.
        let selection = match (ask.required_trait, ask.call) {
            (None, Some(call)) => self.abstract_selection(call),
            (Some(_), _) | (None, None) => None,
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
        let answer = self.answering_method(
            MethodAsk {
                required_trait: ask.required_trait.or(declared_trait.as_ref()),
                ..ask
            },
            args,
        );
        NamedMethod {
            declared_trait,
            answer,
        }
    }

    /// [`Self::named_method`], once the trait the call names is known.
    fn answering_method(
        &mut self,
        ask: MethodAsk<'_>,
        mut args: ArgSource<'_, '_>,
    ) -> MethodAnswer {
        let MethodAsk {
            receiver,
            method_name,
            span,
            call,
            required_trait,
        } = ask;
        let base = self.tysys.get_base_type(receiver);
        if base == TypeTable::ERROR {
            return MethodAnswer::Missing;
        }
        let impl_args = self.tysys.impl_position_args(base);

        // A qualified call names a trait, which no inherent method answers for.
        let inherent = if required_trait.is_none() {
            self.lookup_method_info(receiver, method_name)
                .map(|info| (self.inherent_link(base, info.owner), info))
        } else {
            None
        };
        if let Some((link, info)) = inherent
            && !self.trait_answers_before(base, method_name, link)
        {
            if let Some(undecided) = self.undecided_inherent(base, method_name, &info) {
                return MethodAnswer::Undecided(undecided);
            }
            if let Some(block) = info.impl_block {
                self.require_selected_impl_bounds(block, base, span);
            }
            return MethodAnswer::Selected(Box::new(SelectedMethod::unmatched(None, info)));
        }

        let lookup = self.find_trait_method_for_type(
            &self.impl_target_of(base),
            method_name,
            impl_args.as_deref(),
            Some(base),
            span,
            required_trait,
            Some(args.reborrow()),
        );
        match lookup {
            TraitLookup::Found(found) => {
                let selected = self.adopt_trait_match(*found, base, required_trait);
                return MethodAnswer::Selected(Box::new(selected));
            }
            TraitLookup::Missing => {}
            lookup @ (TraitLookup::Undecided(_) | TraitLookup::AwaitsClosureRow { .. }) => {
                return MethodAnswer::Undecided(UndecidedMethod::Impls(lookup));
            }
        }

        // `T: Ord` gives `T` its `cmp`, and `type Seq: SerializeSeq` gives
        // `S::Seq` its `element`.
        let bound =
            self.find_method_in_trait_bounds(call, method_name, base, span, required_trait, args);
        match bound {
            Some((trait_name, info)) => {
                let selected = SelectedMethod::unmatched(Some(trait_name), info);
                MethodAnswer::Selected(Box::new(selected))
            }
            None => MethodAnswer::Missing,
        }
    }

    /// The choice the inherent method `info`, found on `receiver`, leaves to
    /// the variables `receiver` holds: its block writes a type for one of them,
    /// or another block may answer. The impl a call resolves to settles none of
    /// them (`docs/spec-traits.md`), so the call waits.
    ///
    /// The method types the call meanwhile where nothing else may answer.
    fn undecided_inherent(
        &mut self,
        receiver: TypeId,
        method_name: &str,
        info: &MethodInfo,
    ) -> Option<UndecidedMethod> {
        let found_on = info.owner.declaring(receiver);
        if !self.type_has_infer_hole(found_on) {
            return None;
        }
        let candidates = self.open_inherent_candidates(found_on, method_name);
        let sole = match candidates.as_slice() {
            [] => return None,
            [(block, binding)] => {
                if binding.answers.is_empty() && self.fills_every_slot(*block, &binding.slots) {
                    return None;
                }
                Some((*block, binding.slots.clone()))
            }
            [_, _, ..] => None,
        };
        let beside_impls = !matches!(
            self.order_for_call(receiver, method_name, None),
            None | Some(Ordered::Nothing | Ordered::OutOfScope { .. })
        );
        if let Some((block, slots)) = sole
            && !beside_impls
            && let Some(at_vars) =
                self.inherent_method_at_vars(block, found_on, method_name, info.owner, slots)
        {
            return Some(UndecidedMethod::Inherent(Box::new(at_vars)));
        }
        let blocks = candidates.into_iter().map(|(def, _)| Some(def)).collect();
        Some(UndecidedMethod::Impls(TraitLookup::Undecided(blocks)))
    }

    /// The declaration a call of `undecided` is typed by until its selection
    /// is made, where the call `can_wait`. Where it cannot, or no declaration
    /// types it, reports the choice at `span`.
    pub(super) fn wait_or_report(
        &mut self,
        undecided: UndecidedMethod,
        can_wait: bool,
        receiver: TypeId,
        method_name: &str,
        span: Span,
    ) -> Option<SelectedMethod> {
        let lookup = match undecided {
            UndecidedMethod::Impls(lookup) => lookup,
            UndecidedMethod::Inherent(info) => {
                if can_wait {
                    return Some(SelectedMethod::unmatched(None, *info));
                }
                self.report_undecided_selection(receiver, method_name, span);
                return None;
            }
        };
        let (live, agreed): (&[Option<DefId>], &[Option<TypeId>]) = match &lookup {
            TraitLookup::Undecided(live) => (live, &[]),
            TraitLookup::AwaitsClosureRow { live, trait_args } => (live, trait_args),
            TraitLookup::Found(_) | TraitLookup::Missing => {
                unreachable!("an undecided method's lookup left its impl undecided")
            }
        };
        if can_wait
            && let Some((trait_name, info)) =
                self.trait_declared_info(live, agreed, receiver, method_name)
        {
            return Some(SelectedMethod::unmatched(Some(trait_name), info));
        }
        if matches!(lookup, TraitLookup::AwaitsClosureRow { .. }) {
            let _ = self.emit(TypeError::CannotInferType {
                message: format!(
                    "which `{method_name}` this calls depends on what its closure argument performs, which this call cannot wait for; pin the trait's arguments"
                ),
                span,
            });
        } else {
            self.report_undecided_selection(receiver, method_name, span);
        }
        None
    }
}
