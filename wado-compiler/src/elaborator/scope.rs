//! Transient annotate-walk scope and its RAII guards.
//!
//! Rule: scope state is mutated only through the guards and `with_*`
//! helpers in this file — every entry has exactly one panic-safe restore
//! path (WEP 2026-05-26).

use std::borrow::Borrow;
use std::cell::RefCell;
use std::hash::Hash;
use std::mem::DropGuard;
use std::ops::{Deref, DerefMut};
use std::rc::Rc;
use std::sync::Arc;

use crate::ast;
use crate::compiler_host::CompilerHost;
use crate::hashmap::{IndexMap, IndexSet};
use crate::module_source::ModuleSource;
use crate::tir::{ResolvedType, TraitRef, TypeId, TypeParamId};
use crate::trait_solver::param_runs;
use crate::type_table::{DeclaredBound, DeclaredMember, DeclaredParam, TypeTable};

use super::coercion::PendingLiterals;
use super::sem::decls::PendingBounds;
use super::trait_env::{InheritedBound, ViaClause, written_binder};
use super::trait_query::SelfBinding;
use super::type_resolution::ParamSpace;
use super::types::TypeError;
use super::util;
use super::{AbstractSelections, Elaborator};
use crate::defs::DefId;
use crate::name::{FqTypeName, repeat_pack_name};
use crate::resolve::{Resolution, Resolutions};
use crate::token::Span;

/// The parameters an enclosing generic scope owns, held by identity: a pack,
/// its element and a pack mapped over it are three types of one parameter.
#[derive(Default)]
pub(super) struct ScopeParams(Vec<TypeParamId>);

impl ScopeParams {
    /// Whether `t` is a parameter or pack the scope owns.
    pub(super) fn owns(&self, table: &TypeTable, t: TypeId) -> bool {
        table
            .type_param_id(t)
            .is_some_and(|id| self.0.contains(&id))
    }

    /// Whether `t` is [owned](Self::owns), or a projection off one that is.
    pub(super) fn own_projection(&self, table: &TypeTable, t: TypeId) -> bool {
        let mut root = t;
        while let ResolvedType::AssocTypeProjection { param_id, .. } = table.get(root) {
            root = *param_id;
        }
        self.owns(table, root)
    }

    /// Whether `t` spreads a pack the scope does not own, which only the
    /// callee's own solve could answer.
    pub(super) fn spreads_foreign_pack(&self, table: &TypeTable, t: TypeId) -> bool {
        table.any_type_pack(t, &|pack| !self.owns(table, pack))
    }

    pub(super) fn ids(&self) -> &[TypeParamId] {
        &self.0
    }
}

/// A type parameter as the declaration `owner` writes it: a method's `U` and
/// its impl's `U` are two parameters, whatever a frame calls them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ParamRef {
    pub(super) owner: Option<DefId>,
    /// Where a parameter no item owns is written: a generic associated type's
    /// own, which only its family declares.
    pub(super) family_decl: Option<ast::AstId>,
    pub(super) name: String,
}

impl ParamRef {
    pub(super) fn of(owner: DefId, name: &str) -> Self {
        Self {
            owner: Some(owner),
            family_decl: None,
            name: name.to_string(),
        }
    }

    /// The parameter `param` declares.
    pub(super) fn declared(param: &ast::GenericParam, resolutions: &Resolutions) -> Self {
        Self::of_binder(param.id, &param.name, resolutions)
    }

    /// The parameter a reference site written `name` resolves to, if it
    /// resolves to one.
    pub(super) fn at_site(site: ast::AstId, name: &str, resolutions: &Resolutions) -> Option<Self> {
        match resolutions.get(site) {
            Resolution::Binder(binder) => Some(Self::of_binder(binder, name, resolutions)),
            Resolution::Def(_) | Resolution::Projection(_) | Resolution::Unresolved => None,
        }
    }

    /// The parameter written `name` at `binder`.
    pub(super) fn of_binder(binder: ast::AstId, name: &str, resolutions: &Resolutions) -> Self {
        let owner = resolutions.binder_owner(binder);
        Self {
            owner,
            family_decl: owner.is_none().then_some(binder),
            name: name.to_string(),
        }
    }

    /// `params` paired with `args`, one for one.
    pub(super) fn space(
        params: &[ast::GenericParam],
        args: &[TypeId],
        resolutions: &Resolutions,
    ) -> ParamSpace {
        params
            .iter()
            .map(|param| Self::declared(param, resolutions))
            .zip(args.iter().copied())
            .collect()
    }

    /// The parameter as a type name spells it.
    pub(super) fn binder(&self, resolutions: &Resolutions) -> FqTypeName {
        match (self.owner, self.family_decl) {
            (Some(owner), _) if resolutions.declares_pack(owner, &self.name) => {
                FqTypeName::pack_spread(resolutions.defs(), owner, &self.name)
            }
            (Some(owner), _) => FqTypeName::binder_of(resolutions.defs(), owner, &self.name),
            (None, Some(decl)) => written_binder(decl, &self.name, resolutions),
            (None, None) => unreachable!("`{}` names no item's parameter or family's", self.name),
        }
    }
}

/// A name bound in a type-parameter scope: its slot, the type it stands for,
/// and the parameter it stands in for.
#[derive(Clone, Copy, Debug)]
pub(super) struct BinderInScope {
    /// Slot in the enclosing item's parameter list.
    pub(super) index: u32,
    pub(super) type_id: TypeId,
    pub(super) origin: BinderOrigin,
    /// Declared `affine T`: an argument for it may be move-only.
    pub(super) is_affine: bool,
}

impl BinderInScope {
    /// A binder the source declares, named by its own node.
    pub(super) fn declared(index: u32, type_id: TypeId, param: &ast::GenericParam) -> Self {
        Self {
            index,
            type_id,
            origin: BinderOrigin::Written(param.id),
            is_affine: param.is_affine,
        }
    }

    /// The parameter `param` bound to a site's argument.
    pub(super) fn standing_for(index: u32, type_id: TypeId, param: &ParamRef) -> Self {
        let origin = match (param.owner, param.family_decl) {
            (Some(owner), _) => BinderOrigin::ArgForItem(owner),
            (None, Some(decl)) => BinderOrigin::ArgForFamily(decl),
            (None, None) => unreachable!("`{}` names no item's parameter or family's", param.name),
        };
        Self {
            origin,
            ..Self::undeclared(index, type_id)
        }
    }

    /// A binder `param` declares where one does, else an undeclared one.
    pub(super) fn of(index: u32, type_id: TypeId, param: Option<&ast::GenericParam>) -> Self {
        match param {
            Some(param) => Self::declared(index, type_id, param),
            None => Self::undeclared(index, type_id),
        }
    }

    /// What tells this binder from another standing for the same type: the
    /// parameter it stands in for, and its slot, since two parameters of one
    /// owner bound to a site's arguments name no declaration apart.
    pub(super) fn key(&self) -> BinderKey {
        BinderKey {
            type_id: self.type_id,
            index: self.index,
            origin: self.origin,
        }
    }

    /// Whether `other` is this same parameter bound again.
    fn stands_for_same(&self, other: &Self) -> bool {
        self.type_id == other.type_id && self.origin == other.origin
    }

    /// Whether this is the parameter written at `decl`, or stands for it.
    fn is_written_at(&self, decl: ast::AstId) -> bool {
        match self.origin {
            BinderOrigin::Written(at) | BinderOrigin::ArgForFamily(at) => at == decl,
            BinderOrigin::Undeclared | BinderOrigin::ArgForItem(_) => false,
        }
    }

    /// Whether a site's argument is bound here, for a parameter declared
    /// elsewhere.
    fn stands_in(&self) -> bool {
        match self.origin {
            BinderOrigin::ArgForItem(_) | BinderOrigin::ArgForFamily(_) => true,
            BinderOrigin::Undeclared | BinderOrigin::Written(_) => false,
        }
    }

    /// A name in scope that no parameter declares.
    pub(super) fn undeclared(index: u32, type_id: TypeId) -> Self {
        Self {
            index,
            type_id,
            origin: BinderOrigin::Undeclared,
            is_affine: false,
        }
    }
}

/// How a frame came by a binder, which tells a method's parameter from the
/// impl receiver's binder of the same letter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BinderOrigin {
    /// No parameter declares it: `Self`.
    Undeclared,
    /// The parameter written at this node.
    Written(ast::AstId),
    /// A site's argument for a parameter of this item.
    ArgForItem(DefId),
    /// A site's argument for a generic associated type's own parameter,
    /// written at this node.
    ArgForFamily(ast::AstId),
}

/// A binder's identity: see [`BinderInScope::key`]. Two parameters standing
/// for one type are two binders, each bounded by what it declares.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct BinderKey {
    type_id: TypeId,
    index: u32,
    origin: BinderOrigin,
}

/// Whose bounds answer for a type: the binder a written name reaches, or the
/// type itself, which answers to every bound in force on it.
#[derive(Clone, Copy, Debug)]
pub(super) enum BoundsOf {
    Binder(BinderKey),
    Type(TypeId),
}

impl BoundsOf {
    /// The type the bounds hold of.
    pub(super) fn base(self) -> TypeId {
        match self {
            Self::Binder(key) => key.type_id,
            Self::Type(ty) => ty,
        }
    }
}

/// One binder of a frame: see [`TraitContext::binders`].
pub(super) struct FrameBinder<'a> {
    pub(super) type_id: TypeId,
    pub(super) is_affine: bool,
    pub(super) bounds: Vec<&'a ScopedBound>,
}

/// A bound a frame carries, with the chain it came through when it was reached
/// through a supertrait clause rather than written here.
///
/// `inherited` names the trait the written bound resolved to and the clauses
/// from there down to the one that declared `bound`. `bound`'s own types are
/// written in that last trait's parameter space, so a reader resolves them
/// through the chain instead of reading them here (WEP-2026-08-12).
#[derive(Clone)]
pub(super) struct ElaboratedBound {
    pub(super) bound: ast::TraitBound,
    pub(super) inherited: Option<(DefId, Vec<ViaClause>)>,
    /// Whose `Self` this bound's written types mean.
    pub(super) self_type: BoundSelf,
    /// The [`ScopedBound::space`] of the bound this was reached from.
    pub(super) space: ParamSpace,
}

/// Whose `Self` a bound's written types mean. The two cases are not the same
/// type, so a reader that supplies one for the other resolves a projection off
/// the wrong receiver (#2112).
#[derive(Clone, Copy, Debug)]
pub(super) enum BoundSelf {
    /// The frame that wrote the bound; `None` where that frame binds no `Self`.
    Frame(Option<SelfBinding>),
    /// The type being bounded, as the trait that wrote the bound sees it. A
    /// supertrait clause and a declared parameter default are both written in
    /// a trait's own space, where `Self` is whichever type the bound is
    /// standing on, and `Self::Item` is that trait's `Item`.
    Bounded { writer: DefId },
}

impl BoundSelf {
    /// The `Self` to resolve under, for a bound standing on `bounded`.
    pub(super) fn at(self, bounded: TypeId) -> Option<SelfBinding> {
        match self {
            Self::Frame(binding) => binding,
            Self::Bounded { writer } => Some(SelfBinding::of_static(bounded, Some(writer))),
        }
    }
}

/// What `Self::X` names in a frame: the bindings resolved so far, and the
/// impl whose bindings are being resolved, so one naming a sibling written
/// after it (`type Ints = Self::Buf<i32>;` before `type Buf<E>`) resolves that
/// one first. One value, so a frame leaving them behind leaves both.
#[derive(Clone, Default)]
pub(super) struct AssocBindings {
    pub(super) resolved: IndexMap<String, TypeId>,
    pub(super) pending: Option<Rc<ImplBindings>>,
    /// What the impl binds, while the header its bindings are read under
    /// resolves: a name with no answer yet.
    pub(super) awaiting_header: Vec<String>,
}

impl AssocBindings {
    /// Forget every binding, resolved or not.
    pub(super) fn clear(&mut self) {
        *self = Self::default();
    }

    /// Whether the impl binds `name`, resolved or not yet.
    pub(super) fn binds(&self, name: &str) -> bool {
        self.resolved.contains_key(name)
            || self.awaiting_header.iter().any(|n| n == name)
            || self
                .pending
                .as_ref()
                .is_some_and(|pending| pending.bindings.iter().any(|b| b.name == name))
    }
}

/// An impl's associated-type bindings and where they are read; see
/// [`AssocBindings::pending`].
pub(super) struct ImplBindings {
    /// The impl block they are written in.
    pub(super) impl_id: ast::AstId,
    pub(super) site: Option<(DefId, FamilySite)>,
    /// The impl's frame, its bindings left out, which each binding is
    /// resolved in.
    pub(super) frame: TraitContext,
    pub(super) bindings: Vec<ast::AssociatedTypeBinding>,
    /// What each is bound to once resolved, shared by every scope the
    /// resolution nests, which each restore their own frame on leaving.
    pub(super) resolved: RefCell<IndexMap<String, TypeId>>,
}

/// Where a generic associated type's declaration is read: the type standing
/// for the trait's `Self`, and the arguments its parameters take there, one
/// per type parameter. `None` for a binding a type supplies, which is read
/// where its impl stands and names no instantiation here.
#[derive(Clone, Debug)]
pub(super) struct FamilySite {
    pub(super) base: TypeId,
    pub(super) trait_args: Option<Vec<TypeId>>,
}

<<<<<<< HEAD
/// A bound resolved where it is read: the trait, and what it says of the
/// trait's associated types (`Source<Item = i32>`, `Source<Item: Ord>`).
#[derive(Clone, Debug)]
pub(super) struct ResolvedBound {
    pub(super) trait_: FqTraitName,
    pub(super) members: Vec<DeclaredMember<TypeId, Self>>,
}

impl ResolvedBound {
    /// `bound` with its traits named as `table` names them.
    fn named(table: &TypeTable, bound: &DeclaredBound) -> Self {
        let members = (bound.members.iter())
            .map(|member| {
                member.read_in(
                    &mut (),
                    |(), &ty| ty,
                    |(), bound| Some(Self::named(table, bound)),
                )
            })
            .collect();
        Self {
            trait_: table.trait_ref_name(&bound.trait_),
            members,
        }
    }
}

||||||| 4d0464ba83c
/// A bound resolved where it is read: the trait, and the type each of its
/// associated types is pinned to (`Source<Item = i32>`).
#[derive(Clone, Debug)]
pub(super) struct ResolvedBound {
    pub(super) trait_: FqTraitName,
    pub(super) pins: Vec<(String, TypeId)>,
}

=======
>>>>>>> origin/main
/// A bound together with what `Self` means where it was written, which is not
/// the frame of whatever later reads it (#2112).
#[derive(Clone, Debug)]
pub(super) struct ScopedBound {
    pub(super) bound: ast::TraitBound,
    /// What `Self` meant where the bound was written. `None` in a frame that
    /// binds none, where a `Self`-rooted spelling is rejected at the declaration.
    pub(super) self_binding: Option<SelfBinding>,
    /// Names the bound's written types read that the frame reading it does
    /// not bind: on a projection's declared bound, its trait's and its
    /// family's parameters, at the arguments the projection gives them. Bound
    /// for the bound's own types alone ([`Elaborator::in_bound_frame`]), so a
    /// frame's parameter of the same name is untouched elsewhere.
    pub(super) space: ParamSpace,
    /// The bound as types, which is how the solver reads it. `None` until the
    /// frame carrying it is complete ([`Elaborator::resolve_frame_bounds`]),
    /// and for one naming no trait, which is reported where it is written.
    pub(super) resolved: Option<DeclaredBound>,
}

impl ScopedBound {
    pub(super) fn new(bound: ast::TraitBound, self_binding: Option<SelfBinding>) -> Self {
        Self {
            bound,
            self_binding,
            space: ParamSpace::new(),
            resolved: None,
        }
    }

    /// This bound with its written types read in `space`.
    pub(super) fn in_space(self, space: ParamSpace) -> Self {
        Self { space, ..self }
    }

    /// What `param` declares, pinned to one frame's `Self`. An `fn` bound is left
    /// out: it is realised in the parameter's own type, so nothing reaches it
    /// through a trait name, which is the only way a binder's bounds are read.
    pub(super) fn pin_declared(
        param: &ast::GenericParam,
        self_binding: Option<SelfBinding>,
    ) -> Vec<Self> {
        Self::pin_all(&param.real_bounds(), self_binding)
    }

    /// Pin every bound in `bounds` to one frame's `Self`.
    pub(super) fn pin_all(
        bounds: &[ast::TraitBound],
        self_binding: Option<SelfBinding>,
    ) -> Vec<Self> {
        bounds
            .iter()
            .cloned()
            .map(|bound| Self::new(bound, self_binding))
            .collect()
    }

    /// Whose `Self` this bound's written types mean. A bound written at a frame
    /// means that frame, never the type it is standing on.
    pub(super) fn scope(&self) -> BoundSelf {
        BoundSelf::Frame(self.self_binding)
    }
}

impl Borrow<ast::TraitBound> for ScopedBound {
    fn borrow(&self) -> &ast::TraitBound {
        &self.bound
    }
}

impl Deref for ScopedBound {
    type Target = ast::TraitBound;

    fn deref(&self) -> &ast::TraitBound {
        &self.bound
    }
}

/// A trait declaration's own parameter, as the site supplying its argument
/// sees it.
pub(super) struct TraitParamFromImpl<'p, 'a, A> {
    pub(super) param: &'p ast::GenericParam,
    /// What the site wrote at this parameter's argument position, `None` where
    /// it wrote none, and for a pack, which takes a run instead. What a
    /// missing argument means is the caller's: a default to expand, or a
    /// parameter to leave alone.
    pub(super) arg: Option<&'a A>,
    /// For a pack, the run of arguments it takes: every argument the scalar
    /// parameters around it leave over, none included.
    pub(super) run: &'a [A],
    /// The slot the parameter occupies in the trait's own numbering, counted
    /// from 1 since slot 0 is the trait's `Self`.
    pub(super) slot: u32,
}

impl<'a> TraitParamFromImpl<'_, 'a, ast::Type> {
    /// What the site wrote for the parameter, a pack's run as one tuple.
    pub(super) fn written(&self) -> Option<std::borrow::Cow<'a, ast::Type>> {
        match self.arg {
            Some(arg) => Some(std::borrow::Cow::Borrowed(arg)),
            None if self.param.is_pack => {
                Some(std::borrow::Cow::Owned(ast::Type::Tuple(self.run.to_vec())))
            }
            None => None,
        }
    }
}

impl TraitParamFromImpl<'_, '_, TypeId> {
    /// What the site wrote for the parameter, a pack's run as one tuple.
    pub(super) fn written(&self, table: &RefCell<TypeTable>) -> Option<TypeId> {
        match self.arg {
            Some(&arg) => Some(arg),
            None if self.param.is_pack => Some(table.borrow_mut().make_tuple(self.run.to_vec())),
            None => None,
        }
    }
}

/// Each parameter of a trait declaration with the argument a site wrote for
/// it, and both its numberings. A trait's arguments are written flat, so a
/// pack takes the run its scalar neighbours leave over.
pub(super) fn trait_params_from_impl<'p, 'a, A>(
    params: &'p [ast::GenericParam],
    args: &'a [A],
) -> Vec<TraitParamFromImpl<'p, 'a, A>> {
    let real: Vec<&ast::GenericParam> = params
        .iter()
        .filter(|param| param.is_real_type_param())
        .collect();
    let runs = param_runs(args.len(), real.len(), real.iter().position(|p| p.is_pack));
    real.into_iter()
        .zip(runs)
        .zip(1..)
        .map(|((param, run), slot)| {
            let run = &args[run];
            TraitParamFromImpl {
                param,
                arg: if param.is_pack { None } else { run.first() },
                run: if param.is_pack { run } else { &[] },
                slot,
            }
        })
        .collect()
}

/// The node in `params` that declares `name`, when one does. The caller picks
/// the list, since only it knows which item bound the name (#1932).
pub(super) fn param_decl<'p>(
    params: &'p [ast::GenericParam],
    name: &str,
) -> Option<&'p ast::GenericParam> {
    params.iter().find(|p| p.name == name)
}

/// Mutable trait resolution context scoped to the current resolution site.
///
/// Groups all state that changes when entering/leaving generic scopes
/// (impl blocks, trait method lookups, etc). Use
/// [`Elaborator::enter_inherited_type_param_scope`] to mutate this safely
/// with RAII restore on drop.
#[derive(Clone, Default)]
pub(super) struct TraitContext {
    /// Type parameters currently in scope. Set when resolving generic structs,
    /// functions, or impl blocks.
    pub(super) type_params: IndexMap<String, BinderInScope>,
    /// The binders a method's parameter of the same name shadowed. No name
    /// reaches one, but the body still holds values of it, through `self`.
    pub(super) shadowed: Vec<(String, BinderInScope)>,
    /// Trait bounds in force, by the type they hold of, each with the binder
    /// that brought it and the `Self` its written types mean. Used for
    /// resolving trait methods on type params (e.g., `T.cmp()` when T: Ord).
    /// A bound is a fact about the type, not the name: a method's `T`
    /// shadowing its impl's leaves values of the impl's `T`, which still
    /// answer to its bounds.
    bounds: IndexMap<TypeId, Vec<(BinderKey, ScopedBound)>>,
    /// Associated type bindings in scope (`Self::Name` → resolved type).
    /// Set when resolving trait implementations.
    pub(super) assoc_type_bindings: AssocBindings,
    /// Bounds a binder in scope carries already resolved where the frame
    /// stands, by its identity: a generic associated type's parameter's, and
    /// a trait method's parameter's read at an impl.
    pub(super) resolved_bounds: IndexMap<TypeId, Vec<DeclaredBound>>,
    /// Current `Self` type in scope (the type being implemented in an impl block).
    pub(super) self_type: Option<TypeId>,
    /// The trait `Self` is being elaborated against — the trait an `impl` block
    /// names. Qualifies `Self::Assoc` when `Self` is a concrete type, where
    /// there is no `Self` bound to read the declaring trait off.
    pub(super) self_trait: Option<DefId>,
    /// The arguments the impl block under walk writes for [`Self::self_trait`]:
    /// what that trait's parameters are where a default body's bound names
    /// them.
    pub(super) self_trait_args: Vec<TypeId>,
    /// Set while the body under walk is a trait's default body, written
    /// against the trait's `Self` rather than this concrete one: what each
    /// of its calls selected through a declared bound, by the call's node.
    /// See [`Elaborator::abstract_selections`].
    pub(super) abstract_selections: Option<Rc<AbstractSelections>>,
}

impl TraitContext {
    /// The binders in scope declared `affine T`, which a body treats as
    /// move-only. A binder is its type, not its name: a method's `T` is not
    /// the impl's `T` it shadows.
    pub(super) fn affine_params(&self) -> Vec<TypeId> {
        self.binders()
            .into_iter()
            .filter(|binder| binder.is_affine)
            .map(|binder| binder.type_id)
            .collect()
    }

    /// Every type the frame's binders stand for, a shadowed binder's included,
    /// each once with the bounds every binder standing for it carries. A
    /// callee's parameter bound to the caller's `K` under the letter `K`
    /// stands for that same type, not a second one shadowing it.
    pub(super) fn binders(&self) -> Vec<FrameBinder<'_>> {
        let mut binders: IndexMap<TypeId, FrameBinder<'_>> = IndexMap::default();
        for binder in self.every_binder() {
            let held = binders
                .entry(binder.type_id)
                .or_insert_with(|| FrameBinder {
                    type_id: binder.type_id,
                    is_affine: false,
                    bounds: self.type_bounds(binder.type_id).collect(),
                });
            held.is_affine |= binder.is_affine;
        }
        binders.into_values().collect()
    }

    /// Every binder the frame holds, named or shadowed.
    fn every_binder(&self) -> impl Iterator<Item = &BinderInScope> {
        self.type_params
            .values()
            .chain(self.shadowed.iter().map(|(_, binder)| binder))
    }

    /// The binder the parameter written at `decl` declares, shadowed or not.
    pub(super) fn binder_declared_by(&self, decl: ast::AstId) -> Option<&BinderInScope> {
        self.every_binder()
            .find(|binder| binder.is_written_at(decl))
    }

    /// Whether every binder is the frame's own, none standing for a parameter
    /// at a site's argument.
    pub(super) fn stands_on_its_own(&self) -> bool {
        !self.every_binder().any(BinderInScope::stands_in)
    }

    /// The binder whose type is `type_id`, shadowed or not.
    pub(super) fn binder(&self, type_id: TypeId) -> Option<&BinderInScope> {
        self.every_binder().find(|binder| binder.type_id == type_id)
    }

    /// Every bound in force on `ty`, a written bound two binders brought held
    /// once.
    fn type_bounds(&self, ty: TypeId) -> impl Iterator<Item = &ScopedBound> {
        let held = self.bounds.get(&ty).map_or(&[][..], Vec::as_slice);
        held.iter()
            .enumerate()
            .filter(|(i, (_, bound))| {
                !held[..*i]
                    .iter()
                    .any(|(_, earlier)| earlier.bound.id == bound.bound.id)
            })
            .map(|(_, (_, bound))| bound)
    }

    /// What the binder `key` names declares: the bounds it brought, or, for a
    /// binder that brought none, those of the type it names, bounded where it
    /// is declared.
    pub(super) fn binder_bounds(&self, key: BinderKey) -> Vec<ScopedBound> {
        let held = self.bounds.get(&key.type_id).map_or(&[][..], Vec::as_slice);
        let own: Vec<ScopedBound> = held
            .iter()
            .filter(|(by, _)| *by == key)
            .map(|(_, bound)| bound.clone())
            .collect();
        if own.is_empty() {
            return self.type_bounds(key.type_id).cloned().collect();
        }
        own
    }

    /// The bounds the binder the written name `name` reaches carries.
    pub(super) fn bounds_named(&self, name: &str) -> Vec<ScopedBound> {
        self.type_params
            .get(name)
            .map_or_else(Vec::new, |binder| self.binder_bounds(binder.key()))
    }

    /// The bounds `of` names.
    pub(super) fn bounds(&self, table: &TypeTable, of: BoundsOf) -> Vec<ScopedBound> {
        match of {
            BoundsOf::Binder(key) => self.binder_bounds(key),
            BoundsOf::Type(ty) => self
                .type_bounds(self.bounded_type(table, ty))
                .cloned()
                .collect(),
        }
    }

    /// The type `ty`'s bounds are held under: `ty`, or the pack a binder in
    /// the frame stands for whose element placeholder `ty` is, since a pack's
    /// bound holds of each member.
    pub(super) fn bounded_type(&self, table: &TypeTable, ty: TypeId) -> TypeId {
        if self.bounds.contains_key(&ty) {
            return ty;
        }
        let Some(param) = util::bound_param(table, ty) else {
            return ty;
        };
        let pack = self
            .every_binder()
            .map(|binder| binder.type_id)
            .find(|&binder| table.type_param_id(binder) == Some(param));
        pack.unwrap_or(ty)
    }

    /// Whether any binder in scope carries a bound.
    pub(super) fn has_bounds(&self) -> bool {
        self.every_binder()
            .any(|binder| self.bounds.contains_key(&binder.type_id))
    }

    /// Put `bounds` in force on `binder`'s type, brought by `binder`. A
    /// written bound it already brought is read again where this frame reads
    /// it, so it takes the new reading rather than holding twice.
    pub(super) fn add_bounds_on(&mut self, binder: &BinderInScope, bounds: Vec<ScopedBound>) {
        if bounds.is_empty() {
            return;
        }
        let key = binder.key();
        let held = self.bounds.entry(key.type_id).or_default();
        for bound in bounds {
            match held
                .iter_mut()
                .find(|(by, other)| *by == key && other.bound.id == bound.bound.id)
            {
                Some((_, other)) => *other = bound,
                None => held.push((key, bound)),
            }
        }
    }

    /// Put `bounds` in force on the binder `name` reaches.
    pub(super) fn add_bounds(&mut self, name: &str, bounds: Vec<ScopedBound>) {
        let binder = self.type_params[name];
        self.add_bounds_on(&binder, bounds);
    }

    /// Each bound in force that names a trait and is not resolved yet, with
    /// the binder that brought it.
    fn unresolved_bounds(&self) -> Vec<(BinderKey, ScopedBound)> {
        self.bounds
            .values()
            .flatten()
            .filter(|(_, scoped)| scoped.resolved.is_none() && scoped.bound.names_a_trait())
            .cloned()
            .collect()
    }

    /// Have the bound `by` brought, written at `site`, carry `resolved`.
    /// Another binder standing for the same type keeps its own reading.
    fn give_resolved(&mut self, by: BinderKey, site: ast::AstId, resolved: &DeclaredBound) {
        for (key, scoped) in self.bounds.get_mut(&by.type_id).into_iter().flatten() {
            if *key == by && scoped.bound.id == site {
                scoped.resolved = Some(resolved.clone());
            }
        }
    }

    /// Drop every bound, for a frame naming its own parameters.
    pub(super) fn clear_bounds(&mut self) {
        self.bounds.clear();
    }

    /// The binder standing for the parameter the reference `site`, written
    /// `name`, resolves to: the one declared there, or one bound to a site's
    /// argument for it. Shadowed or not, the latest frame binding it wins, and
    /// a site resolving to no parameter has none.
    pub(super) fn binder_at(
        &self,
        resolutions: &Resolutions,
        site: ast::AstId,
        name: &str,
    ) -> Option<&BinderInScope> {
        let Resolution::Binder(decl) = resolutions.get(site) else {
            return None;
        };
        self.binder_declared_at(resolutions, decl, name)
    }

    /// The binder the name written at `site` reaches, whether the site names
    /// it or projects through it (`name::Assoc`), as [`Self::binder_at`] finds
    /// one.
    pub(super) fn binder_reached_at(
        &self,
        resolutions: &Resolutions,
        site: ast::AstId,
        name: &str,
    ) -> Option<&BinderInScope> {
        match resolutions.get(site) {
            Resolution::Binder(decl) | Resolution::Projection(decl) => {
                self.binder_declared_at(resolutions, decl, name)
            }
            Resolution::Def(_) | Resolution::Unresolved => None,
        }
    }

    /// The binder of the pack a signature minted for the `[..element]` written
    /// at `site`, where `element` names no pack.
    pub(super) fn repeat_pack(
        &self,
        resolutions: &Resolutions,
        site: ast::AstId,
        element: &str,
    ) -> Option<&BinderInScope> {
        let pack = resolutions.repeat_pack(site)?;
        self.binder_declared_at(resolutions, pack, &repeat_pack_name(element))
    }

    /// The binder standing for `param`, as [`Self::binder_at`] finds one.
    pub(super) fn binder_of(
        &self,
        resolutions: &Resolutions,
        param: &ast::GenericParam,
    ) -> Option<&BinderInScope> {
        self.binder_declared_at(resolutions, param.id, &param.name)
    }

    fn binder_declared_at(
        &self,
        resolutions: &Resolutions,
        decl: ast::AstId,
        name: &str,
    ) -> Option<&BinderInScope> {
        let owner = resolutions.binder_owner(decl);
        let shadowed = self
            .shadowed
            .iter()
            .rev()
            .filter(|(shadowed, _)| shadowed == name)
            .map(|(_, binder)| binder);
        self.type_params
            .get(name)
            .into_iter()
            .chain(shadowed)
            .find(|binder| {
                binder.is_written_at(decl)
                    || owner.is_some_and(|owner| binder.origin == BinderOrigin::ArgForItem(owner))
            })
    }

    /// Bind `name` to `binder`, keeping the binder it shadows.
    ///
    /// A binder of the type the name already reaches is a second parameter
    /// standing for that type: a callee's `K` bound to the caller's `K`. Both
    /// stay reachable by identity, each with its own bounds.
    pub(super) fn bind(&mut self, name: &str, binder: BinderInScope) {
        let Some(held) = self.type_params.insert(name.to_string(), binder) else {
            return;
        };
        if held.stands_for_same(&binder) {
            return;
        }
        self.shadowed.push((name.to_string(), held));
    }

    /// Unbind every type parameter, for a frame naming its own. The bounds
    /// stay with their binders, so binding one again restores what it carries.
    pub(super) fn clear_binders(&mut self) {
        self.type_params.clear();
        self.shadowed.clear();
    }
}

/// Everything [`Elaborator::set_self_binding`] installs, so a scoped install
/// takes and restores what `Self` means as one.
pub(super) struct SelfFrame {
    assoc_type_bindings: AssocBindings,
    self_type: Option<TypeId>,
    self_trait: Option<DefId>,
    self_trait_args: Vec<TypeId>,
    abstract_selections: Option<Rc<AbstractSelections>>,
}

/// One open `type_implements_trait` question.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(super) struct TraitCheckFrame {
    pub(super) type_id: TypeId,
    pub(super) trait_: DefId,
    /// The arguments the asking bound wrote. Part of the key: the same trait
    /// at two instantiations is two questions.
    pub(super) wanted: Vec<FqTypeName>,
}

/// Per-function annotate-time scope, bundled so queries take one `&Scope`.
/// Every field is walk-local, so none of it belongs on the shared `TypeSystem`.
#[derive(Default)]
pub(super) struct Scope {
    pub(super) trait_ctx: TraitContext,
    /// The `(type, trait)` questions open above the current one.
    pub(super) trait_check_stack: RefCell<Vec<TraitCheckFrame>>,
    /// The module that wrote the AST being resolved, while that is not this
    /// one — a default expression taken at a site in another module. Names in
    /// it resolve in their author's module, so this replaces the walk's own
    /// frame rather than being tried alongside it (WEP 2026-04-11).
    pub(super) resolving_home: Option<ModuleSource>,
    /// While set, use→def edges are dropped: a speculative walk choosing
    /// among overloads leaves no trace, and the real walk records them.
    pub(super) suppress_reference_recording: bool,
    /// Set while a trait's default body is walked as its author wrote it: each
    /// method call a declared bound alone answers records its selection, the
    /// table [`TraitContext::abstract_selections`] later reads.
    pub(super) abstract_selections: Option<AbstractSelections>,
    /// The `(base, assoc)` pairs whose binding is being resolved right now.
    /// Two assoc types bounded through each other have no fixpoint.
    pub(super) assoc_binding_stack: IndexSet<(TypeId, String)>,
    /// The associated types whose signature is being built right now, since
    /// two may each bound the other.
    pub(super) assoc_sig_stack: IndexSet<(DefId, String)>,
    /// The impl bindings being resolved right now, since two may name each
    /// other.
    pub(super) impl_binding_stack: IndexSet<(ast::AstId, String)>,
    /// The binders whose bound closure is being built right now, since
    /// `T: Uses<T::Item>` asks for it again while it is built.
    pub(super) bound_closure_stack: IndexSet<TypeId>,
    /// The bounds, by the type they bound and the trait they name, whose
    /// arguments are being read right now, since `T: Conv<T::Out>` asks for
    /// them again while they are read.
    pub(super) bound_args_stack: IndexSet<(TypeId, DefId)>,
    /// The bounds being resolved ([`Elaborator::resolve_frame_bounds`]), by
    /// the type each holds of and where it is written: a bound naming its own
    /// family enters that family's frame again.
    pub(super) resolving_bounds: IndexSet<(TypeId, ast::AstId)>,
    /// The projections, by base and associated type, being checked for
    /// ambiguity right now, since telling two bounds apart reads arguments
    /// that may project the same name.
    pub(super) ambiguity_stack: IndexSet<(TypeId, String)>,
    /// The numeric literals the arguments being resolved hold at one of their
    /// call's open variables, one entry per call nested in another's argument,
    /// innermost last. See [`PendingLiterals`].
    pub(super) pending_literals: Vec<PendingLiterals>,
    /// Set while what answers the bounds the types resolved meanwhile owe is
    /// not yet in place. See [`Elaborator::holding_bounds`].
    pub(super) held_bounds: Option<Vec<PendingBounds>>,
    /// The `?` operand, while it is the expression being resolved. What `?`
    /// expects of it names the function's error type, which `?` converts
    /// into rather than requires, so its call hints no closure argument.
    pub(super) question_mark_operand: Option<ast::AstId>,
}

impl Scope {
    /// Take what `Self` means here, leaving the frame bound to nothing.
    fn take_self_frame(&mut self) -> SelfFrame {
        SelfFrame {
            assoc_type_bindings: std::mem::take(&mut self.trait_ctx.assoc_type_bindings),
            self_type: self.trait_ctx.self_type.take(),
            self_trait: self.trait_ctx.self_trait.take(),
            self_trait_args: std::mem::take(&mut self.trait_ctx.self_trait_args),
            abstract_selections: self.trait_ctx.abstract_selections.take(),
        }
    }

    fn restore_self_frame(&mut self, frame: SelfFrame) {
        self.trait_ctx.assoc_type_bindings = frame.assoc_type_bindings;
        self.trait_ctx.self_type = frame.self_type;
        self.trait_ctx.self_trait = frame.self_trait;
        self.trait_ctx.self_trait_args = frame.self_trait_args;
        self.trait_ctx.abstract_selections = frame.abstract_selections;
    }
}

/// RAII guard restoring `Elaborator::trait_ctx` on drop, panic-safe. Derefs to
/// the `Elaborator`, so it reads as a transparent handle inside the scope.
/// Entered through [`Elaborator::enter_inherited_type_param_scope`], which keeps
/// the parent's `trait_ctx` in place; a caller wanting a clean slate for one
/// field clears it on `scope.annotate_ctx.trait_ctx` after entering.
pub(super) struct TypeParamScope<'r, 'a, H: CompilerHost> {
    elaborator: &'r mut Elaborator<'a, H>,
    saved: TraitContext,
}

impl<'a, H: CompilerHost> Deref for TypeParamScope<'_, 'a, H> {
    type Target = Elaborator<'a, H>;
    fn deref(&self) -> &Elaborator<'a, H> {
        self.elaborator
    }
}

impl<'a, H: CompilerHost> DerefMut for TypeParamScope<'_, 'a, H> {
    fn deref_mut(&mut self) -> &mut Elaborator<'a, H> {
        self.elaborator
    }
}

impl<H: CompilerHost> TypeParamScope<'_, '_, H> {
    /// Access the saved (parent) `TraitContext`. Useful when setting up an
    /// inner scope for an impl block whose impl type refers to one of the
    /// parent's type params (blanket impl / `&T` impl / variadic impl).
    pub(super) fn saved(&self) -> &TraitContext {
        &self.saved
    }
}

impl<H: CompilerHost> Drop for TypeParamScope<'_, '_, H> {
    fn drop(&mut self) {
        self.elaborator.annotate_ctx.trait_ctx = std::mem::take(&mut self.saved);
    }
}

impl<'a, H: CompilerHost> Elaborator<'a, H> {
    /// Enter an inherited type-param scope: the current `trait_ctx` is cloned
    /// into the saved slot but left in place, so the inner work registers
    /// additional type params on top of the parent's. A caller wanting a clean
    /// slate clears the specific fields it resets on `scope.annotate_ctx
    /// .trait_ctx` after entering; everything else stays inherited.
    pub(super) fn enter_inherited_type_param_scope(&mut self) -> TypeParamScope<'_, 'a, H> {
        let saved = self.annotate_ctx.trait_ctx.clone();
        TypeParamScope {
            elaborator: self,
            saved,
        }
    }

    /// A scope binding the `params` declaration `owner` declares and no type
    /// parameter the caller brought: a declaration names its parameters itself.
    pub(super) fn enter_decl_params_scope(
        &mut self,
        owner: DefId,
        params: &[ast::GenericParam],
    ) -> TypeParamScope<'_, 'a, H> {
        let mut scope = self.enter_inherited_type_param_scope();
        let ctx = &mut scope.annotate_ctx.trait_ctx;
        ctx.clear_binders();
        ctx.clear_bounds();
        scope.register_generic_params(owner, params, 0);
        scope
    }

    /// A scope binding `impl_block`'s parameters and `Self` and nothing the
    /// caller brought: an impl block names its parameters in `impl<...>`.
    pub(super) fn enter_impl_params_scope(
        &mut self,
        impl_block: &ast::ImplBlock,
    ) -> TypeParamScope<'_, 'a, H> {
        let mut scope = self.enter_inherited_type_param_scope();
        let ctx = &mut scope.annotate_ctx.trait_ctx;
        ctx.clear_binders();
        ctx.clear_bounds();
        ctx.assoc_type_bindings.clear();
        scope.register_impl_block_params(impl_block);
        scope
    }

    /// [`Self::enter_impl_params_scope`] with the block's associated types.
    pub(super) fn enter_impl_scope(
        &mut self,
        impl_block: &ast::ImplBlock,
    ) -> TypeParamScope<'_, 'a, H> {
        let mut scope = self.enter_impl_params_scope(impl_block);
        if impl_block.trait_type.is_some() && !impl_block.is_synthesize_request {
            let trait_name = scope.impl_block_trait_name(impl_block);
            scope.bind_impl_self(impl_block, trait_name.as_ref());
        }
        scope
    }

    /// Run `body` with `space` bound and no other type parameter in scope, for
    /// resolving a type the declaration wrote against its arguments.
    ///
    /// Nothing in `struct Marked<M: Mark = Zero>` means the `Zero` a caller
    /// happens to declare. A parameter past the settled arguments stays
    /// unbound, so a default reaches only the parameters to its left.
    pub(super) fn with_type_param_args<R>(
        &mut self,
        space: &[(ParamRef, TypeId)],
        body: impl FnOnce(&mut Self) -> R,
    ) -> R {
        let binders: IndexMap<String, BinderInScope> = space
            .iter()
            .enumerate()
            .map(|(slot, (param, type_id))| {
                (
                    param.name.clone(),
                    BinderInScope::standing_for(slot as u32, *type_id, param),
                )
            })
            .collect();
        let mut scope = self.enter_inherited_type_param_scope();
        let ctx = &mut scope.annotate_ctx.trait_ctx;
        ctx.clear_binders();
        ctx.type_params = binders;
        body(&mut scope)
    }

    /// [`Self::with_type_param_args`] layered on this frame instead of replacing
    /// it, for resolving a declaration's type at a site's arguments: `Self` and
    /// the enclosing parameters still answer, and a repeated name is shadowed.
    pub(super) fn with_type_params_bound<R>(
        &mut self,
        space: &[(ParamRef, TypeId)],
        body: impl FnOnce(&mut Self) -> R,
    ) -> R {
        let mut scope = self.enter_inherited_type_param_scope();
        let base = scope.annotate_ctx.trait_ctx.type_params.len() as u32;
        for (slot, (param, type_id)) in space.iter().enumerate() {
            let binder = BinderInScope::standing_for(base + slot as u32, *type_id, param);
            scope.annotate_ctx.trait_ctx.bind(&param.name, binder);
        }
        body(&mut scope)
    }

    /// [`Self::with_type_params_bound`] for the parameters `declared` writes,
    /// the first of them each standing for its type in `space`, which may
    /// stop short of a parameter the call has no argument for, and carrying
    /// the traits it
    /// declares, read with `Self` the `self_binding`: a callee's `I: Src<Item
    /// = J::Item>` read at a call projects `J::Item` off what `J` stands for
    /// through the `Src` `J` declares. What the bounds say of associated types
    /// is left off: the call owes it, so it is no fact in force where it is
    /// read.
    pub(super) fn with_declared_params_bound<R>(
        &mut self,
        declared: &[ast::GenericParam],
        space: &[(ParamRef, TypeId)],
        self_binding: Option<SelfBinding>,
        body: impl FnOnce(&mut Self) -> R,
    ) -> R {
        assert!(space.len() <= declared.len(), "every slot is declared");
        let mut scope = self.enter_inherited_type_param_scope();
        let base = scope.annotate_ctx.trait_ctx.type_params.len() as u32;
        for (slot, (decl, (param, type_id))) in declared.iter().zip(space).enumerate() {
            let binder = BinderInScope::standing_for(base + slot as u32, *type_id, param);
            let mut bounds = ScopedBound::pin_declared(decl, self_binding);
            for bound in &mut bounds {
                bound.bound.assoc_types.clear();
                bound.bound.assoc_bounds.clear();
            }
            scope.bind_param(&param.name, binder, bounds);
        }
        // What the bounds owe is owed by the declaration that writes them.
        let ((), _) = scope.holding_bounds(Self::resolve_frame_bounds);
        body(&mut scope)
    }

    /// Run `body` collecting into `collection` the numeric literals it meets
    /// at one of the collection's variables, and answer them with its result.
    pub(super) fn collecting_pending_literals<R>(
        &mut self,
        collection: PendingLiterals,
        body: impl FnOnce(&mut Self) -> R,
    ) -> (R, PendingLiterals) {
        let depth = self.annotate_ctx.pending_literals.len();
        self.annotate_ctx.pending_literals.push(collection);
        let result = body(self);
        let pending = self
            .annotate_ctx
            .pending_literals
            .pop()
            .expect("a walk pushes into the collection, never takes it");
        assert_eq!(
            self.annotate_ctx.pending_literals.len(),
            depth,
            "a nested collection is popped by the call that pushed it"
        );
        (result, pending)
    }

    /// Run `body` with use→def reference recording suppressed. See
    /// [`Scope::suppress_reference_recording`].
    pub(super) fn with_reference_recording_suppressed<R>(
        &mut self,
        body: impl FnOnce(&mut Self) -> R,
    ) -> R {
        util::replaced(
            self,
            |e| &mut e.annotate_ctx.suppress_reference_recording,
            true,
            body,
        )
        .0
    }

    /// Run `body` with `key` on the walk `stack` selects, or answer `None`
    /// where it already is: a question asked again inside itself has no answer.
    pub(super) fn unless_on_walk<K: Eq + Hash + Clone, R>(
        &mut self,
        stack: fn(&mut Scope) -> &mut IndexSet<K>,
        key: K,
        body: impl FnOnce(&mut Self) -> Option<R>,
    ) -> Option<R> {
        if !stack(&mut self.annotate_ctx).insert(key.clone()) {
            return None;
        }
        let mut walk = DropGuard::new(self, move |e| {
            stack(&mut e.annotate_ctx).shift_remove(&key);
        });
        body(&mut walk)
    }

    /// Make `Self` stand for `binding` for the rest of this scope, every part
    /// of it at once: installing one part is the frame that leaks (#2112).
    pub(super) fn set_self_binding(&mut self, binding: SelfBinding) {
        self.annotate_ctx.trait_ctx.assoc_type_bindings.clear();
        self.annotate_ctx.trait_ctx.self_trait = binding.declaring_trait;
        self.annotate_ctx.trait_ctx.self_trait_args = binding
            .trait_args_in(&(*self.tysys.type_table).borrow())
            .unwrap_or_default();
        self.annotate_ctx.trait_ctx.self_type = Some(binding.type_id);
        self.annotate_ctx.trait_ctx.abstract_selections = None;
    }

    /// Make the frame's `Self` stand at `trait_ref`'s arguments, flat with the
    /// defaults filled, as an impl's are keyed: the instance an impl or its
    /// default body is walked on.
    pub(super) fn stand_at_trait_args(&mut self, trait_ref: &TraitRef) {
        let self_type = self
            .annotate_ctx
            .trait_ctx
            .self_type
            .expect("an impl frame binds Self before its trait's arguments");
        let mut table = self.tysys.type_table.borrow_mut();
        let filled = table
            .trait_frame(trait_ref.decl)
            .map(std::sync::Arc::clone)
            .and_then(|frame| table.fill_trait_args(&frame, self_type, &trait_ref.args));
        drop(table);
        self.annotate_ctx.trait_ctx.self_trait_args = filled.unwrap_or_default();
    }

    /// [`Self::set_self_binding`] for the duration of `body`, restoring the
    /// frame it replaced on return (panic-safe).
    pub(super) fn with_self_binding<R>(
        &mut self,
        binding: SelfBinding,
        body: impl FnOnce(&mut Self) -> R,
    ) -> R {
        let saved = self.annotate_ctx.take_self_frame();
        self.set_self_binding(binding);
        // `Self` bound again to the instance the frame stood on, an impl
        // reading a clause it owes, keeps what that impl binds.
        let trait_ctx = &mut self.annotate_ctx.trait_ctx;
        if binding.trait_args.is_some()
            && saved.self_type == trait_ctx.self_type
            && saved.self_trait == trait_ctx.self_trait
            && saved.self_trait_args == trait_ctx.self_trait_args
        {
            trait_ctx.assoc_type_bindings = saved.assoc_type_bindings.clone();
        }
        let mut bound = DropGuard::new(self, |e| e.annotate_ctx.restore_self_frame(saved));
        body(&mut bound)
    }

    /// [`Self::with_self_binding`] where there is a binding, and `body` as it
    /// stands where there is none.
    pub(super) fn under_self_binding<R>(
        &mut self,
        binding: Option<SelfBinding>,
        body: impl FnOnce(&mut Self) -> R,
    ) -> R {
        match binding {
            Some(binding) => self.with_self_binding(binding, body),
            None => body(self),
        }
    }

    /// Run `body` with [`Scope::resolving_home`] replaced by `module`. Unlike
    /// [`Self::with_self_binding`], `None` here is a value: it returns the walk
    /// to its own module.
    pub(super) fn with_resolving_home<R>(
        &mut self,
        module: Option<ModuleSource>,
        body: impl FnOnce(&mut Self) -> R,
    ) -> R {
        util::replaced(self, |e| &mut e.annotate_ctx.resolving_home, module, body).0
    }

    /// The supertraits `bounds` carry, each with the trait it was reached from
    /// and the chain that reaches it. For a caller that reads the inherited
    /// bound's own types, which are written in the declaring trait's space.
    pub(super) fn inherited_bounds_of(
        &self,
        bounds: &[ast::TraitBound],
    ) -> Vec<(InheritedBound, DefId)> {
        bounds
            .iter()
            .filter(|bound| bound.names_a_trait())
            .filter_map(|bound| self.trait_decl_of(bound))
            .flat_map(|root| {
                self.supertraits_of(root)
                    .iter()
                    .map(move |inherited| (inherited.clone(), root))
            })
            .collect()
    }

    /// `bounds` expanded to include every bound's supertraits, so a declared
    /// `T: Ord` also demands `Eq`. One declaration stays one bound however
    /// spelled, so an alias never competes with its original.
    pub(super) fn elaborate_bounds(&self, bounds: &[ScopedBound]) -> Vec<ElaboratedBound> {
        // Each entry carries the declaration it merged on, so a bound that has
        // none — a `fn(..)` bound — cannot shift the ones after it.
        let mut out: Vec<(ElaboratedBound, Option<DefId>)> = Vec::with_capacity(bounds.len());
        for scoped in bounds {
            let bound = &scoped.bound;
            self.merge_bound(&mut out, bound, None, scoped.scope(), &scoped.space);
            if !bound.names_a_trait() {
                continue;
            }
            let Some(root) = self.trait_decl_of(bound) else {
                continue;
            };
            for inherited in self.supertraits_of(root) {
                // A supertrait clause is written in the declaring trait's own
                // space, not in the frame that wrote the bound reaching it.
                self.merge_bound(
                    &mut out,
                    &inherited.bound,
                    Some((root, inherited.via.clone())),
                    BoundSelf::Bounded {
                        writer: inherited.writer(root),
                    },
                    &scoped.space,
                );
            }
        }
        out.into_iter().map(|(bound, _)| bound).collect()
    }

    /// Add `bound` unless the list already holds its declaration, in which case
    /// the merged bound carries what either spelling wrote — `T: Iterator +
    /// Iterator<Item = i32>` is one bound, and it carries the associated type.
    ///
    /// A `fn(..)` bound names no trait, so it has no declaration to merge on
    /// and falls back to merging on its own site: two bounds written at two
    /// sites stay two bounds, and only a bound repeated at one site merges.
    fn merge_bound(
        &self,
        out: &mut Vec<(ElaboratedBound, Option<DefId>)>,
        bound: &ast::TraitBound,
        inherited: Option<(DefId, Vec<ViaClause>)>,
        self_type: BoundSelf,
        space: &ParamSpace,
    ) {
        let entry = || ElaboratedBound {
            bound: bound.clone(),
            inherited: inherited.clone(),
            self_type,
            space: space.clone(),
        };
        if !bound.names_a_trait() {
            if !out.iter().any(|(b, _)| b.bound.id == bound.id) {
                out.push((entry(), None));
            }
            return;
        }
        let decl = self.trait_decl_of(bound);
        // A bound that names no declaration falls back to its spelling, so an
        // erroring program still reports one bound rather than one per mention.
        // Only bounds that both write nothing are one bound. A written argument
        // names an instantiation, and a bare bound names the declared default,
        // so `Pick + Pick<String>` and `Add<String> + Add<StrSlice>` each ask for
        // two impls. A repeat costs a second diagnostic and nothing else.
        let mergeable = |b: &ast::TraitBound| b.type_args.is_empty() && bound.type_args.is_empty();
        let duplicate = match decl {
            Some(decl) => out
                .iter_mut()
                .find(|(b, d)| *d == Some(decl) && mergeable(&b.bound)),
            None => out.iter_mut().find(|(b, d)| {
                d.is_none() && b.bound.written_name() == bound.written_name() && mergeable(&b.bound)
            }),
        };
        if let Some((existing, _)) = duplicate {
            existing.bound.absorb_members(bound);
            return;
        }
        out.push((entry(), decl));
    }

    /// The transitive supertraits of trait `decl`.
    fn supertraits_of(&self, decl: DefId) -> &[InheritedBound] {
        self.tysys.trait_env.supertrait_closure(&decl)
    }

    /// The parameters the enclosing generic scope owns: a slot bound to one of
    /// them is the caller forwarding its generics, not inference giving up. A
    /// binder standing on a concrete type (an impl's `Self`) is no parameter
    /// to forward.
    pub(super) fn scope_type_param_ids(&self) -> ScopeParams {
        let tt = RefCell::borrow(&self.tysys.type_table);
        ScopeParams(
            self.annotate_ctx
                .trait_ctx
                .binders()
                .into_iter()
                .filter_map(|binder| tt.type_param_id(binder.type_id))
                .collect(),
        )
    }

    /// Record the closure type bounding each of `params` written
    /// `<F: fn(...)>`, once every parameter it may name is bound: the bound is
    /// the upper bound `F`'s argument fits under, and `F` the argument's own
    /// type.
    pub(super) fn record_fn_bounds(&mut self, params: &[ast::GenericParam]) {
        for param in params {
            let Some(sig) = param.fn_bound() else {
                continue;
            };
            let id = self.declared_param_id(&param.name);
            let bound = self.resolve_type(&ast::Type::Function(Box::new(sig.clone())));
            self.tysys.type_table.borrow_mut().bound_by_fn(id, bound);
        }
    }

    /// The id of the parameter named `name` this frame declares.
    fn declared_param_id(&self, name: &str) -> TypeParamId {
        let binder = self.annotate_ctx.trait_ctx.type_params[name];
        RefCell::borrow(&self.tysys.type_table)
            .type_param_id(binder.type_id)
            .expect("the frame binds each parameter it declares to its slot")
    }

    /// Register the generic parameters `owner` declares as `TypeParam` /
    /// `TypePack` ids in the current `trait_ctx`, starting from `offset`. Skips
    /// effect params. Returns each parameter that took a slot, in slot order,
    /// with the type it binds; the next free slot is `offset` past them.
    ///
    /// Trait bounds attached to each parameter are recorded with its binder so
    /// trait-method lookups on the parameter work.
    pub(super) fn register_generic_params(
        &mut self,
        owner: DefId,
        params: &[ast::GenericParam],
        offset: u32,
    ) -> Vec<(String, TypeId)> {
        let mut slotted = Vec::new();
        let mut owed = Vec::new();
        for (idx, tp) in (offset..).zip(params.iter().filter(|p| p.is_real_type_param())) {
            let type_id = self.tysys.type_table.borrow_mut().make_declared_param(
                owner,
                tp.name.clone(),
                idx,
                tp.is_pack,
            );
            let bounds = self.scoped_bounds(tp);
            owed.extend(bounds.iter().map(|bound| (bound.clone(), type_id)));
            self.bind_param(&tp.name, BinderInScope::declared(idx, type_id, tp), bounds);
            slotted.push((tp.name.clone(), type_id));
        }
        let ((), held) = self.holding_bounds(|e| {
            e.resolve_frame_bounds();
            e.record_fn_bounds(params);
        });
        self.record_declared_params(params);
        self.release_bounds_here(held);
        self.check_bound_trait_args(owed);
        slotted
    }

    /// Resolve each bound in force that is not yet, once every parameter it
    /// may name is bound. Whatever puts a bound in force calls this before
    /// anything asks the solver in the frame.
    pub(super) fn resolve_frame_bounds(&mut self) {
        for (by, scoped) in self.annotate_ctx.trait_ctx.unresolved_bounds() {
            let site = scoped.bound.id;
            // The frame a bound's own family enters again numbers its binders
            // anew, so the walk is told by the type.
            let resolved = self.unless_on_walk(
                |scope| &mut scope.resolving_bounds,
                (by.type_id, site),
                |e| {
                    e.in_bound_frame(&scoped, &ParamSpace::new(), |e| {
                        e.declared_bound(&scoped.bound)
                    })
                },
            );
            if let Some(resolved) = resolved {
                (self.annotate_ctx.trait_ctx).give_resolved(by, site, &resolved);
            }
        }
    }

    /// Record what each of `params` is declared to be bounded by, which
    /// [`Self::resolve_frame_bounds`] read: what a question asked in no frame,
    /// such as the type table's, knows of it.
    fn record_declared_params(&self, params: &[ast::GenericParam]) {
        for param in params.iter().filter(|p| p.is_real_type_param()) {
            let id = self.declared_param_id(&param.name);
            let affine = self.annotate_ctx.trait_ctx.type_params[&param.name].is_affine;
<<<<<<< HEAD
            let bounds = (param.real_bounds().iter())
                .filter_map(|bound| self.resolve_bound(bound))
||||||| 4d0464ba83c
            let bounds = (param.real_bounds().iter())
                .filter_map(|bound| self.declared_bound(bound))
=======
            let bounds = (self.annotate_ctx.trait_ctx.bounds_named(&param.name))
                .into_iter()
                .filter_map(|scoped| scoped.resolved)
>>>>>>> origin/main
                .collect();
            let declared = DeclaredParam { bounds, affine };
            self.tysys
                .type_table
                .borrow_mut()
                .declare_param(id, declared);
        }
    }

<<<<<<< HEAD
    /// `bound` resolved in this frame. `None` for a bound naming no trait,
    /// which is reported where it is written.
    pub(super) fn resolve_bound(&mut self, bound: &ast::TraitBound) -> Option<DeclaredBound> {
        let trait_ = self.trait_ref_of(bound)?;
        let trait_env = Arc::clone(&self.tysys.trait_env);
        let members = (trait_env.asked_members(&trait_.decl, bound).iter())
            .map(|member| {
                member.read_in(
                    self,
                    |e, ty| e.resolve_type(ty),
                    |e, bound| e.resolve_bound(bound),
                )
            })
            .collect();
        Some(DeclaredBound { trait_, members })
||||||| 4d0464ba83c
    /// `bound` resolved in this frame: the trait at the arguments it writes,
    /// and what it pins each associated type to. `None` for a bound naming no
    /// trait, which is reported where it is written.
    fn declared_bound(&mut self, bound: &ast::TraitBound) -> Option<DeclaredBound> {
        let decl = self.tysys.bound_written(bound)?.canonical()?;
        let args = (bound.type_args.iter())
            .map(|arg| self.resolve_type(arg))
            .collect();
        let pins = (bound.assoc_types.iter())
            .map(|pin| (pin.name.clone(), self.resolve_type(&pin.ty)))
            .collect();
        Some(DeclaredBound {
            trait_: TraitRef::new(decl, args),
            pins,
        })
=======
    /// `bound` resolved in this frame: the trait at the arguments it writes,
    /// and what it pins each associated type to. `None` for a bound naming no
    /// trait, which is reported where it is written.
    pub(super) fn declared_bound(&mut self, bound: &ast::TraitBound) -> Option<DeclaredBound> {
        let trait_ = self.trait_ref_of(bound)?;
        let pins = (bound.assoc_types.iter())
            .map(|pin| (pin.name.clone(), self.resolve_type(&pin.ty)))
            .collect();
        Some(DeclaredBound { trait_, pins })
>>>>>>> origin/main
    }

    /// What `Self` means at this frame: the type it stands for and the trait
    /// that declares the names projected off it. `None` in a frame binding none.
    pub(super) fn self_binding(&self) -> Option<SelfBinding> {
        Some(self.self_binding_on(self.annotate_ctx.trait_ctx.self_type?))
    }

    /// This frame's `Self`, standing on `type_id` instead. A method's
    /// declaration projects `Self::Assoc` off its receiver, under the trait the
    /// frame implements.
    pub(super) fn self_binding_on(&self, type_id: TypeId) -> SelfBinding {
        SelfBinding::of_static(type_id, self.annotate_ctx.trait_ctx.self_trait)
    }

    /// What `Self` means inside an `impl` block: its target, under the trait
    /// the block implements.
    pub(super) fn impl_self_binding(
        &mut self,
        impl_type: &ast::Type,
        trait_type: Option<&ast::Type>,
    ) -> SelfBinding {
        let type_id = self.resolve_type(impl_type);
        SelfBinding::of_static(
            type_id,
            trait_type.and_then(|t| self.tysys.resolutions.impl_trait_decl(t)),
        )
    }

    /// Bind `name` to `binder` and to what it is bounded by, in one step.
    ///
    /// The two are one fact: a binder without its bounds dispatches on nothing,
    /// and bounds without a binder are a constraint no name reaches. The bounds
    /// stay with the binder, so a method parameter shadowing an impl's
    /// dispatches on its own traits alone, and values of the impl's still
    /// answer to the impl's.
    pub(super) fn bind_param(
        &mut self,
        name: &str,
        binder: BinderInScope,
        bounds: Vec<ScopedBound>,
    ) {
        let ctx = &mut self.annotate_ctx.trait_ctx;
        ctx.bind(name, binder);
        ctx.add_bounds_on(&binder, bounds);
    }

    /// What `param` declares, pinned to the `Self` this frame binds — what the
    /// bounds' written types mean, whatever frame later reads them.
    pub(super) fn scoped_bounds(&self, param: &ast::GenericParam) -> Vec<ScopedBound> {
        let self_binding = self.self_binding();
        if self_binding.is_none() {
            // Every bound the parameter declares, not the trait-named ones
            // below: an `fn` bound writes types rooted at `Self` too.
            self.reject_self_in_bounds(&param.name, &param.bounds);
        }
        ScopedBound::pin_declared(param, self_binding)
    }

    /// The parameters of `owning_trait`'s associated type `assoc`, as the
    /// `ResolvedType::AssocParam`s a binding is written over.
    pub(super) fn family_params(&self, owning_trait: DefId, assoc: &str) -> Vec<TypeId> {
        let names: Vec<String> = self
            .tysys
            .trait_env
            .assoc_type_decl(&owning_trait, assoc)
            .map(|decl| decl.type_params.iter().map(|p| p.name.clone()).collect())
            .unwrap_or_default();
        self.tysys
            .type_table
            .borrow_mut()
            .family_params(owning_trait, assoc, &names)
    }

    /// Run `body` with the parameters of `owning_trait`'s associated type
    /// `assoc` in scope over this frame, under the names `written` gives them.
    /// Each is the family's own parameter at its position, so a declaration
    /// and an impl renaming it reach one type. At a `site`, each also carries
    /// the bounds the declaration gives it there, by its identity.
    pub(super) fn with_assoc_params<R>(
        &mut self,
        owning_trait: DefId,
        assoc: &str,
        written: &[ast::GenericParam],
        site: Option<&FamilySite>,
        body: impl FnOnce(&mut Self) -> R,
    ) -> R {
        if written.is_empty() {
            return body(self);
        }
        let params = self.family_params(owning_trait, assoc);
        let mut scope = self.enter_inherited_type_param_scope();
        let base = scope.annotate_ctx.trait_ctx.type_params.len() as u32;
        // An impl writing more parameters than the trait declares is reported
        // where the two are compared, and the excess binds nothing.
        for (index, (param, &type_id)) in written.iter().zip(&params).enumerate() {
            let bounds = scope.scoped_bounds(param);
            scope.bind_param(
                &param.name,
                BinderInScope::declared(base + index as u32, type_id, param),
                bounds,
            );
        }
        let ((), held) = scope.holding_bounds(Self::resolve_frame_bounds);
        scope.release_bounds_here(held);
        if let Some(site) = site {
            let declared = scope.param_bounds_at(owning_trait, assoc, site, &params);
            for (&param, refs) in params.iter().zip(&declared) {
                scope.give_assoc_param_bounds(param, refs);
            }
        }
        body(&mut scope)
    }

    /// Have the family parameter `param` carry `bounds` in this frame, by its
    /// identity.
<<<<<<< HEAD
    pub(super) fn give_assoc_param_bounds(&mut self, param: TypeId, bounds: &[DeclaredBound]) {
        let named: Vec<ResolvedBound> = {
            let table = RefCell::borrow(&self.tysys.type_table);
            (bounds.iter())
                .map(|bound| ResolvedBound::named(&table, bound))
                .collect()
        };
        self.give_resolved_bounds(param, named);
||||||| 4d0464ba83c
    pub(super) fn give_assoc_param_bounds(&mut self, param: TypeId, refs: &[TraitRef]) {
        let named: Vec<ResolvedBound> = {
            let table = RefCell::borrow(&self.tysys.type_table);
            refs.iter()
                .map(|r| ResolvedBound {
                    trait_: table.trait_ref_name(r),
                    pins: Vec::new(),
                })
                .collect()
        };
        self.give_resolved_bounds(param, named);
=======
    pub(super) fn give_assoc_param_bounds(&mut self, param: TypeId, refs: &[TraitRef]) {
        let bounds = (refs.iter().cloned())
            .map(|trait_| DeclaredBound {
                trait_,
                pins: Vec::new(),
            })
            .collect();
        self.give_resolved_bounds(param, bounds);
>>>>>>> origin/main
    }

    /// Have `param` carry `bounds` in this frame, already resolved where the
    /// frame stands.
    pub(super) fn give_resolved_bounds(&mut self, param: TypeId, bounds: Vec<DeclaredBound>) {
        self.annotate_ctx
            .trait_ctx
            .resolved_bounds
            .insert(param, bounds);
    }

    /// The bounds `owning_trait`'s associated type `assoc` declares on each of
    /// its parameters, at `site` and at the arguments `args`.
    pub(super) fn param_bounds_at(
        &mut self,
        owning_trait: DefId,
        assoc: &str,
        site: &FamilySite,
        args: &[TypeId],
    ) -> Vec<Vec<DeclaredBound>> {
        // An impl may bind a name its trait does not declare, which is
        // reported where the two are compared. A family named in its own
        // declaration's bounds is asked while its signature is built, and the
        // parameter it binds is its own.
        if self
            .tysys
            .trait_env
            .assoc_type_decl(&owning_trait, assoc)
            .is_none()
        {
            return Vec::new();
        }
        let Some(sig) = self.assoc_type_sig(owning_trait, assoc) else {
            return Vec::new();
        };
        let mut table = self.tysys.type_table.borrow_mut();
        sig.param_bounds
            .iter()
            .map(|bounds| {
                table.instantiate_bounds(&sig, bounds, site.base, site.trait_args.as_deref(), args)
            })
            .collect()
    }

    /// The bounds `owning_trait`'s associated type `assoc` declares on itself
    /// (`type A: Bound`), at `site` and at the arguments `args`. Asked of an
    /// impl, never from inside the signature's own build.
    pub(super) fn bounds_at(
        &mut self,
        owning_trait: DefId,
        assoc: &str,
        site: &FamilySite,
        args: &[TypeId],
    ) -> Vec<DeclaredBound> {
        let sig = self.assoc_type_sig(owning_trait, assoc).unwrap_or_else(|| {
            panic!("associated type `{assoc}` of {owning_trait:?} has no signature")
        });
        let mut table = self.tysys.type_table.borrow_mut();
        table.instantiate_bounds(
            &sig,
            &sig.bounds,
            site.base,
            site.trait_args.as_deref(),
            args,
        )
    }

    /// What an impl binds `binding` to, its own parameters left open as the
    /// family's. `impl_site` is the trait the impl implements and where.
    pub(super) fn resolve_assoc_binding(
        &mut self,
        impl_site: Option<&(DefId, FamilySite)>,
        binding: &ast::AssociatedTypeBinding,
    ) -> TypeId {
        let Some((owning_trait, site)) = impl_site else {
            return self.resolve_type(&binding.ty);
        };
        self.with_assoc_params(
            *owning_trait,
            &binding.name,
            &binding.type_params,
            Some(site),
            |scope| scope.resolve_type(&binding.ty),
        )
    }

    /// Bind each of `impl_block`'s associated types in this frame, as `Self::X`
    /// then reads them, and answer them in the order written. One may name a
    /// sibling written after it, which [`Self::impl_binding`] resolves first.
    pub(super) fn bind_impl_assoc_types(
        &mut self,
        impl_block: &ast::ImplBlock,
    ) -> Vec<(String, TypeId)> {
        let site = self.impl_family_site(impl_block);
        let mut frame = self.annotate_ctx.trait_ctx.clone();
        frame.assoc_type_bindings = AssocBindings::default();
        self.annotate_ctx.trait_ctx.assoc_type_bindings = AssocBindings {
            pending: Some(Rc::new(ImplBindings {
                impl_id: impl_block.id,
                site,
                frame,
                bindings: impl_block.associated_types.clone(),
                resolved: RefCell::default(),
            })),
            ..AssocBindings::default()
        };
        impl_block
            .associated_types
            .iter()
            .map(|binding| {
                let type_id = self
                    .impl_binding(&binding.name)
                    .expect("a written binding is resolved, cycle or not");
                (binding.name.clone(), type_id)
            })
            .collect()
    }

    /// What the impl being bound binds `name` to, resolving it now where it is
    /// written but not yet resolved. `None` where the impl binds no `name`, or
    /// it is being resolved already: two bindings naming each other have no
    /// answer, and the inner naming is reported as naming nothing.
    pub(super) fn impl_binding(&mut self, name: &str) -> Option<TypeId> {
        let bindings = &self.annotate_ctx.trait_ctx.assoc_type_bindings;
        if let Some(&type_id) = bindings.resolved.get(name) {
            return Some(type_id);
        }
        let pending = Rc::clone(bindings.pending.as_ref()?);
        let binding = pending.bindings.iter().find(|b| b.name == name)?;
        let known = pending.resolved.borrow().get(name).copied();
        let type_id = if let Some(type_id) = known {
            type_id
        } else {
            // In the impl's frame, whoever names it: an asking binding's own
            // family parameters are not this one's.
            let type_id = self.unless_on_walk(
                |scope| &mut scope.impl_binding_stack,
                (pending.impl_id, name.to_string()),
                |e| {
                    let mut impl_frame = e.enter_inherited_type_param_scope();
                    impl_frame.annotate_ctx.trait_ctx = pending.frame.clone();
                    impl_frame.annotate_ctx.trait_ctx.assoc_type_bindings = AssocBindings {
                        pending: Some(Rc::clone(&pending)),
                        ..AssocBindings::default()
                    };
                    Some(impl_frame.resolve_assoc_binding(pending.site.as_ref(), binding))
                },
            )?;
            pending
                .resolved
                .borrow_mut()
                .insert(name.to_string(), type_id);
            type_id
        };
        self.annotate_ctx
            .trait_ctx
            .assoc_type_bindings
            .resolved
            .insert(name.to_string(), type_id);
        Some(type_id)
    }

    /// Reject a bound writing `Self` where the frame binds none. `Self::Assoc`
    /// on a free function's parameter would go unchecked rather than mean what
    /// the parameter's own name already says.
    fn reject_self_in_bounds(&self, param: &str, bounds: &[ast::TraitBound]) {
        let written: Vec<Span> = bounds
            .iter()
            .filter(|bound| bound.writes_self())
            .map(|bound| bound.span)
            .collect();
        for span in written {
            let _ = self.emit(TypeError::SelfInUnboundedBound {
                param: param.to_string(),
                span,
            });
        }
    }

    /// Bind a trait's declared type parameters to the impl's concrete trait
    /// arguments: `trait Foo<T, U>` against `Foo<i32, String>` registers
    /// `T → i32` and `U → String`, a parameter the impl leaves out standing at
    /// its default. Impl-level type params must already be registered, the
    /// trait args being able to name them (`impl<X> Foo<Container<X>>`).
    /// Existing entries are left untouched.
    ///
    /// The trait's bounds are not implied onto the arguments, as in Rust: the
    /// header owes them ([`Self::check_trait_ref_arg_bounds`]), and an impl
    /// parameter has only the bounds the impl writes.
    ///
    /// `implementing` names the trait. The caller passes it rather than
    /// leaving this to read ambient state it may not have set yet.
    pub(super) fn bind_trait_type_params_from_impl(
        &mut self,
        trait_type: &ast::Type,
        implementing: SelfBinding,
    ) {
        let Some(declaring_trait) = implementing.declaring_trait else {
            return;
        };
        let Some(trait_decl_type_params) = self.tysys.trait_decl_type_params_of(&declaring_trait)
        else {
            return;
        };
        let written = self.resolve_written_type_args(trait_type);
        // A header that does not fill the trait's parameters is reported where
        // it is written; the ones it does write still bind.
        let trait_args = self
            .trait_args_at(declaring_trait, implementing.type_id, &written)
            .unwrap_or(written);
        for supplied in trait_params_from_impl(&trait_decl_type_params, &trait_args) {
            let Some(resolved_arg) = supplied.written(&self.tysys.type_table) else {
                continue;
            };
            let param = supplied.param;
            let ctx = &mut self.annotate_ctx.trait_ctx;
            // The trait's `affine` does not reach what it binds: an impl's own
            // parameter is affine only where the impl marks it, and an unmarked
            // one keeps the impl off affine arguments instead.
            let binder = BinderInScope {
                is_affine: false,
                ..BinderInScope::declared(ctx.type_params.len() as u32, resolved_arg, param)
            };
            if ctx.type_params.contains_key(&param.name) {
                ctx.shadowed.push((param.name.clone(), binder));
                continue;
            }
            self.bind_param(&param.name, binder, Vec::new());
        }
    }
}
