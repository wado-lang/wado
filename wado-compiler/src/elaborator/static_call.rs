//! The one resolution behind every `Type::method(...)` spelling: what it names,
//! and that declaration's parameters, return type and slots.
//! See `docs/wep-2026-09-06-static-call-resolution.md`.

use crate::ast;
use crate::compiler_host::CompilerHost;
use crate::defs::{DefId, DefTable};
use crate::hashmap::IndexSet;
use crate::name::{FqTraitName, RefKind};
use crate::resolve::Resolution;
use crate::tir::{ResolvedType, TypeArgMap, TypeId};
use crate::token::Span;
use crate::type_table::TypeTable;

use super::Elaborator;
use super::callee::StaticMethodRef;
use super::infer_hole::Obligation;
use super::method_call::{MethodSignatureFacts, StaticReceiver, primitive_receiver_type};
use super::method_lookup::narrow_to_reaching;
use super::scope::Scope;
use super::sem::types::CalleeParams;
use super::sig::MethodSig;
use super::solver_bridge::Ordered;
use super::synth::ArgClass;
use super::trait_env::{ImplHeader, ImplMethodEntry, ImplTargetKey};
use super::trait_query::DerivedAt;
use super::types::{OverloadedCallForm, TraitMethodMatch, TypeError};
use super::tysys::TypeSystem;

/// A static call's receiver as every lookup reads it: the key its impls are
/// indexed under, and the type the call knows it at. Built where the call
/// site resolved it — at a reference site or from a type — so no lookup below
/// turns a spelling back into a declaration, and none can resolve a second
/// vantage that disagrees with the first.
#[derive(Clone, Debug)]
pub(super) struct ReceiverId {
    key: ImplTargetKey,
    ty: Option<TypeId>,
    /// The receiver as the call's source wrote it, read off its AST where the
    /// call is resolved. A diagnostic prints it; no lookup reads it.
    written: Option<String>,
}

impl ReceiverId {
    /// A receiver whose key the caller already holds: a namespace member, a
    /// link of a newtype chain.
    pub(super) fn keyed(key: ImplTargetKey, ty: Option<TypeId>) -> Self {
        Self {
            key,
            ty,
            written: None,
        }
    }

    /// The same receiver, written as `spelling` at the call.
    pub(super) fn written_as(self, spelling: &str) -> Self {
        Self {
            written: Some(spelling.to_string()),
            ..self
        }
    }

    /// How a diagnostic names the receiver: as the call wrote it, else by its
    /// declaration, which is what a link of a newtype chain has.
    pub(super) fn spelled<'a>(&'a self, defs: &'a DefTable) -> &'a str {
        self.written
            .as_deref()
            .unwrap_or_else(|| self.key.display_name(defs))
    }

    /// The type `def` declares, as a receiver.
    pub(super) fn of_decl(defs: &DefTable, def: DefId, ty: Option<TypeId>) -> Self {
        Self::keyed(ImplTargetKey::of_decl(defs, def), ty)
    }

    pub(super) fn key(&self) -> &ImplTargetKey {
        &self.key
    }

    /// The type the call knows the receiver at; `None` for a bare spelling of
    /// a generic declaration, whose arguments the call has yet to settle.
    pub(super) fn ty(&self) -> Option<TypeId> {
        self.ty
    }

    /// The receiver's name, as a mangled name embeds it: its declaration's, or
    /// the shape's.
    pub(super) fn name<'a>(&'a self, defs: &'a DefTable) -> &'a str {
        self.key.display_name(defs)
    }

    /// The same receiver, known at `ty`.
    pub(super) fn at_type(&self, ty: Option<TypeId>) -> Self {
        Self { ty, ..self.clone() }
    }
}

/// One `Type::method(...)` spelling as the resolution reads it: what it names,
/// and what the call site already knows about it. Carried as one value, so a
/// fact a rung needs reaches it whatever site asked.
#[derive(Clone, Copy)]
pub(super) struct StaticQuery<'a> {
    /// The receiver, resolved once where the call wrote it. This and
    /// [`Self::arg_types`] are the call's one vantage — resolving without them
    /// and mangling with them gives two answers for one call.
    pub(super) receiver: &'a ReceiverId,
    pub(super) method_name: &'a str,
    /// The call's arguments, which is what separates several impls of one trait.
    pub(super) arg_types: &'a [TypeId],
    /// The receiver's type arguments, which fill the declaring block's slots.
    /// A receiver spelled as a bare name has a list without a type to read it
    /// off — the qualified spelling infers one at the call — so the fact is
    /// carried rather than re-derived from the receiver's type.
    pub(super) receiver_args: &'a [TypeId],
    /// The method's own type arguments. They fill its slots in the pass that
    /// fills the receiver's: a later pass by identity would also reach a
    /// caller's parameter the receiver's arguments brought in at the same slot.
    pub(super) method_args: &'a [TypeId],
    /// The trait a qualified spelling names (`Tagged::<V>::tag(5)`). Only its
    /// impls answer: the receiver's own declaration of the name is a different
    /// method, and a case it declares shadows nothing the trait supplies.
    pub(super) required_trait: Option<DefId>,
    /// The arguments that spelling writes on its trait
    /// (`Conv::<i32, Self = S>::make()`), which only an impl of the trait at
    /// those arguments answers. Empty where it writes none.
    pub(super) required_args: &'a [TypeId],
    /// What the call's context expects of its result, which selects among the
    /// impls the arguments leave as an annotated argument does.
    pub(super) expected_return: Option<TypeId>,
}

impl<'a> StaticQuery<'a> {
    /// The receiver and the method alone. Every other fact is what a call
    /// site adds.
    pub(super) fn of(receiver: &'a ReceiverId, method_name: &'a str) -> Self {
        Self {
            receiver,
            method_name,
            arg_types: &[],
            receiver_args: &[],
            method_args: &[],
            required_trait: None,
            required_args: &[],
            expected_return: None,
        }
    }
}

/// What one `Type::method(...)` spelling names.
pub(super) struct StaticCallee {
    /// Where the declaration lives, the trait it came through, and the identity
    /// a call is mangled and a use→def edge recorded from.
    pub(super) method_ref: StaticMethodRef,
    /// The lists the call checks and pads against. Read from the declaration,
    /// so arity and defaults never wait on the receiver filling a slot.
    pub(super) params: CalleeParams,
    /// The method's own slots as its declaration wrote them.
    pub(super) own_params: Vec<ast::GenericParam>,
    /// What the call evaluates to, read at the receiver as `params` is.
    pub(super) return_type: TypeId,
}

/// The resolution's outcome. `NotStatic` is an answer, not a failure: the
/// spelling belongs to a variant case or a flags member, whose own arm counts
/// its arguments.
pub(super) enum StaticLookup {
    Found(Box<StaticCallee>),
    /// One trait, several impls, and no argument to separate them. Nothing is
    /// picked, so there is no identity to mangle and no list to check; the
    /// return type still answers where every candidate agrees. Once the
    /// arguments are elaborated, the call site reports `traits`, each impl's
    /// trait reference; none at `!`, where no impl answers.
    Overloaded {
        return_type: TypeId,
        traits: Vec<String>,
    },
    /// Several traits supply the name, which no argument can separate. The
    /// spelling names none of them and the call site reports it.
    Ambiguous(Vec<String>),
    /// Only traits the calling module has not imported supply the name. The
    /// call site reports the import that would enable it.
    OutOfScope {
        receiver: String,
        traits: Vec<DefId>,
    },
    /// Impls of one trait each leaving a slot to the call reach it at
    /// `trait_args`, and nothing ranks them. The call site reports them.
    Tied {
        receiver: String,
        blocks: Vec<DefId>,
        trait_args: Vec<TypeId>,
    },
    /// Several of the receiver's own blocks declare the name, and neither the
    /// arguments nor the receiver's settled arguments separate them. The call
    /// site asks for the receiver's arguments `message` names.
    Unseparated {
        message: String,
    },
    /// The rules picked this value blanket impl. Its template is written
    /// against its receiver parameter, so the blanket resolver, not this
    /// resolution, instantiates it at the receiver.
    Blanket(DefId),
    NotStatic,
}

/// What one `impl` block offers for a method name: the receiver-less
/// declaration that answers, and the facts the rules and the argument survey
/// each read off it. A receiver-taking one is the method call's to select.
pub(super) struct StaticOffer {
    pub(super) method_id: DefId,
    pub(super) origin: CandidateOrigin,
    pub(super) selector: Selector,
    /// The declaration's result, written in the block's own frame.
    pub(super) return_type: TypeId,
}

/// Where the body a candidate names is written, in the order that outranks.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum CandidateOrigin {
    /// The receiver's own declaration — its inherent impl, a resource static,
    /// or one along that resource's chain. It shadows every trait's.
    Own,
    /// The block writes the body.
    Written,
    /// The block leaves the trait's default to answer.
    Inherited,
    /// A value blanket (`impl<T: Bound> Trait for T`) covers the receiver
    /// through its bound rather than naming it. Last, so anything written for
    /// the receiver itself outranks it.
    Blanket,
}

/// A diagnostic was emitted and the caller has nothing left to build.
pub(super) struct Reported;

/// What a call about to mangle a name needs, from one resolution: the
/// declaration a trait supplies, and what the call evaluates to.
pub(super) struct StaticTraitRef {
    /// `None` where no trait supplies the name, which an inherent declaration
    /// answers with a trait-less one.
    pub(super) selected: Option<StaticMethodRef>,
    /// The declaration the resolution named, inherent or supplied by a trait.
    pub(super) declaration: Option<DefId>,
    pub(super) return_type: TypeId,
    /// The lists this same resolution read, so a site that mangles from
    /// `selected` and records from these cannot describe two declarations.
    pub(super) params: CalleeParams,
    /// The value blanket the rules picked, which the blanket resolver
    /// instantiates at the receiver.
    pub(super) blanket: Option<DefId>,
}

/// What the rules made of the candidates.
enum Selection {
    One(Box<Candidate>),
    /// Several traits supply the name, which no argument separates: impls of
    /// different traits share no contract.
    Ambiguous(Vec<String>),
    /// One trait, several impls, and no argument to tell them apart: each
    /// impl's trait reference, spelled.
    Overloaded(Vec<String>),
    /// Impls each leaving a slot to the call reach it at `trait_args`, their
    /// bounds all holding there.
    Tied {
        blocks: Vec<DefId>,
        trait_args: Vec<TypeId>,
    },
    /// Several of the receiver's own blocks, which nothing told apart.
    Unseparated,
    None,
}

/// What the call's arguments are checked against.
pub(super) enum Selector {
    /// The declaration takes no arguments, so every call reaches it.
    Absent,
    /// A blanket's value parameters, written against its receiver parameter.
    /// Its unsubstituted spelling must not be mangled, so the resolution names
    /// the blanket and the blanket resolver instantiates it.
    Blanket(Vec<TypeId>),
    /// The declaration's value parameters, as the block resolved them and with
    /// its trait arguments substituted. Compared by `TypeId`: two distinct
    /// types printing one name are two candidates, not one.
    Params(Vec<TypeId>),
}

/// The trait a candidate comes through, and the block that supplies it.
struct TraitSupply {
    impl_def: DefId,
    trait_decl: DefId,
    /// The block's own trait reference, arguments included — the form the body
    /// is emitted under, keeping `Conv<A>` and `Conv<B>` on one receiver apart.
    trait_name: FqTraitName,
}

/// One declaration the receiver supplies for the name: the facts the rules
/// read, and no decision of its own. Every rung produces these and none applies
/// a rule, so a rung added later cannot miss one.
struct Candidate {
    /// `None` for the receiver's own declaration, which no trait names and
    /// whose call is mangled without a trait segment.
    supply: Option<TraitSupply>,
    method_id: DefId,
    origin: CandidateOrigin,
    selector: Selector,
    /// The declaration's result, written in the frame of the block declaring
    /// it.
    return_type: TypeId,
}

impl Candidate {
    /// The value blanket impl supplying this candidate, where one does.
    fn blanket(&self) -> Option<DefId> {
        (self.origin == CandidateOrigin::Blanket).then(|| {
            self.supply
                .as_ref()
                .expect("a blanket candidate comes through its trait")
                .impl_def
        })
    }
}

/// The link of a newtype chain a static call belongs to, as
/// [`Elaborator::static_owner`] finds it.
struct StaticOwner {
    /// The link, at its type where the call knows the head's.
    receiver: ReceiverId,
    /// The spelled head's type, where the owner is a link below it.
    head: Option<TypeId>,
    /// The link's type as the chain declares it, below the head: the instance
    /// whose impls own the name where the call knows no type.
    declared: Option<TypeId>,
    /// Where no link answers the name and the owner is the head: the nearest
    /// link that left traits out of scope, which the report names.
    nearest: Option<(ReceiverId, Vec<Candidate>)>,
}

impl StaticOwner {
    /// `query` asked of this link. The receiver's arguments stay: they are the
    /// declaring block's, which the call settled at the link that owns it.
    fn query<'q>(&'q self, query: &StaticQuery<'q>) -> StaticQuery<'q> {
        StaticQuery {
            receiver: &self.receiver,
            ..*query
        }
    }

    /// The report where the owner answers nothing the call reaches: the
    /// owner's own traits out of scope, or, where no link owns the name, the
    /// nearest link's.
    fn out_of_scope_lookup<H: CompilerHost>(
        self,
        e: &Elaborator<'_, H>,
        out_of_scope: Vec<Candidate>,
    ) -> StaticLookup {
        let (receiver, out_of_scope) = self.nearest.unwrap_or((self.receiver, out_of_scope));
        e.out_of_scope_lookup(&receiver, &out_of_scope)
    }
}

/// What one link offers a name, read without the call's arguments.
enum LinkOffer {
    /// A case or member the link declares: not a call.
    NotStatic,
    Candidates {
        reached: Vec<Candidate>,
        out_of_scope: Vec<Candidate>,
        declaring_args: Vec<TypeId>,
    },
    Derived(Box<StaticCallee>),
    Nothing {
        out_of_scope: Vec<Candidate>,
    },
}

/// Narrow to the candidates the rule prefers, where any of them qualifies.
/// A rule that no candidate satisfies decides nothing and leaves the field.
fn prefer<C>(candidates: &mut Vec<C>, preferred: impl Fn(&C) -> bool) {
    if candidates.iter().any(&preferred) {
        candidates.retain(&preferred);
    }
}

impl StaticLookup {
    /// Whether the spelling names a static this resolution builds the callee
    /// of. An ambiguity does, and so does a trait out of scope: the call site
    /// reports either, where a `NotStatic` would read as a missing function. A
    /// blanket is the blanket resolver's to build.
    pub(super) fn resolves(&self) -> bool {
        !matches!(self, Self::NotStatic | Self::Blanket(_))
    }

    pub(super) fn found(&self) -> Option<&StaticCallee> {
        match self {
            Self::Found(callee) => Some(callee),
            Self::Overloaded { .. }
            | Self::Ambiguous(_)
            | Self::OutOfScope { .. }
            | Self::Tied { .. }
            | Self::Unseparated { .. }
            | Self::Blanket(_)
            | Self::NotStatic => None,
        }
    }

    pub(super) fn blanket(&self) -> Option<DefId> {
        match self {
            Self::Blanket(blanket) => Some(*blanket),
            Self::Found(_)
            | Self::Overloaded { .. }
            | Self::Ambiguous(_)
            | Self::OutOfScope { .. }
            | Self::Tied { .. }
            | Self::Unseparated { .. }
            | Self::NotStatic => None,
        }
    }

    /// What the call evaluates to. An overload answers where its candidates
    /// agree, which is what they do when each returns the receiver.
    pub(super) fn return_type(&self) -> TypeId {
        match self {
            Self::Found(callee) => callee.return_type,
            Self::Overloaded { return_type, .. } => *return_type,
            Self::Ambiguous(_)
            | Self::OutOfScope { .. }
            | Self::Tied { .. }
            | Self::Unseparated { .. }
            | Self::Blanket(_)
            | Self::NotStatic => TypeTable::UNKNOWN,
        }
    }

    /// The parameters to check and pad against, and whether a declaration
    /// answered at all. A callee no declaration names — a variant case, a flags
    /// member — counts its own arguments in its own arm.
    pub(super) fn params(self) -> (CalleeParams, bool) {
        match self {
            Self::Found(callee) => (callee.params, true),
            Self::Overloaded { .. }
            | Self::Ambiguous(_)
            | Self::OutOfScope { .. }
            | Self::Tied { .. }
            | Self::Unseparated { .. }
            | Self::Blanket(_)
            | Self::NotStatic => (CalleeParams::default(), false),
        }
    }
}

impl<H: CompilerHost> Elaborator<'_, H> {
    /// The receiver the call wrote at `segment`, as the walk resolved it;
    /// `None` where it names no type, which is all a static is declared on. A
    /// binder keys by the item binding it, which is how a blanket's own
    /// statics are indexed.
    pub(super) fn receiver_at(&self, segment: &ast::PathSegment) -> Option<ReceiverId> {
        let resolutions = &self.tysys.resolutions;
        let key = match resolutions.walked(segment.id)? {
            Resolution::Def(def) if resolutions.defs().kind(def).is_type() => {
                return Some(self.receiver_declared(def));
            }
            Resolution::Def(_) => return None,
            Resolution::Binder(binder) => ImplTargetKey::TypeParam {
                owner: resolutions.binder_owner(binder)?,
                name: segment.name.clone(),
            },
            Resolution::Projection(_) | Resolution::Unresolved => return None,
        };
        Some(ReceiverId::keyed(key, None))
    }

    /// The type `def` declares, as a call spelling its bare name knows it.
    pub(super) fn receiver_declared(&self, def: DefId) -> ReceiverId {
        let key = ImplTargetKey::of_decl(self.tysys.resolutions.defs(), def);
        let ty = primitive_receiver_type(&key).or_else(|| self.monomorphic_declared_type(def));
        ReceiverId::keyed(key, ty)
    }

    /// The type `def` declares where it declares no parameter, so the name
    /// alone is the whole type.
    fn monomorphic_declared_type(&self, def: DefId) -> Option<TypeId> {
        let lookup = self.type_lookup();
        if let Some(newtype) = lookup.newtype_of(def) {
            return Some(newtype);
        }
        if lookup.declared_type_param_ids(def).is_some() {
            return None;
        }
        let ty = lookup.nominal_type_of(def, &mut self.tysys.type_table.borrow_mut());
        (ty != TypeTable::UNKNOWN).then_some(ty)
    }

    /// The receiver the call resolved to `ty`, which a reference keys by kind.
    pub(super) fn receiver_of(&self, ty: TypeId) -> ReceiverId {
        let kind = RefKind::from_resolved(self.tysys.type_table.borrow().get(ty));
        let key = match kind {
            Some(kind) => ImplTargetKey::Ref(kind),
            None => self.impl_target_of(ty),
        };
        ReceiverId::keyed(key, Some(ty))
    }

    /// Resolve what `query`'s spelling names, once, for every site that used to
    /// ask its own question.
    pub(super) fn resolve_static_callee(&mut self, query: StaticQuery<'_>) -> StaticLookup {
        let owner = self.static_owner(&query);
        let offer = self.link_offer(&owner.query(&query));
        // The arguments and the expected type read the spelled head as the
        // owner, and a callee the owner declares reads the owner as the head;
        // no other link is rewritten either way (`spec-types`, "Method
        // Signature Substitution").
        let link = owner.head.zip(owner.receiver.ty);
        let at_link = |e: &Self, ty: TypeId| match link {
            Some((head, link)) => e.tysys.substitute_newtype_in_type(ty, head, link),
            None => ty,
        };
        let arg_types: Vec<TypeId> = query.arg_types.iter().map(|&t| at_link(self, t)).collect();
        let at = StaticQuery {
            arg_types: &arg_types,
            expected_return: query.expected_return.map(|t| at_link(self, t)),
            ..owner.query(&query)
        };
        let mut lookup = match offer {
            LinkOffer::NotStatic => return StaticLookup::NotStatic,
            LinkOffer::Derived(callee) => StaticLookup::Found(callee),
            LinkOffer::Candidates {
                reached,
                out_of_scope,
                declaring_args,
            } => {
                // A blanket the link offers alone owns the call even where the
                // arguments reject it, as any declaration does: its resolver
                // reports the arguments.
                let sole_blanket = match reached.as_slice() {
                    [only] => only.blanket(),
                    _ => None,
                };
                match self.select_at_link(at, reached, &declaring_args) {
                    Some(lookup) => lookup,
                    None => match (self.derived_callee(&at), sole_blanket) {
                        (Some(callee), _) => StaticLookup::Found(callee),
                        (None, Some(blanket)) => StaticLookup::Blanket(blanket),
                        (None, None) => return owner.out_of_scope_lookup(self, out_of_scope),
                    },
                }
            }
            LinkOffer::Nothing { out_of_scope } => {
                return owner.out_of_scope_lookup(self, out_of_scope);
            }
        };
        if let (StaticLookup::Found(callee), Some((head, link))) = (&mut lookup, link) {
            self.retype_callee(callee, link, head);
        }
        lookup
    }

    /// The link of the newtype chain `query`'s receiver heads that the call
    /// belongs to: the first, from the head down, whose own impls, cases or
    /// derivations, or blankets whose bounds hold there, answer the name; else
    /// the head. Read without the arguments, and at the instance the spelling
    /// wrote and the chain declares rather than one the call infers, so every
    /// site asking reads one owner, the one the resolution then selects in. An
    /// impl on another instance of a link answers nothing there. A link the
    /// name reaches owns the call even where no declaration there admits the
    /// arguments (`spec-types`, "Inherited Associated Functions and Traits").
    fn static_owner(&mut self, query: &StaticQuery<'_>) -> StaticOwner {
        let at_head = || StaticOwner {
            receiver: query.receiver.clone(),
            head: None,
            declared: None,
            nearest: None,
        };
        let mut owner = at_head();
        let mut nearest = None;
        loop {
            let written_at = owner.receiver.at_type(owner.receiver.ty.or(owner.declared));
            let written = StaticQuery {
                receiver: &written_at,
                receiver_args: &[],
                ..*query
            };
            let out_of_scope = match self.link_offer(&written) {
                // Whether a link derives the name is its declaration's to
                // say: an instance still open in the head's parameters cannot.
                LinkOffer::Nothing { .. }
                    if self
                        .derived_callee(&StaticQuery {
                            receiver: &owner.receiver.at_type(None),
                            ..written
                        })
                        .is_some() =>
                {
                    return owner;
                }
                LinkOffer::Nothing { out_of_scope } => out_of_scope,
                LinkOffer::NotStatic | LinkOffer::Candidates { .. } | LinkOffer::Derived(_) => {
                    return owner;
                }
            };
            if nearest.is_none() && !out_of_scope.is_empty() {
                nearest = Some((owner.receiver.clone(), out_of_scope));
            }
            // A newtype reaches what it wraps, one link of a chain at a time,
            // so a link's own impls answer before its base's. Read from the
            // alias's declaration, since a namespaced `lib::Q::twice()` leaves
            // the caller's frame no `Q` to look one up by. With no link owning
            // the name, the call stays the head's.
            let Some((link_key, declared)) = self.newtype_link_target(&owner.receiver.key) else {
                return StaticOwner {
                    nearest,
                    ..at_head()
                };
            };
            let link_type = owner
                .receiver
                .ty
                .and_then(|ty| self.tysys.type_table.borrow().get_newtype_base(ty));
            // A link keyed by no declaration (`&Point`) is told apart from the
            // key's other blocks by its whole type alone, which the chain
            // writes where the call knows none.
            let shaped = link_key.decl().is_none().then_some(declared);
            owner.head = query.receiver.ty;
            owner.declared = Some(declared);
            owner.receiver =
                ReceiverId::keyed(link_key, link_type.or(owner.receiver.ty).or(shaped));
        }
    }

    /// Every declaration of `query`'s method its receiver supplies, its own and
    /// its traits', split into those the call reaches and those whose trait is
    /// out of its scope.
    ///
    /// A qualified spelling names a trait, so the receiver's own declaration
    /// is not what it asks for.
    fn link_candidates(
        &self,
        query: &StaticQuery<'_>,
        declaring_args: &[TypeId],
    ) -> (Vec<Candidate>, Vec<Candidate>) {
        let receiver = query.receiver;
        let mut candidates = if query.required_trait.is_some() {
            Vec::new()
        } else {
            self.own_candidates(&receiver.key, query.method_name, declaring_args)
        };
        candidates.extend(self.trait_candidates(receiver, query.method_name, declaring_args));
        candidates.extend(self.blanket_candidates(query.method_name, receiver.ty));
        // As a method call's, a trait's declarations answer only where the
        // trait is in scope (WEP 2026-09-01, "Scope"). A qualified spelling
        // names its trait, which is what scope asks of a call.
        if let Some(required) = query.required_trait {
            candidates.retain(|c| c.supply.as_ref().is_some_and(|s| s.trait_decl == required));
            if !query.required_args.is_empty() {
                candidates.retain(|c| {
                    let block = c.supply.as_ref().expect("kept by its trait").impl_def;
                    self.tysys
                        .impl_answers_trait_args(block, receiver.ty, query.required_args)
                });
            }
            return (candidates, Vec::new());
        }
        let frame = self.frame_module();
        let resolutions = &self.tysys.resolutions;
        candidates.into_iter().partition(|c| {
            c.supply
                .as_ref()
                .is_none_or(|s| resolutions.decl_in_scope(frame, s.trait_decl))
        })
    }

    /// What `query`'s receiver offers its name, read without the arguments.
    fn link_offer(&mut self, query: &StaticQuery<'_>) -> LinkOffer {
        let key = &query.receiver.key;
        let declaring_args = self
            .tysys
            .receiver_declaring_args(query.receiver.ty, query.receiver_args, key.decl())
            .unwrap_or_default();
        let (reached, out_of_scope) = self.link_candidates(query, &declaring_args);

        // A case or member the receiver declares is written on the type, and
        // shadows a static it only *inherits*: its own arm builds the
        // constructor, so the spelling is not a call at all. It does not shadow
        // the receiver's own declaration — that is a type declaring one name
        // twice, and answering with the case would hide it — nor what a
        // qualified spelling's trait supplies.
        if query.required_trait.is_none()
            && !reached.iter().any(|c| c.supply.is_none())
            && self.declares_case_named(key, query.method_name)
        {
            return LinkOffer::NotStatic;
        }
        // A derivation is written for the type, so it outranks a blanket
        // covering it through a bound (`spec-traits`, "The Order").
        if reached.iter().any(|c| c.origin != CandidateOrigin::Blanket) {
            return LinkOffer::Candidates {
                reached,
                out_of_scope,
                declaring_args,
            };
        }
        match self.derived_callee(query) {
            Some(callee) => LinkOffer::Derived(callee),
            None if !reached.is_empty() => LinkOffer::Candidates {
                reached,
                out_of_scope,
                declaring_args,
            },
            None => LinkOffer::Nothing { out_of_scope },
        }
    }

    /// The declaration the arguments select among the owner's `candidates`,
    /// `None` where they select none.
    fn select_at_link(
        &mut self,
        query: StaticQuery<'_>,
        candidates: Vec<Candidate>,
        declaring_args: &[TypeId],
    ) -> Option<StaticLookup> {
        let StaticQuery {
            receiver,
            method_name,
            arg_types,
            receiver_args,
            method_args,
            expected_return,
            ..
        } = query;
        match self.select_candidate(
            candidates,
            arg_types,
            declaring_args,
            receiver.ty,
            expected_return,
        ) {
            Selection::One(candidate) => self.callee_of_candidate(
                receiver,
                method_name,
                &candidate,
                (receiver_args, method_args),
            ),
            Selection::Ambiguous(alternatives) => Some(StaticLookup::Ambiguous(alternatives)),
            // Nothing picked a declaration, so there is none to mangle and no
            // list to check. `i32::from(b)` names one `From` impl per source
            // type, and the call site's own preselect is what reads the
            // argument.
            Selection::Overloaded(traits) => {
                Some(self.overloaded_callee(&receiver.key, method_name, traits))
            }
            Selection::Tied { blocks, trait_args } => Some(StaticLookup::Tied {
                receiver: self.receiver_display(receiver),
                blocks,
                trait_args,
            }),
            Selection::Unseparated => {
                Some(self.unseparated_lookup(receiver, method_name, declaring_args))
            }
            Selection::None => None,
        }
    }

    /// How a diagnostic spells `receiver`: its type where the call knows one.
    pub(super) fn receiver_display(&self, receiver: &ReceiverId) -> String {
        receiver.ty.map_or_else(
            || receiver.spelled(self.tysys.resolutions.defs()).to_string(),
            |ty| self.tysys.type_id_to_string(ty),
        )
    }

    /// What a derivation answers the name with at `query`'s receiver, where no
    /// declaration does. A newtype derives nothing itself: it inherits what the
    /// link it wraps derives, which then owns the call.
    fn derived_callee(&mut self, query: &StaticQuery<'_>) -> Option<Box<StaticCallee>> {
        let key = &query.receiver.key;
        if self.is_newtype_key(key) {
            return None;
        }
        let method_name = query.method_name;
        // The auto-derived `Default`: synthesis emits the body, so no
        // declaration backs it. It takes no arguments and answers with the
        // receiver's own type.
        if let Some((method_ref, return_type)) = self.auto_derived_default_ref(key, method_name) {
            return Some(Box::new(StaticCallee {
                params: CalleeParams::default(),
                own_params: Vec::new(),
                return_type,
                method_ref,
            }));
        }
        // The auto-derived `eq` / `cmp`, which the method-call spelling reaches
        // through the same derivation: the receiver leads the arguments.
        let derived_receiver = match key.decl() {
            Some(def) if self.tysys.auto_derive_by_method(method_name).is_some() => {
                self.derived_receiver_type(def, query.receiver.ty, query.receiver_args)
            }
            Some(_) | None => query
                .receiver
                .ty
                .map(|receiver| (receiver, DerivedAt::Instance)),
        };
        let (receiver_type, at) = derived_receiver?;
        let derived = self.try_auto_derived_method_match(method_name, receiver_type, at)?;
        Some(Box::new(self.derived_instance_callee(
            derived,
            method_name,
            receiver_type,
        )))
    }

    /// The link of `newtype`'s chain its static named `method_name` belongs
    /// to, through `required_trait` where the spelling names one: the link's
    /// type and key. The newtype itself where no link answers the name. `None`
    /// where `newtype` is no newtype.
    pub(super) fn newtype_static_owner(
        &mut self,
        newtype: TypeId,
        method_name: &str,
        required_trait: Option<DefId>,
    ) -> Option<(TypeId, ImplTargetKey)> {
        let ResolvedType::Newtype { def, .. } = *self.tysys.type_table.borrow().get(newtype) else {
            return None;
        };
        let receiver = ReceiverId::of_decl(self.tysys.resolutions.defs(), def, Some(newtype));
        let owner = self.static_owner(&StaticQuery {
            required_trait,
            ..StaticQuery::of(&receiver, method_name)
        });
        let link = owner
            .receiver
            .ty
            .expect("the walk carries the head's type down");
        Some((link, owner.receiver.key))
    }

    /// The link below the newtype `receiver` its static named `method_name`
    /// belongs to. `None` where `receiver` is no newtype, where it owns the
    /// static itself, or where no link answers the name.
    pub(super) fn newtype_static_target(
        &mut self,
        receiver: &ReceiverId,
        method_name: &str,
    ) -> Option<ImplTargetKey> {
        self.newtype_static_link(receiver, method_name)
            .map(|link| link.key)
    }

    /// [`Self::newtype_static_target`], at the type the chain gives that link.
    fn newtype_static_link(
        &mut self,
        receiver: &ReceiverId,
        method_name: &str,
    ) -> Option<ReceiverId> {
        let key = &receiver.key;
        if !self.is_newtype_key(key) {
            return None;
        }
        let def = key.decl().expect("a newtype is a declaration");
        // At the instance the call knows, else the one the newtype declares: a
        // blanket whose bound holds there owns the static, and no blanket is
        // asked of a receiver without a type.
        let at = receiver.at_type(receiver.ty.or_else(|| self.declared_self_type(def)));
        let owner = self.static_owner(&StaticQuery::of(&at, method_name));
        (owner.receiver.key != *key).then_some(owner.receiver)
    }

    /// The index entry of the inherent `method_name` a call on `receiver`
    /// reaches: at the link owning the static, in the block written for the
    /// instance the call names: `receiver_args` where it inferred them, else
    /// the receiver's own. Blocks for two instances of one generic type share
    /// a key, and each declares a visibility of its own.
    pub(super) fn reached_static_entry(
        &mut self,
        receiver: &ReceiverId,
        receiver_args: &[TypeId],
        method_name: &str,
    ) -> Option<&ImplMethodEntry> {
        let owner = self
            .newtype_static_link(receiver, method_name)
            .unwrap_or_else(|| receiver.clone());
        let instance = self
            .tysys
            .receiver_declaring_args(owner.ty, receiver_args, owner.key.decl())
            .unwrap_or_default();
        self.impl_method_entries(&owner.key, method_name)
            .find(|entry| self.declaration_reaches(entry.method_id, &instance))
    }

    /// The key of the link a static named `method_name` on `receiver` belongs
    /// to: its own, unless it is a newtype inheriting the static.
    pub(super) fn static_owner_key(
        &mut self,
        receiver: &ReceiverId,
        method_name: &str,
    ) -> ImplTargetKey {
        self.newtype_static_target(receiver, method_name)
            .unwrap_or_else(|| receiver.key.clone())
    }

    /// The link of the newtype `head`'s chain that `owner` declares, and
    /// `arg_types` as [`Self::at_inherited_base`] reads them there.
    pub(super) fn at_owner_link(
        &self,
        head: Option<TypeId>,
        owner: &ImplTargetKey,
        arg_types: &[TypeId],
    ) -> (Option<TypeId>, Vec<TypeId>) {
        let table = self.tysys.type_table.borrow();
        let Some((head, ResolvedType::Newtype { def, .. })) = head.map(|ty| (ty, table.get(ty)))
        else {
            return (None, arg_types.to_vec());
        };
        let (def, link) = (*def, owner.decl());
        let link_type = table.inherited_base(head, link);
        drop(table);
        let (at_link, _) = self.at_inherited_base(Some(def), link, arg_types, None);
        (Some(link_type), at_link)
    }

    /// The arguments and the expected result of a static the newtype `newtype`
    /// inherits from the link `link` declares (the chain's end where `None`),
    /// read as that link, where the static is solved. Without a newtype, both
    /// as they are. An expected result holding a variable is left out: the
    /// call's value is the newtype, which meets the variable once it is typed,
    /// where the link's result would answer it as the base.
    pub(super) fn at_inherited_base(
        &self,
        newtype: Option<DefId>,
        link: Option<DefId>,
        arg_types: &[TypeId],
        expected: Option<TypeId>,
    ) -> (Vec<TypeId>, Option<TypeId>) {
        let Some(def) = newtype else {
            return (arg_types.to_vec(), expected);
        };
        let represent = |ty| self.tysys.represent_newtype_in_type(ty, def, link);
        let expected = expected.filter(|&t| !self.type_has_infer_hole(t));
        (
            arg_types.iter().copied().map(represent).collect(),
            expected.map(represent),
        )
    }

    /// `callee` with `from` read as `to` in each parameter and the return type.
    fn retype_callee(&self, callee: &mut StaticCallee, from: TypeId, to: TypeId) {
        for ty in callee
            .params
            .param_types
            .iter_mut()
            .chain(std::iter::once(&mut callee.return_type))
        {
            *ty = self.tysys.substitute_newtype_in_type(*ty, from, to);
        }
    }

    /// The receiver a derived method on `def` is called on by type path: the
    /// type `def` declares, a generic one at the arguments the path wrote or
    /// the call inferred, else at its own parameters. The arguments are checked
    /// against it, never chosen by.
    fn derived_receiver_type(
        &mut self,
        def: DefId,
        receiver_type: Option<TypeId>,
        receiver_args: &[TypeId],
    ) -> Option<(TypeId, DerivedAt)> {
        if self.type_lookup().declared_type_param_ids(def).is_none() {
            let receiver = receiver_type.or_else(|| self.declared_self_type(def))?;
            return Some((receiver, DerivedAt::Instance));
        }
        if !receiver_args.is_empty() {
            let receiver = self
                .tysys
                .type_table
                .borrow_mut()
                .make_generic_instance(def, receiver_args.to_vec());
            return Some((receiver, DerivedAt::Instance));
        }
        // A bare name reaches here as the declaration with no arguments.
        let written = receiver_type.filter(|&ty| {
            self.tysys
                .type_table
                .borrow()
                .nominal_type_args(ty)
                .is_some_and(|args| !args.is_empty())
        });
        match written {
            Some(receiver) => Some((receiver, DerivedAt::Instance)),
            None => Some((self.declared_self_type(def)?, DerivedAt::Declaration)),
        }
    }

    /// The generic struct or variant `key`'s declaration declares, at the
    /// `args` the call settled: the receiver an inherited default reads as
    /// `Self`.
    pub(super) fn declared_type_at(&self, key: &ImplTargetKey, args: &[TypeId]) -> Option<TypeId> {
        let def = key.decl()?;
        let params = self.type_lookup().declared_type_param_ids(def)?;
        if args.is_empty() {
            return None;
        }
        assert_eq!(params.len(), args.len(), "one argument per parameter");
        let mut table = self.tysys.type_table.borrow_mut();
        Some(table.make_generic_instance(def, args.to_vec()))
    }

    /// The generic type `key` declares at a fresh variable per parameter, each
    /// named after it, with those variables: what a receiver spelled without
    /// its arguments (`Bx::make()`) is asked at, so an impl written for any
    /// instance may answer it.
    pub(super) fn declared_type_at_variables(
        &mut self,
        key: &ImplTargetKey,
    ) -> Option<(TypeId, Vec<TypeId>)> {
        let declared = self.declared_self_type(key.decl()?)?;
        let names: Vec<String> = {
            let tt = self.tysys.type_table.borrow();
            let params = tt.nominal_type_args(declared)?;
            params.iter().map(|&param| tt.name(param)).collect()
        };
        let vars: Vec<TypeId> = names
            .iter()
            .map(|name| self.mint_infer_var_named(name))
            .collect();
        let instance = self.declared_type_at(key, &vars)?;
        Some((instance, vars))
    }

    /// The type a struct, resource, variant, enum, flags or newtype declaration
    /// `def` declares, a generic one applied to its own parameters.
    pub(super) fn declared_self_type(&mut self, def: DefId) -> Option<TypeId> {
        if let Some(newtype) = self.newtype_self_type(def) {
            return Some(newtype);
        }
        let lookup = self.type_lookup();
        let mut table = self.tysys.type_table.borrow_mut();
        let ty = match lookup.declared_type_param_ids(def) {
            Some(params) => table.make_generic_instance(def, params.to_vec()),
            None => lookup.nominal_type_of(def, &mut table),
        };
        (ty != TypeTable::UNKNOWN).then_some(ty)
    }

    /// `derived` as the qualified spelling calls it: the receiver by reference,
    /// then the method's own parameters.
    fn derived_instance_callee(
        &self,
        derived: TraitMethodMatch,
        method_name: &str,
        receiver_type: TypeId,
    ) -> StaticCallee {
        let info = derived.method_info;
        let receiver_ref = self
            .tysys
            .type_table
            .borrow_mut()
            .intern(ResolvedType::Ref(receiver_type));
        let (_, params) = MethodSignatureFacts {
            param_is_mut: info.param_is_mut,
            param_names: info.param_names,
            param_defaults: info.param_defaults,
            param_types: info.param_types,
            type_args: Vec::new(),
            self_kind: ast::SelfKind::Ref,
            defaults_module: None,
        }
        .into_dispatch_parts(receiver_ref);
        StaticCallee {
            params,
            own_params: Vec::new(),
            return_type: info.return_type,
            method_ref: StaticMethodRef::new(
                derived.impl_module_source,
                derived.impl_struct_fq.head().name(),
                method_name,
                Some(derived.trait_name),
                info.method_def,
            ),
        }
    }

    /// What a spelling no trait in scope answers says: the traits an import
    /// would enable, or nothing where no trait the caller can name supplies it.
    /// A trait private to another module is no import to suggest.
    fn out_of_scope_lookup(
        &self,
        receiver: &ReceiverId,
        out_of_scope: &[Candidate],
    ) -> StaticLookup {
        let defs = self.tysys.resolutions.defs();
        let frame = self.frame_module();
        let mut traits: Vec<DefId> = Vec::new();
        for supply in out_of_scope.iter().filter_map(|c| c.supply.as_ref()) {
            let trait_ = supply.trait_decl;
            if defs.nameable_from(trait_, frame) && !traits.contains(&trait_) {
                traits.push(trait_);
            }
        }
        if traits.is_empty() {
            return StaticLookup::NotStatic;
        }
        StaticLookup::OutOfScope {
            receiver: receiver.spelled(defs).to_string(),
            traits,
        }
    }

    /// The receiver's own declarations: inherent impls reaching `receiver_args`,
    /// a `resource`'s statics, and one it inherits along its chain.
    fn own_candidates(
        &self,
        key: &ImplTargetKey,
        method_name: &str,
        receiver_args: &[TypeId],
    ) -> Vec<Candidate> {
        let inherent = self
            .impl_method_entries(key, method_name)
            .filter(|entry| entry.inherent)
            .map(|entry| entry.method_id)
            .filter(|&method| self.declaration_reaches(method, receiver_args))
            .collect::<Vec<_>>();
        let resource_static = self
            .tysys
            .trait_env
            .resource_static(key, method_name)
            .and_then(|(name, _, decl, _)| {
                Some(self.tysys.signatures.resource_method_sig(*decl, name)?.def)
            });
        let inherited = match key {
            ImplTargetKey::Decl(def) => self
                .tysys
                .resource_instance_method(*def, method_name)
                .map(|(_, sig)| sig.def),
            _ => None,
        };
        inherent
            .into_iter()
            .chain(resource_static)
            .chain(inherited)
            .filter_map(|method_id| self.tysys.own_candidate(method_id))
            .collect()
    }

    /// The resolution for the declaration the rules picked. Its module is the
    /// block's where a trait supplies it — the body is emitted for the block,
    /// whether it wrote the body or inherited it — and the declaration's own
    /// otherwise.
    fn callee_of_candidate(
        &mut self,
        receiver: &ReceiverId,
        method_name: &str,
        candidate: &Candidate,
        (receiver_args, method_args): (&[TypeId], &[TypeId]),
    ) -> Option<StaticLookup> {
        let (receiver_key, receiver_type) = (&receiver.key, receiver.ty);
        let defs = self.tysys.resolutions.defs();
        let module = match &candidate.supply {
            Some(supply) => defs.module(supply.impl_def).clone(),
            None => defs.module(candidate.method_id).clone(),
        };
        let method_ref = StaticMethodRef::new(
            module,
            receiver.name(defs),
            method_name,
            candidate.supply.as_ref().map(|s| s.trait_name.clone()),
            Some(candidate.method_id),
        );
        match (candidate.origin, &candidate.supply) {
            // A blanket's template is written against its receiver parameter,
            // which no name at a call site reaches. The rules have done their
            // part in picking it; instantiating it at the receiver, and
            // mangling it as a blanket, is the blanket resolver's.
            (CandidateOrigin::Blanket, _) => candidate.blanket().map(StaticLookup::Blanket),
            // An inherited method is declared nowhere but the trait, so that is
            // where its signature is read from — in the trait's frame, which
            // the block's arguments fill.
            (CandidateOrigin::Inherited, Some(supply)) => {
                let method_ref = method_ref.supplied_by(supply.impl_def);
                let args = self
                    .tysys
                    .receiver_declaring_args(receiver_type, receiver_args, receiver_key.decl())
                    .unwrap_or_default();
                let receiver_type = match self.declared_type_at(receiver_key, &args) {
                    Some(at_args) => Some(at_args),
                    // A bare spelling of a generic declaration (`W::m()`) is
                    // no instance: its parameters stay open for the call to
                    // settle.
                    None if args.is_empty() => self
                        .type_declared_by(Some(receiver_key))
                        .or(receiver_type)
                        .or_else(|| primitive_receiver_type(receiver_key)),
                    None => receiver_type,
                };
                let (trait_decl, impl_def) = (supply.trait_decl, supply.impl_def);
                self.callee_of_trait_declaration(
                    trait_decl,
                    impl_def,
                    method_name,
                    method_ref,
                    receiver_type,
                    method_args,
                )
                .map(|callee| StaticLookup::Found(Box::new(callee)))
            }
            _ => self.callee_of_declaration(
                candidate.method_id,
                method_ref,
                receiver_type,
                (receiver_args, method_args),
            ),
        }
    }

    /// The resolution for a method a block inherits with the trait's default
    /// body. Its signature is written in the trait's frame, which numbers
    /// `Self` as slot 0 and the trait's own parameters after it, so the block's
    /// trait arguments follow the receiver. Reading it at the receiver alone
    /// leaves them open, and every argument then reaches every block.
    ///
    /// The defaults are the trait's and resolve where it wrote them, while the
    /// body is emitted for the block, which `method_ref` already names.
    fn callee_of_trait_declaration(
        &self,
        trait_decl: DefId,
        impl_def: DefId,
        method_name: &str,
        method_ref: StaticMethodRef,
        receiver_type: Option<TypeId>,
        method_args: &[TypeId],
    ) -> Option<StaticCallee> {
        let declaring = self.tysys.signatures.trait_sig(trait_decl)?;
        let sig = declaring.method(method_name)?.sig.clone();
        let mut params = CalleeParams::of_signature(Some(&sig));
        params.defaults_module = Some(declaring.module.clone());
        let mut return_type = sig.decl.return_type.unwrap_or(TypeTable::UNIT);
        if receiver_type.is_some() || !method_args.is_empty() {
            let frame = receiver_type
                .map(|receiver| {
                    self.tysys
                        .trait_frame_at(Some(&self.annotate_ctx), impl_def, receiver)
                })
                .unwrap_or_default();
            let instantiated = sig.instantiate_call(&self.tysys.type_table, &frame, method_args);
            params.param_types = instantiated.param_types;
            return_type = instantiated.return_type;
        }
        Some(StaticCallee {
            params,
            own_params: sig.own_params,
            return_type,
            method_ref,
        })
    }

    /// What a call about to mangle a name needs, resolved once so the identity
    /// and the return type cannot name different declarations.
    ///
    /// A spelling no trait answers and no inherent declaration either mangles
    /// without a trait segment and reaches WIR build unresolved. Where an
    /// argument was there to select and matched nothing, that is reported here
    /// rather than left to ICE there, and the caller stops.
    pub(super) fn static_trait_ref(
        &mut self,
        query: StaticQuery<'_>,
        span: Span,
    ) -> Result<StaticTraitRef, Reported> {
        let (receiver, method_name, arg_types) =
            (query.receiver, query.method_name, query.arg_types);
        let recv = StaticReceiver {
            args: query.receiver_args,
            required_trait: query.required_trait,
            ..StaticReceiver::of(receiver)
        };
        let lookup = self.resolve_static_callee(query);
        let return_type = lookup.return_type();
        let declaration = lookup
            .found()
            .and_then(|callee| callee.method_ref.method_id);
        let selected = lookup
            .found()
            .map(|callee| callee.method_ref.clone())
            .filter(|method_ref| method_ref.trait_name.is_some());
        if selected.is_none()
            && !arg_types.is_empty()
            && !self.has_inherent_static_method(&receiver.key, method_name)
            && self.report_unmatched_static_arg(recv, method_name, arg_types, span)
        {
            return Err(Reported);
        }
        let blanket = lookup.blanket();
        let (params, _) = lookup.params();
        Ok(StaticTraitRef {
            selected,
            declaration,
            return_type,
            params,
            blanket,
        })
    }

    /// Report a spelling that names a static no trait answers: several traits
    /// do, or only ones the caller has not imported. Every site that mangles a
    /// name has to consume this, or it builds a name with no trait segment and
    /// WIR resolves it to nothing.
    pub(super) fn report_unanswered_static(
        &self,
        lookup: &StaticLookup,
        method_name: &str,
        span: Span,
    ) -> bool {
        let error = match lookup {
            StaticLookup::Ambiguous(traits) => TypeError::AmbiguousTraitMethod {
                method: method_name.to_string(),
                traits: traits.clone(),
                span,
            },
            StaticLookup::OutOfScope { receiver, traits } => TypeError::TraitNotImported {
                method: method_name.to_string(),
                receiver: receiver.clone(),
                traits: {
                    let defs = self.tysys.resolutions.defs();
                    traits.iter().map(|&t| defs.name(t).to_string()).collect()
                },
                span,
            },
            StaticLookup::Tied {
                receiver,
                blocks,
                trait_args,
            } => {
                self.report_blocks_tied(blocks, trait_args, receiver, span);
                return true;
            }
            StaticLookup::Unseparated { message } => TypeError::CannotInferType {
                message: message.clone(),
                span,
            },
            StaticLookup::Found(_)
            | StaticLookup::Overloaded { .. }
            | StaticLookup::Blanket(_)
            | StaticLookup::NotStatic => {
                return false;
            }
        };
        let _ = self.emit(error);
        true
    }

    /// [`Self::report_unanswered_static`] once the arguments are elaborated,
    /// where impls they leave unseparated are reported too: nothing is left to
    /// pick one, and the call would be mangled with no trait segment.
    pub(super) fn report_unresolved_static(
        &self,
        lookup: &StaticLookup,
        method_name: &str,
        arg_types: &[TypeId],
        span: Span,
    ) -> bool {
        let StaticLookup::Overloaded { traits, .. } = lookup else {
            return self.report_unanswered_static(lookup, method_name, span);
        };
        if traits.is_empty() {
            return false;
        }
        let classes: Vec<ArgClass> = arg_types.iter().map(|&ty| self.class_of_type(ty)).collect();
        let _ = self.emit(TypeError::AmbiguousTraitArguments {
            method: method_name.to_string(),
            traits: traits.clone(),
            arguments: self.tysys.describe_arg_classes(&classes),
            form: if arg_types.is_empty() {
                OverloadedCallForm::StaticNullary
            } else {
                OverloadedCallForm::Static
            },
            span,
        });
        true
    }

    /// The rules, applied once to every candidate whatever rung produced it.
    /// Their order is the design, not an implementation detail.
    fn select_candidate(
        &self,
        mut candidates: Vec<Candidate>,
        arg_types: &[TypeId],
        declaring_args: &[TypeId],
        receiver_type: Option<TypeId>,
        expected_return: Option<TypeId>,
    ) -> Selection {
        // The receiver's own declaration shadows an inherited one.
        prefer(&mut candidates, |c| c.origin == CandidateOrigin::Own);
        // A reserved name answers only where no other declaration does.
        prefer(&mut candidates, |c| {
            !self.tysys.unavailable.contains_key(&c.method_id)
        });
        // Two traits share no contract, so a block naming the receiver does not
        // outrank another trait's blanket: only within one trait does it.
        if let Some(alternatives) = self.tysys.ambiguous_alternatives(&candidates) {
            return Selection::Ambiguous(alternatives);
        }
        prefer(&mut candidates, |c| c.origin != CandidateOrigin::Blanket);
        // The arguments pick among the declarations, read against the parameters
        // the impl declares rather than the trait it names.
        candidates.retain(|c| self.selector_admits(&c.selector, arg_types));
        if let Some(expected) = expected_return {
            self.narrow_to_expected_return(&mut candidates, expected, |c| {
                let block = match &c.supply {
                    Some(supply) => Some(supply.impl_def),
                    None => self
                        .tysys
                        .signatures
                        .method_sig(c.method_id)
                        .and_then(|sig| sig.declaring_impl),
                };
                match (block, receiver_type) {
                    (Some(block), Some(receiver)) => self.tysys.at_receiver(
                        Some(&self.annotate_ctx),
                        block,
                        receiver,
                        c.return_type,
                    ),
                    _ => c.return_type,
                }
            });
        }
        // Among what the arguments admit, the earlier origin outranks: the
        // receiver's own before a written body, a written body before an
        // inherited one.
        if let Some(best) = candidates.iter().map(|c| c.origin).min() {
            candidates.retain(|c| c.origin == best);
        }
        if let Some(tied) = self.rank_slot_leaving_impls(&mut candidates, arg_types, declaring_args)
        {
            return tied;
        }
        if candidates.len() > 1
            && let Some(receiver) = receiver_type
        {
            match self.order_among(&candidates, receiver) {
                Some(Ordered::One(Some(chosen))) => {
                    candidates.retain(|c| c.supply.as_ref().is_some_and(|s| s.impl_def == chosen));
                }
                Some(Ordered::AmbiguousBlankets(tied)) => {
                    let blocks: Vec<DefId> = tied.into_iter().flatten().collect();
                    let slots =
                        self.tysys
                            .impl_slots(&self.annotate_ctx, blocks[0], declaring_args);
                    let trait_args = self
                        .tysys
                        .type_table
                        .borrow_mut()
                        .impl_trait_args_at(blocks[0], &slots);
                    return Selection::Tied { blocks, trait_args };
                }
                // The arguments and the count below decide these: the order
                // left more than one, or named no block of its own.
                Some(
                    Ordered::One(None)
                    | Ordered::Nothing
                    | Ordered::OutOfScope { .. }
                    | Ordered::AmbiguousTraits(_)
                    | Ordered::Overloaded(_)
                    | Ordered::Duplicated(_)
                    | Ordered::Undecided(_),
                )
                | None => {}
            }
        }
        // At `!` every blanket reaches the receiver and the call traps once
        // monomorphized, whichever is instantiated: the first written serves.
        let on_never = receiver_type.is_some_and(|ty| self.tysys.type_table.borrow().is_never(ty));
        match candidates.len() {
            0 => Selection::None,
            1 => Selection::One(Box::new(candidates.remove(0))),
            _ if on_never
                && candidates
                    .iter()
                    .all(|c| c.origin == CandidateOrigin::Blanket) =>
            {
                Selection::One(Box::new(candidates.remove(0)))
            }
            _ if candidates.iter().all(|c| c.supply.is_none()) => Selection::Unseparated,
            // One trait, several impls, and no argument that separated them.
            _ => Selection::Overloaded(
                candidates
                    .iter()
                    .filter_map(|c| Some(c.supply.as_ref()?.trait_name.to_display()))
                    .collect(),
            ),
        }
    }

    /// What the order says among `candidates`, one trait's blocks the
    /// arguments left standing, as it says for the method form: an impl for
    /// one instantiation over one for the head, a non-variadic impl over a
    /// variadic one, and two head impls tied.
    fn order_among(&self, candidates: &[Candidate], receiver: TypeId) -> Option<Ordered> {
        let trait_decl = candidates[0].supply.as_ref()?.trait_decl;
        if candidates
            .iter()
            .any(|c| c.supply.as_ref().is_none_or(|s| s.trait_decl != trait_decl))
        {
            return None;
        }
        let (pointee, through_ref) = match self.tysys.type_table.borrow().get(receiver) {
            ResolvedType::Ref(inner) => (*inner, Some(false)),
            ResolvedType::MutRef(inner) => (*inner, Some(true)),
            _ => (receiver, None),
        };
        let method = self.tysys.resolutions.defs().name(candidates[0].method_id);
        let bridge = self.tysys.solver.as_ref()?.borrow();
        let (ordered, commitment) = bridge.select(
            &self.tysys,
            &self.annotate_ctx,
            self.frame_module(),
            pointee,
            through_ref,
            method,
            Some(trait_decl),
            &[],
        )?;
        if let Some(commitment) = commitment {
            self.infer_holes.require(Obligation::Selection(commitment));
        }
        Some(ordered)
    }

    /// The rule a method call's selection applies, over the static
    /// `candidates` the arguments admit, once their types are known: an impl
    /// writing the trait's arguments defines the function the call names and
    /// one leaving a slot to the call only covers it, and of the latter only
    /// those whose bounds hold where the arguments settle the slots reach it.
    /// Several still reaching it are the tie returned.
    fn rank_slot_leaving_impls(
        &self,
        candidates: &mut Vec<Candidate>,
        arg_types: &[TypeId],
        declaring_args: &[TypeId],
    ) -> Option<Selection> {
        let leaves_slot = |c: &Candidate| {
            c.supply.as_ref().is_some_and(|s| {
                self.tysys
                    .type_table
                    .borrow()
                    .impl_trait_sets_params(s.impl_def)
            })
        };
        let settled_by_args = |c: &Candidate| match &c.selector {
            Selector::Params(params) => params.len() <= arg_types.len(),
            Selector::Absent => true,
            Selector::Blanket(_) => false,
        };
        if !candidates.iter().any(leaves_slot) || !candidates.iter().all(settled_by_args) {
            return None;
        }
        prefer(candidates, |c| !leaves_slot(c));
        if candidates.len() < 2 || !candidates.iter().all(leaves_slot) {
            return None;
        }
        let blocks: Vec<DefId> = candidates
            .iter()
            .map(|c| {
                c.supply
                    .as_ref()
                    .expect("a slot-leaving candidate")
                    .impl_def
            })
            .collect();
        let settled: Vec<TypeArgMap> = candidates
            .iter()
            .zip(&blocks)
            .map(|(c, &block)| {
                let mut slots = self
                    .tysys
                    .impl_slots(&self.annotate_ctx, block, declaring_args);
                if let Selector::Params(params) = &c.selector {
                    self.tysys
                        .type_table
                        .borrow_mut()
                        .bind_each_into(params, arg_types, &mut slots);
                }
                slots
            })
            .collect();
        let mut reaching: Vec<usize> = (0..candidates.len()).collect();
        narrow_to_reaching(&mut reaching, |&i| {
            self.slot_bounds_hold(blocks[i], &settled[i])
        });
        if let [first, _, ..] = reaching.as_slice() {
            let trait_args = self
                .tysys
                .type_table
                .borrow_mut()
                .impl_trait_args_at(blocks[*first], &settled[*first]);
            return Some(Selection::Tied {
                blocks: reaching.iter().map(|&i| blocks[i]).collect(),
                trait_args,
            });
        }
        let kept = candidates.swap_remove(reaching[0]);
        *candidates = vec![kept];
        None
    }

    /// Whether the arguments reach these parameters, each against the one it is
    /// written for. A call supplying fewer than the declaration takes is checked
    /// as far as it goes: the rest are defaults, and arity is the call site's.
    ///
    /// [`Elaborator::class_admits`] answers per parameter, so an open slot, an
    /// unresolved parameter and `&mut T` against `&T` mean here what they mean
    /// to every other argument check.
    fn selector_admits(&self, selector: &Selector, args: &[TypeId]) -> bool {
        match selector {
            Selector::Absent => true,
            // A blanket parameter written against the receiver parameter is a
            // type only once the blanket is instantiated, so it admits here.
            Selector::Blanket(params) => params.iter().zip(args).all(|(&param, &arg)| {
                self.tysys.type_table.borrow().contains_type_param(param)
                    || self.class_admits(param, &ArgClass::Exact(arg))
            }),
            Selector::Params(params) => params
                .iter()
                .zip(args)
                .all(|(&param, &arg)| self.class_admits(param, &ArgClass::Exact(arg))),
        }
    }

    /// The resolution for a name several declarations answer to, which only an
    /// argument separates. No list comes with it, and the return type only
    /// where every candidate agrees.
    fn overloaded_callee(
        &self,
        key: &ImplTargetKey,
        method_name: &str,
        traits: Vec<String>,
    ) -> StaticLookup {
        let mut returns = self
            .qualified_method_decl_ids(key, method_name)
            .filter_map(|def| self.tysys.signatures.method_sig(def))
            .map(|sig| sig.decl.return_type.unwrap_or(TypeTable::UNIT));
        let agreed = returns
            .next()
            .filter(|&first| returns.all(|r| r == first))
            .unwrap_or(TypeTable::UNKNOWN);
        StaticLookup::Overloaded {
            return_type: agreed,
            traits,
        }
    }

    /// The report for the receiver's own blocks that nothing told apart: the
    /// receiver's arguments `declaring_args` leaves open are what would.
    fn unseparated_lookup(
        &self,
        receiver: &ReceiverId,
        method_name: &str,
        declaring_args: &[TypeId],
    ) -> StaticLookup {
        let params = receiver
            .key
            .decl()
            .and_then(|def| self.type_lookup().declared_generic_params(def))
            .unwrap_or_default();
        let scope = self.scope_type_param_ids();
        let names: Vec<String> = params
            .iter()
            .enumerate()
            .filter(|&(i, _)| {
                declaring_args
                    .get(i)
                    .is_none_or(|&arg| self.slot_unanswered(arg, &scope))
            })
            .map(|(_, param)| param.name.clone())
            .collect();
        // Blocks no argument of the receiver tells apart declare the name twice
        // at one instance, which is reported where they are declared.
        if names.is_empty() {
            assert!(
                self.logger.has_errors(),
                "two inherent blocks reaching one instance are reported where declared"
            );
            return self.overloaded_callee(&receiver.key, method_name, Vec::new());
        }
        let head = receiver.spelled(self.tysys.resolutions.defs());
        StaticLookup::Unseparated {
            message: TypeError::receiver_args_uninferred_message(&names, head, method_name),
        }
    }

    /// Every declaration the receiver's trait blocks supply for `method_name`,
    /// in the order the blocks were written — the body a block writes, else the
    /// trait's default where it left one. Facts only: what to do with several
    /// is [`Self::select_candidate`]'s.
    fn trait_candidates(
        &self,
        receiver: &ReceiverId,
        method_name: &str,
        receiver_args: &[TypeId],
    ) -> Vec<Candidate> {
        self.trait_impls_for_receiver(receiver, receiver_args)
            .into_iter()
            .filter_map(|impl_def| {
                let header = &self.tysys.trait_env.impl_headers[&impl_def];
                let trait_name = self
                    .tysys
                    .trait_env
                    .fq_trait_of_impl(header, &self.tysys.resolutions)?;
                let trait_decl = self.tysys.signatures.impl_trait(impl_def)?;
                let offer =
                    self.tysys
                        .impl_static_offer(header, impl_def, trait_decl, method_name)?;
                Some(Candidate {
                    supply: Some(TraitSupply {
                        impl_def,
                        trait_decl,
                        trait_name,
                    }),
                    method_id: offer.method_id,
                    origin: offer.origin,
                    selector: offer.selector,
                    return_type: offer.return_type,
                })
            })
            .collect()
    }

    /// Every value blanket (`impl<T: Bound> Trait for T`) whose bounds hold at
    /// the receiver itself, without a newtype peel: a blanket only a newtype's
    /// base admits is the base link's. Its bucket is keyed by the receiver
    /// *parameter*, so the receiver's own never holds it and the rungs above
    /// miss it entirely.
    ///
    /// Its selector is `Blanket`: the template is written against a parameter,
    /// and instantiating it at the receiver is the blanket resolver's, not a
    /// candidate's. What the candidate is here for is the rules — which trait
    /// supplies the name, which blanket the arguments select, and that anything
    /// written for the receiver itself outranks a blanket covering it.
    fn blanket_candidates(
        &self,
        method_name: &str,
        receiver_type: Option<TypeId>,
    ) -> Vec<Candidate> {
        let Some(receiver_type) = receiver_type else {
            return Vec::new();
        };
        self.applicable_blanket_statics(receiver_type, method_name)
            .into_iter()
            .filter_map(|blanket| {
                let header = &self.tysys.trait_env.impl_headers[&blanket.def];
                let method_id = header.methods.iter().find(|m| m.name == method_name)?.def;
                let trait_decl = self.tysys.signatures.impl_trait(blanket.def)?;
                let sig = self
                    .tysys
                    .signatures
                    .method_sig(method_id)
                    .expect("the decl pass records every impl-declared method's signature");
                Some(Candidate {
                    supply: Some(TraitSupply {
                        impl_def: blanket.def,
                        trait_decl,
                        trait_name: blanket.trait_name,
                    }),
                    method_id,
                    origin: CandidateOrigin::Blanket,
                    selector: Selector::Blanket(sig.value_param_types()),
                    return_type: sig.decl.return_type.unwrap_or(TypeTable::UNIT),
                })
            })
            .collect()
    }

    /// Whether the receiver declares a `variant` case, `enum` case or `flags`
    /// member of this name, which the spelling constructs rather than calls.
    pub(super) fn declares_case_named(&self, key: &ImplTargetKey, name: &str) -> bool {
        let ImplTargetKey::Decl(def) = key else {
            return false;
        };
        let lookup = self.type_lookup();
        lookup
            .variant_cases_of(*def)
            .is_some_and(|info| info.case_named(name).is_some())
            || lookup
                .enum_cases_of(*def)
                .is_some_and(|info| info.find_case(name).is_some())
            || lookup
                .flags_members_of(*def)
                .is_some_and(|info| info.members.iter().any(|member| member.name == name))
    }

    /// The resolution for a declaration already picked: its signature, read at
    /// the receiver.
    fn callee_of_declaration(
        &self,
        def: DefId,
        method_ref: StaticMethodRef,
        receiver_type: Option<TypeId>,
        (receiver_args, method_args): (&[TypeId], &[TypeId]),
    ) -> Option<StaticLookup> {
        // `None` falls through to the next rung: a declaration the signature table
        // does not answer for is one this rung cannot resolve.
        let sig = self.tysys.signatures.method_sig(def).cloned()?;
        let mut params = CalleeParams::of_signature(Some(&sig));
        let mut return_type = sig.decl.return_type.unwrap_or(TypeTable::UNIT);
        // The declaring slots take the receiver's arguments, never the receiver itself:
        // only a trait's frame leads with `Self` (`Stream::<u8>::new()` once broke on it).
        let args = if sig.declaring_slot_count > 0 {
            self.tysys
                .receiver_args_at_impl(receiver_type, receiver_args, sig.declaring_impl)
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        if !args.is_empty() || !method_args.is_empty() {
            let instantiated =
                self.tysys
                    .instantiate_declared_call(&self.annotate_ctx, &sig, &args, method_args);
            params.param_types = instantiated.param_types;
            return_type = instantiated.return_type;
        }
        Some(StaticLookup::Found(Box::new(StaticCallee {
            params,
            own_params: sig.own_params,
            return_type,
            method_ref,
        })))
    }
}

impl TypeSystem {
    /// What the arguments are checked against for a body the block wrote: its
    /// parameters past any receiver. A block parameter only the trait's
    /// arguments name stays a slot there, which admits by shape.
    pub(super) fn written_selector(sig: &MethodSig) -> Selector {
        let first = sig.first_value_param().min(sig.decl.param_types.len());
        match &sig.decl.param_types[first..] {
            [] => Selector::Absent,
            params => Selector::Params(params.to_vec()),
        }
    }

    /// What an `impl` block offers for `method_name`: the body it wrote, else the trait
    /// default. One walk, so the argument survey and the rules see one candidate set.
    pub(super) fn impl_static_offer(
        &self,
        header: &ImplHeader,
        impl_def: DefId,
        trait_decl: DefId,
        method_name: &str,
    ) -> Option<StaticOffer> {
        if let Some(method) = header.methods.iter().find(|m| m.name == method_name) {
            let sig = self
                .signatures
                .method_sig(method.def)
                .expect("the decl pass records every impl-declared method's signature");
            if sig.self_kind != ast::SelfKind::None {
                return None;
            }
            return Some(StaticOffer {
                method_id: method.def,
                origin: CandidateOrigin::Written,
                selector: Self::written_selector(sig),
                return_type: sig.decl.return_type.unwrap_or(TypeTable::UNIT),
            });
        }
        self.inherited_offer(trait_decl, impl_def, method_name)
    }

    /// The candidate for the trait's default body, where the block wrote none.
    fn inherited_offer(
        &self,
        trait_decl: DefId,
        impl_def: DefId,
        method_name: &str,
    ) -> Option<StaticOffer> {
        let declared = self.signatures.trait_sig(trait_decl)?.method(method_name)?;
        if !declared.is_inherited() || declared.sig.self_kind != ast::SelfKind::None {
            return None;
        }
        let instantiated =
            declared
                .sig
                .instantiate_call(&self.type_table, &self.inherited_frame(impl_def), &[]);
        Some(StaticOffer {
            method_id: declared.sig.def,
            origin: CandidateOrigin::Inherited,
            selector: match instantiated.param_types.get(
                declared
                    .sig
                    .first_value_param()
                    .min(instantiated.param_types.len())..,
            ) {
                Some([]) | None => Selector::Absent,
                Some(params) => Selector::Params(params.to_vec()),
            },
            return_type: instantiated.return_type,
        })
    }

    /// One own declaration as a candidate; `None` where no signature answers.
    /// `Absent` selector: the arguments choose among impls, and this one has none.
    fn own_candidate(&self, method_id: DefId) -> Option<Candidate> {
        let sig = self.signatures.method_sig(method_id)?;
        if sig.self_kind != ast::SelfKind::None {
            return None;
        }
        Some(Candidate {
            supply: None,
            method_id,
            origin: CandidateOrigin::Own,
            selector: Selector::Absent,
            return_type: sig.decl.return_type.unwrap_or(TypeTable::UNIT),
        })
    }

    /// The distinct traits to name when several supply one name, in the order the
    /// blocks were written; one trait implemented twice is no remedy anyone can write.
    fn ambiguous_alternatives(&self, candidates: &[Candidate]) -> Option<Vec<String>> {
        let distinct: IndexSet<DefId> = candidates
            .iter()
            .filter_map(|c| c.supply.as_ref().map(|s| s.trait_decl))
            .collect();
        (distinct.len() > 1).then(|| {
            distinct
                .into_iter()
                .map(|decl| self.resolutions.defs().name(decl).to_string())
                .collect()
        })
    }

    /// The trait's frame as block `impl_def` fills it for `receiver`: `Self`,
    /// then the block's trait arguments at the receiver's own. Without those,
    /// a default leaves them open and every argument reaches every block.
    pub(super) fn trait_frame_at(
        &self,
        ctx: Option<&Scope>,
        impl_def: DefId,
        receiver: TypeId,
    ) -> Vec<TypeId> {
        std::iter::once(receiver)
            .chain(
                self.signatures
                    .impl_sig(impl_def)
                    .trait_type_args
                    .iter()
                    .map(|&arg| self.at_receiver(ctx, impl_def, receiver, arg)),
            )
            .collect()
    }

    /// Whether block `impl_def` implements its trait at `asked` for
    /// `receiver`: its parameters bound from those arguments and the receiver,
    /// as a method call's qualified spelling binds them, its trait arguments
    /// are `asked`, a `_` in them standing for any type.
    pub(super) fn impl_answers_trait_args(
        &self,
        impl_def: DefId,
        receiver: Option<TypeId>,
        asked: &[TypeId],
    ) -> bool {
        let mut table = self.type_table.borrow_mut();
        let written = table.impl_trait_args(impl_def).to_vec();
        if written.len() != asked.len() {
            return false;
        }
        let mut slots = TypeArgMap::default();
        match receiver {
            Some(receiver) => table.bind_impl_slots_asked(impl_def, asked, receiver, &mut slots),
            None => table.bind_each_into(&written, asked, &mut slots),
        }
        // A parameter `asked` settles is the receiver's too wherever the
        // target places it: `impl<T> Mark<T> for W<List<T>>` answers
        // `Mark<String>` for `W<List<String>>` alone.
        if let Some(receiver) = receiver
            && let Some(decl) = table.impl_target_decl(impl_def)
            && let Some(held) = table.args_at_decl(receiver, decl)
            && !held.iter().any(|&arg| table.awaits_inference(arg))
        {
            let placed: Vec<TypeId> = table
                .impl_target_args(impl_def)
                .to_vec()
                .into_iter()
                .map(|arg| table.substitute_type_params(arg, &slots))
                .collect();
            if table.bind_type_params(&placed, &held).is_none() {
                return false;
            }
        }
        written.iter().zip(asked).all(|(&arg, &want)| {
            let held = table.substitute_type_params(arg, &slots);
            table.fits_written(held, want)
        })
    }

    /// `ty`, written in block `impl_def`, with each slot the block's target
    /// places taking `receiver`'s argument there. A slot the target does not
    /// place stays open. `ctx` is the frame `receiver` is spelled in, where
    /// it names one's binders.
    pub(super) fn at_receiver(
        &self,
        ctx: Option<&Scope>,
        impl_def: DefId,
        receiver: TypeId,
        ty: TypeId,
    ) -> TypeId {
        let receiver_args = {
            let table = self.type_table.borrow();
            table
                .impl_target_decl(impl_def)
                .and_then(|decl| table.args_at_decl(receiver, decl))
                .unwrap_or_default()
        };
        let slots = self.impl_slots_in(ctx, impl_def, &receiver_args);
        self.type_table
            .borrow_mut()
            .substitute_type_params(ty, &slots)
    }

    /// [`Self::trait_frame_at`] the block's own target, its parameters open as
    /// a body the block wrote leaves them.
    fn inherited_frame(&self, impl_def: DefId) -> Vec<TypeId> {
        let target = self.type_table.borrow().impl_target_whole(impl_def);
        self.trait_frame_at(None, impl_def, target)
    }

    /// The receiver's type arguments: the ones a call carries, else the ones its
    /// type holds at `decl`, the declaration whose block is asked about.
    pub(super) fn receiver_declaring_args(
        &self,
        receiver_type: Option<TypeId>,
        receiver_args: &[TypeId],
        decl: Option<DefId>,
    ) -> Option<Vec<TypeId>> {
        if !receiver_args.is_empty() {
            return Some(receiver_args.to_vec());
        }
        let ty = receiver_type?;
        let table = self.type_table.borrow();
        let args = match decl.and_then(|decl| table.args_at_decl(ty, decl)) {
            Some(args) => args,
            None => table.nominal_type_args(self.get_base_type(ty))?,
        };
        (!args.is_empty()).then_some(args)
    }

    /// [`Self::receiver_declaring_args`] at the declaration impl block
    /// `declaring_impl` targets.
    pub(super) fn receiver_args_at_impl(
        &self,
        receiver_type: Option<TypeId>,
        receiver_args: &[TypeId],
        declaring_impl: Option<DefId>,
    ) -> Option<Vec<TypeId>> {
        let decl = declaring_impl.and_then(|def| self.type_table.borrow().impl_target_decl(def));
        self.receiver_declaring_args(receiver_type, receiver_args, decl)
    }
}
