//! What a method's name means on a type: the method, the link of the newtype
//! chain it is found at, and how the call takes a reference.
//!
//! `x.m()`, the class of an argument that is a call, and a call selecting once
//! its receiver has settled all read [`Elaborator::named_method`]. `Type::m()`
//! reads [`Elaborator::qualified_answer`], which says whether it selects as
//! `x.m()` does or as a static, the static being `static_call`'s to resolve.
//! All of them ask one [`BlockFit`] of an impl and walk one chain
//! ([`ChainLink`]).

use crate::ast::{self, AstId};
use crate::compiler_host::CompilerHost;
use crate::defs::DefId;
use crate::hashmap::IndexSet;
use crate::module_source::ModuleSource;
use crate::name::{FqTraitName, FqTypeName, RefKind};
use crate::tir::{ResolvedType, TypeId};
use crate::token::Span;
use crate::type_table::TypeTable;

use super::Elaborator;
use super::method_lookup::{BlockFit, is_blanket_ref_impl};
use super::solver_bridge::{Ordered, Reach};
use super::static_call::ReceiverId;
use super::synth::ArgSource;
use super::trait_env::{ImplMethodEntry, ImplTargetKey};
use super::types::{MethodInfo, MethodOwner, RequiredTrait, TraitLookup, TypeError};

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
        self.tysys.selection_solver()?.answering_link(
            &self.tysys,
            &self.annotate_ctx,
            self.frame_module(),
            receiver,
            through_ref,
            method_name,
            trait_,
        )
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
        // At a variable for each argument the spelling omits, so what answers
        // at some instance answers here.
        let spelled = self.spelled_at_vars(receiver);
        let receiver = &receiver.at_type(spelled);
        let ordered = |this: &Self, reach| this.ordered_impls(spelled?, method_name, reach);
        let mut own = self.own_answer(receiver, method_name, BlockFit::Applies);
        // The type's own declaration at its own link answers before any trait.
        if let Some((0, takes_receiver)) = own {
            return QualifiedAnswer::of_kind(takes_receiver);
        }
        let mut supplied = ordered(self, Reach::InScope);
        if own.is_none() && supplied.is_none() {
            // A trait the call site cannot name answers only where nothing it
            // can name does, so an import it lacks never hides what it reaches.
            supplied = ordered(self, Reach::OutOfScope);
        }
        if own.is_none() && supplied.is_none() {
            // A derived `eq` / `cmp` has no block, and takes a receiver.
            if self.tysys.auto_derive_by_method(method_name).is_some() {
                return QualifiedAnswer::Method;
            }
            // Nothing the instance has: what another one has answers, for the
            // call to report.
            own = self.own_answer(receiver, method_name, BlockFit::AnyInstance);
            supplied = [Reach::InScope, Reach::OutOfScope]
                .into_iter()
                .find_map(|reach| self.written_impls(receiver, method_name, reach));
        }
        let blocks = match (own, supplied) {
            (Some((link, takes_receiver)), supplied)
                if supplied.as_ref().is_none_or(|(at, _)| link <= *at) =>
            {
                return QualifiedAnswer::of_kind(takes_receiver);
            }
            (_, Some((_, blocks))) => blocks,
            (_, None) => return QualifiedAnswer::Static,
        };
        self.kind_of_blocks(blocks, method_name)
    }

    /// The kind of declaration the trait impls `blocks`, which one link ties,
    /// answer `method_name` with.
    fn kind_of_blocks(&self, mut blocks: Vec<DefId>, method_name: &str) -> QualifiedAnswer {
        let takes_receiver = |&block: &DefId| self.block_takes_receiver(block, method_name);
        let kinds: IndexSet<bool> = blocks.iter().filter_map(takes_receiver).collect();
        if kinds.len() < 2 {
            return QualifiedAnswer::of_kind(kinds.first() == Some(&true));
        }
        // A receiver-taking trait first: the diagnostic's example spelling,
        // `Trait::m(&value)`, is that kind's.
        blocks.sort_by_key(|block| takes_receiver(block) != Some(true));
        let defs = self.tysys.resolutions.defs();
        let traits: IndexSet<String> = blocks
            .iter()
            .filter_map(|&block| self.tysys.signatures.impl_trait(block))
            .map(|decl| defs.name(decl).to_string())
            .collect();
        QualifiedAnswer::Ambiguous(traits.into_iter().collect())
    }

    /// The nearest link of `receiver`'s newtype chain declaring `method_name`
    /// itself, in an inherent block that fits as `fit` asks or as a resource's
    /// operation, and whether the declaration takes a receiver. One that does
    /// answers before one that does not.
    fn own_answer(
        &mut self,
        receiver: &ReceiverId,
        method_name: &str,
        fit: BlockFit,
    ) -> Option<(u32, bool)> {
        self.nearest_on_chain(receiver, |this, at| {
            let args = (this.tysys)
                .receiver_declaring_args(at.ty(), &[], at.key().decl())
                .unwrap_or_default();
            let inherent = this
                .inherent_entries(at, &args, method_name, fit)
                .map(|entry| entry.has_self);
            // The nearest resource of the `extends` chain declaring the name
            // answers, so a child's static shadows its parent's method.
            let resource = at.key().decl().and_then(|def| {
                this.tysys
                    .resource_chain_of(def)
                    .into_iter()
                    .find_map(|resource| this.tysys.operation_sig(resource, method_name))
                    .map(|sig| sig.self_kind != ast::SelfKind::None)
            });
            inherent.chain(resource).max()
        })
    }

    /// What `answer` finds at the nearest link of `receiver`'s newtype chain
    /// where it finds anything, and that link.
    fn nearest_on_chain<T>(
        &mut self,
        receiver: &ReceiverId,
        answer: impl Fn(&Self, &ReceiverId) -> Option<T>,
    ) -> Option<(u32, T)> {
        let mut link = ChainLink::head(receiver);
        let mut depth = 0;
        loop {
            if let Some(found) = answer(self, &link.at_instance()) {
                return Some((depth, found));
            }
            link = self.link_below(&link)?;
            depth += 1;
        }
    }

    /// The inherent declarations of `method_name` whose blocks fit `receiver`
    /// at `receiver_args`, as `fit` asks.
    pub(super) fn inherent_entries(
        &self,
        receiver: &ReceiverId,
        receiver_args: &[TypeId],
        method_name: &str,
        fit: BlockFit,
    ) -> impl Iterator<Item = &ImplMethodEntry> {
        self.impl_method_entries(receiver.key(), method_name)
            .filter(move |entry| {
                entry.inherent
                    && self.declaration_fits(entry.method_id, receiver.ty(), receiver_args, fit)
            })
    }

    /// The link the newtype at `link` wraps, one down its chain. Read from the
    /// newtype's declaration, since a namespaced `lib::Q::twice()` leaves the
    /// caller's frame no `Q` to look one up by.
    pub(super) fn link_below(&mut self, link: &ChainLink) -> Option<ChainLink> {
        let (key, declared) = self.newtype_link_target(link.receiver.key())?;
        let known = link.receiver.ty();
        let wrapped = known.and_then(|ty| self.tysys.type_table.borrow().get_newtype_base(ty));
        // A link keyed by no declaration (`&Point`) is told apart from the
        // key's other blocks by its whole type alone, which the chain writes
        // where the call knows none.
        let shaped = key.decl().is_none().then_some(declared);
        Some(ChainLink {
            receiver: ReceiverId::keyed(key, wrapped.or(known).or(shaped)),
            declared: Some(declared),
        })
    }

    /// Whether the trait impl `block` answers a call here that names no trait,
    /// `Type::m()` and `x.m()` alike: its trait is in the calling module's
    /// scope. The solver asks the same of the candidates it collects
    /// (`ModuleScope`).
    pub(super) fn answers_unqualified(&self, block: DefId) -> bool {
        self.tysys.signatures.impl_trait(block).is_some_and(|decl| {
            self.tysys
                .resolutions
                .decl_in_scope(self.frame_module(), decl)
        })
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
        let bridge = self.tysys.selection_solver()?;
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
        self.nearest_on_chain(receiver, |this, at| {
            let blocks: Vec<DefId> = this
                .trait_impls_for_receiver(at, &[], BlockFit::Reaches)
                .into_iter()
                .chain(this.ref_impls_of_head(at.key()))
                .filter(|&block| {
                    this.block_takes_receiver(block, method_name).is_some()
                        && this.answers_unqualified(block) == (reach == Reach::InScope)
                })
                .collect();
            (!blocks.is_empty()).then_some(blocks)
        })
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
            let declared = self.tysys.trait_method_named(trait_decl, method_name)?;
            declared.sig.self_kind
        };
        Some(self_kind != ast::SelfKind::None)
    }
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

/// What kind of declaration a type answers `Type::method` with.
pub(super) enum QualifiedAnswer {
    Static,
    Method,
    /// Traits at one link answer with both kinds: each trait, by name.
    Ambiguous(Vec<String>),
}

impl QualifiedAnswer {
    fn of_kind(takes_receiver: bool) -> Self {
        if takes_receiver {
            Self::Method
        } else {
            Self::Static
        }
    }
}

/// One link of a spelled type's newtype chain.
pub(super) struct ChainLink {
    /// The link, at its type where the call knows the head's.
    pub(super) receiver: ReceiverId,
    /// The link's type as the chain declares it, below the head.
    declared: Option<TypeId>,
}

impl ChainLink {
    /// The spelled type itself.
    pub(super) fn head(receiver: &ReceiverId) -> Self {
        Self {
            receiver: receiver.clone(),
            declared: None,
        }
    }

    /// The link at the instance the call spells, or else the one the chain
    /// declares: the instance whose impls answer there.
    pub(super) fn at_instance(&self) -> ReceiverId {
        self.receiver.at_type(self.receiver.ty().or(self.declared))
    }
}
