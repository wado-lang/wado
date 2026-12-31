//! What a method's name means on a receiver: the method, the link of the
//! newtype chain it is found at, and how the call takes a reference.
//!
//! A call, the class of an argument that is a call, and a call selecting once
//! its receiver has settled all read [`Elaborator::named_method`].

use crate::ast::AstId;
use crate::compiler_host::CompilerHost;
use crate::defs::DefId;
use crate::module_source::ModuleSource;
use crate::name::{FqTraitName, FqTypeName, RefKind};
use crate::tir::TypeId;
use crate::token::Span;
use crate::type_table::TypeTable;

use super::Elaborator;
use super::solver_bridge::Ordered;
use super::synth::ArgSource;
use super::trait_env::ImplTargetKey;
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
    /// The receiver the call is made on: the one asked, or the reference a
    /// newtype wraps, where that answers ([`Elaborator::method_receiver_view`]).
    pub(super) receiver: TypeId,
    pub(super) through_wrapped: bool,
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
    /// Set where a `&T` / `&mut T` impl answered.
    pub(super) ref_kind: Option<RefKind>,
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
            ref_kind: None,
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
    Impls {
        /// [`TraitLookup::Undecided`] or [`TraitLookup::AwaitsClosureRow`].
        lookup: TraitLookup,
        /// What `Self` is in the trait's declaration of the method.
        self_type: TypeId,
        /// Set where the impls are written for `&T` / `&mut T`.
        ref_kind: Option<RefKind>,
    },
    /// The one method that may answer, whose inherent block applies at some
    /// instances of the receiver only. A parameter of the block that the
    /// receiver does not settle yet is a variable in its signature.
    Inherent(Box<MethodInfo>),
}

impl<H: CompilerHost> Elaborator<'_, H> {
    /// What `ask` names, `args` selecting among one trait's argument lists.
    ///
    /// A reference receiver asks the impls written for the reference first
    /// (`impl IntoIterator for &List<T>`), then the value it points at. There,
    /// an inherent method shadows the trait impls at its link of the newtype
    /// chain and every link past it. A blanket over references
    /// (`impl<T: Bound> Trait for &T`) answers through `&self` only where the
    /// value has no method of the name: both would read the same value, and
    /// the value's is the direct one.
    pub(super) fn named_method(
        &mut self,
        ask: MethodAsk<'_>,
        mut args: ArgSource<'_, '_>,
    ) -> NamedMethod {
        let MethodAsk {
            receiver,
            method_name,
            span: _,
            call,
            required_trait,
        } = ask;
        // A qualified call takes no newtype for its receiver.
        let wrapped = if required_trait.is_none() {
            self.method_receiver_view(receiver, method_name)
        } else {
            None
        };
        let through_wrapped = wrapped.is_some();
        let receiver = wrapped.unwrap_or(receiver);

        // A default body's author reached this call through a bound, which
        // names its trait as a qualified call names one.
        let selection = match (required_trait, call) {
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
        // The reference the author reached the bound's subject through selects
        // no `&T` impl. The subject may be a reference itself, where `Self` is
        // the `&T` an impl was written for.
        let subject = if selection.is_some_and(|s| s.through_ref) {
            self.tysys.type_table.borrow().spelled_ref_pointee(receiver)
        } else {
            Some(receiver)
        };
        let answer = self.answering_method(
            MethodAsk {
                receiver,
                required_trait: required_trait.or(declared_trait.as_ref()),
                ..ask
            },
            subject,
            args.reborrow(),
        );
        NamedMethod {
            receiver,
            through_wrapped,
            declared_trait,
            answer,
        }
    }

    /// [`Self::named_method`] on the receiver the call is made on, `subject`
    /// being what an impl for a reference is asked for.
    fn answering_method(
        &mut self,
        ask: MethodAsk<'_>,
        subject: Option<TypeId>,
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
        let trait_answers_nearer = |this: &Self, through_ref: Option<bool>| {
            inherent.as_ref().is_none_or(|(link, _)| {
                this.trait_answers_before(base, through_ref, method_name, *link)
            })
        };

        let reference = subject.and_then(|subject| {
            let tt = self.tysys.type_table.borrow();
            let kind = RefKind::from_resolved(tt.get(subject))?;
            Some((subject, kind, tt.spelled_ref_depth(subject)))
        });
        let mut behind_referent = None;
        if let Some((subject, ref_kind, ref_depth)) = reference
            && trait_answers_nearer(self, Some(ref_kind == RefKind::Mut))
        {
            let lookup = self.find_trait_method_for_type(
                &ImplTargetKey::Ref(ref_kind),
                method_name,
                impl_args.as_deref(),
                Some(base),
                span,
                required_trait,
                Some(args.reborrow()),
            );
            match lookup {
                TraitLookup::Found(found) if found.answers_reference_receiver(ref_depth) => {
                    let selected = self.adopt_ref_match(*found, base, ref_kind);
                    return MethodAnswer::Selected(Box::new(selected));
                }
                // A `&mut self` one never answers: it would write to a copy of
                // the reference.
                TraitLookup::Found(found) => {
                    if ref_depth == 1 && found.answers_behind_referent() {
                        behind_referent = Some((subject, ref_kind, TraitLookup::Found(found)));
                    }
                }
                TraitLookup::Missing => {}
                lookup @ (TraitLookup::Undecided(_) | TraitLookup::AwaitsClosureRow { .. }) => {
                    if ref_depth == 1 && self.undecided_behind_referent(&lookup, method_name) {
                        behind_referent = Some((subject, ref_kind, lookup));
                    } else {
                        return MethodAnswer::Undecided(UndecidedMethod::Impls {
                            lookup,
                            self_type: subject,
                            ref_kind: Some(ref_kind),
                        });
                    }
                }
            }
        }

        let trait_answers = trait_answers_nearer(self, None);
        if let Some((_, info)) = inherent
            && !trait_answers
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
                return MethodAnswer::Undecided(UndecidedMethod::Impls {
                    lookup,
                    self_type: base,
                    ref_kind: None,
                });
            }
        }

        // `T: Ord` gives `T` its `cmp`, and `type Seq: SerializeSeq` gives
        // `S::Seq` its `element`.
        let through_ref = self
            .tysys
            .type_table
            .borrow()
            .is_spelled_reference(receiver);
        if let Some((trait_name, info)) = self.find_method_in_trait_bounds(
            call,
            through_ref,
            method_name,
            base,
            span,
            required_trait,
            args,
        ) {
            let selected = SelectedMethod::unmatched(Some(trait_name), info);
            return MethodAnswer::Selected(Box::new(selected));
        }

        match behind_referent {
            Some((_, ref_kind, TraitLookup::Found(found))) => {
                for tie in &found.tie_behind_referent {
                    let _ = self.emit(tie.clone());
                }
                let selected = self.adopt_ref_match(*found, base, ref_kind);
                MethodAnswer::Selected(Box::new(selected))
            }
            Some((self_type, ref_kind, lookup)) => {
                MethodAnswer::Undecided(UndecidedMethod::Impls {
                    lookup,
                    self_type,
                    ref_kind: Some(ref_kind),
                })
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
        let target = self.impl_target_of(receiver);
        let beside_impls = !matches!(
            self.order_for_call(&target, Some(receiver), method_name, None),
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
        Some(UndecidedMethod::Impls {
            lookup: TraitLookup::Undecided(blocks),
            self_type: receiver,
            ref_kind: None,
        })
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
        let (lookup, self_type, ref_kind) = match undecided {
            UndecidedMethod::Impls {
                lookup,
                self_type,
                ref_kind,
            } => (lookup, self_type, ref_kind),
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
            && let Some((trait_name, mut info)) =
                self.trait_declared_info(live, agreed, self_type, method_name)
        {
            info.is_ref_impl = ref_kind.is_some();
            let mut declared = SelectedMethod::unmatched(Some(trait_name), info);
            declared.ref_kind = ref_kind;
            return Some(declared);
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
