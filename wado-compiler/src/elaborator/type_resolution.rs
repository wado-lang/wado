//! AST Type to `TypeId` resolution.

use std::sync::Arc;

use crate::ast::{AstId, Type};
use crate::compiler_host::CompilerHost;
use crate::resolve::Resolution;
use crate::tir::{
    ProjectionAnswer, ResolvedType, SlotProjections, StructDef, TypeArgMap, TypeId, TypeParamId,
    positional_substitution,
};
use crate::token::Span;
use crate::type_table::{DeclaredAsk, TypeTable};

use super::Elaborator;
use super::infer_hole::WrittenHole;
use super::scope::{BinderInScope, BoundSelf, BoundsOf, FamilySite, ParamRef, ScopedBound};
use super::static_call::ReceiverId;
use super::trait_query::SelfBinding;
use super::types::{ParamSlot, TypeError, TypeLookup, forward_type_param_defaults};
use crate::ast;
use crate::ast::{GenericType, NamedType, NamespacedGenericType, TraitBound};
use crate::defs::DefId;
use crate::elaborator::trait_env::{
    ViaClause, non_default_arg_count, written_arg_nodes, written_type_arg,
};
use crate::name::{FqTypeName, namespace_member_alias, namespaced_name};
use crate::tir::TraitRef;
use crate::trait_solver::args_per_param;

/// What a declaration's parameters stand for at a frame.
pub(super) type ParamSpace = Vec<(ParamRef, TypeId)>;

/// A bound reachable from a frame, paired with the space its written types are
/// read in — empty for one the frame wrote itself.
type FrameBound = (ScopedBound, ParamSpace);

/// How the arguments of a generic declaration are written.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ArgList {
    /// In a type, which names every parameter without a default.
    Type,
    /// In a turbofish, which may stop short: the rest are inferred.
    Turbofish,
}

/// What an associated type named off `Self` or a type parameter is, before
/// its own arguments are applied.
enum AssocTarget {
    /// A binding, its own parameters open, and the trait declaring it where
    /// one is known.
    Family {
        owner: Option<DefId>,
        family: TypeId,
    },
    /// A projection off `base`.
    Projection { base: TypeId, owner: DefId },
}

impl<H: CompilerHost> Elaborator<'_, H> {
    pub(super) fn resolve_type(&mut self, ty: &Type) -> TypeId {
        self.resolve_type_writing(ty, ArgList::Type)
    }

    /// The type a turbofish names (`Box::<i32>::new`), with a `_` for each
    /// parameter it stops short of.
    pub(super) fn resolve_turbofish_type(&mut self, ty: &Type) -> TypeId {
        self.with_writable_holes(|e| e.resolve_type_writing(ty, ArgList::Turbofish))
    }

    /// [`Self::resolve_type`] of a `ty` whose own arguments are written as `list`.
    fn resolve_type_writing(&mut self, ty: &Type, list: ArgList) -> TypeId {
        let head = match ty {
            Type::Named(NamedType { id, name, span, .. })
            | Type::Generic(GenericType { id, name, span, .. })
            | Type::TypePackSpread(NamedType { id, name, span, .. }) => Some((*id, name, *span)),
            Type::NamespacedGeneric(namespaced) => {
                Some((namespaced.id, &namespaced.name, namespaced.name_span))
            }
            Type::Function(_)
            | Type::Reference(_)
            | Type::MutReference(_)
            | Type::Tuple(_)
            | Type::Infer(_)
            | Type::Error(_) => None,
        };
        if let Some((id, name, span)) = head
            && let Some(error) = TypeError::not_a_type_at(&self.tysys.resolutions, id, name, span)
        {
            let _ = self.emit(error);
            return TypeTable::ERROR;
        }
        match ty {
            Type::Named(named) => self.resolve_named_type(named.id, &named.name, named.span, true),
            Type::Generic(generic) => {
                let (name, args) = (&generic.name, &generic.args);
                self.resolve_generic_type(generic.id, name, args, list, generic.span)
            }
            Type::Function(func_ty) => {
                let params: Vec<TypeId> = func_ty
                    .params
                    .iter()
                    .map(|p| self.resolve_type(p))
                    .collect();
                let return_type = self.resolve_type(&func_ty.return_type);
                // Resolve effect names in function type position
                let effects = self.resolve_effects(&func_ty.effects);
                self.tysys.type_table.borrow_mut().make_function_with_mut(
                    func_ty.is_mut,
                    params,
                    return_type,
                    effects,
                )
            }
            Type::Tuple(elements) => {
                let mut elem_types = Vec::with_capacity(elements.len());
                for element in elements {
                    let resolved = self.resolve_type(element);
                    // A pack a space has bound to its arguments' tuple splices
                    // them here, as `[..X]` at `X = [i32, bool]` is `[i32, bool]`.
                    match element {
                        // A spread that resolved to nothing leaves no arity.
                        Type::TypePackSpread(..) if resolved == TypeTable::ERROR => {
                            return TypeTable::ERROR;
                        }
                        Type::TypePackSpread(..) => elem_types
                            .extend(self.tysys.type_table.borrow().elem_types_or_self(resolved)),
                        _ => elem_types.push(resolved),
                    }
                }
                self.tysys.type_table.borrow_mut().make_tuple(elem_types)
            }
            Type::Reference(inner) => {
                let inner_type = self.resolve_type(inner);
                self.tysys.type_table.borrow_mut().make_ref(inner_type)
            }
            Type::MutReference(inner) => {
                let inner_type = self.resolve_type(inner);
                self.tysys.type_table.borrow_mut().make_mut_ref(inner_type)
            }
            Type::NamespacedGeneric(namespaced) => {
                self.resolve_namespaced_generic_type(namespaced, list)
            }
            Type::TypePackSpread(spread) => {
                let (name, span) = (&spread.name, &spread.span);
                if let Some(type_id) = self.repeat_pack_at(spread.id, name) {
                    if self.tysys.type_table.borrow().is_tuple(type_id) {
                        return type_id;
                    }
                    let element = self.resolve_named_type(spread.id, name, *span, false);
                    return self
                        .tysys
                        .type_table
                        .borrow_mut()
                        .map_pack(type_id, element);
                }
                if let Some(type_id) = self.binder_at(spread.id, name) {
                    let mut table = self.tysys.type_table.borrow_mut();
                    if table.is_tuple(type_id) {
                        return type_id;
                    }
                    // A family's pack parameter is rejected where it is declared
                    // and stands as a plain parameter, which spreads into nothing.
                    if !table.is_type_pack(type_id) {
                        return TypeTable::ERROR;
                    }
                    table.plain_pack(type_id)
                } else {
                    let element = self.resolve_named_type(spread.id, name, *span, false);
                    if element != TypeTable::UNKNOWN {
                        let _ = self.emit(TypeError::RepeatOutsideSignature {
                            element: name.clone(),
                            span: *span,
                        });
                    }
                    TypeTable::ERROR
                }
            }
            Type::Infer(span) => match self.infer_holes.written_as {
                WrittenHole::Variable => self.written_hole(*span),
                WrittenHole::Omitted => TypeTable::UNKNOWN,
                WrittenHole::Refused => {
                    let _ = self.emit(TypeError::InferPlaceholderNotAllowed { span: *span });
                    TypeTable::ERROR
                }
            },
            // Parser error-recovery placeholder: the syntax error was already
            // reported, so resolve to the error type to suppress cascades.
            Type::Error(_) => TypeTable::ERROR,
        }
    }

    /// The bounds `of` carries in this frame: those the frame puts on it, and
    /// on a projection those its declaration does
    /// ([`Self::declared_projection_bounds`]) and those a bound on its base
    /// asks of it ([`Self::asked_projection_bounds`]). Whatever reads a type's
    /// bounds reads them here.
    pub(super) fn frame_bounds(&mut self, of: BoundsOf) -> Vec<ScopedBound> {
        let mut bounds = {
            let table = self.tysys.type_table.borrow();
            self.annotate_ctx.trait_ctx.bounds(&table, of)
        };
        if let BoundsOf::Type(ty) = of {
            bounds.extend(self.declared_projection_bounds(ty));
            bounds.extend(self.asked_projection_bounds(ty));
        }
        bounds
    }

    /// The bounds that those on the projection `ty`'s base put on it, empty
    /// for any other type: `T: Holder<Item: Ord>` puts `Ord` on `T::Item`.
    fn asked_projection_bounds(&mut self, ty: TypeId) -> Vec<ScopedBound> {
        let ResolvedType::AssocTypeProjection {
            param_id: base,
            assoc_name,
            owning_trait,
            trait_args,
            ..
        } = self.tysys.type_table.borrow().get(ty).clone()
        else {
            return Vec::new();
        };
        let trait_env = Arc::clone(&self.tysys.trait_env);
        let mut asked = Vec::new();
        for (bound, space) in self.bounds_reached(BoundsOf::Type(base)) {
            // Reported where it is written.
            let Some(decl) = self.trait_decl_of(&bound) else {
                continue;
            };
            let mut on_member: Vec<ast::TraitBound> = Vec::new();
            for member in trait_env.asked_members(&decl, &bound) {
                if let DeclaredAsk::Bounds(bounds) = member.asks
                    && (member.declaring, &member.name) == (owning_trait, &assoc_name)
                {
                    on_member.extend(bounds.into_iter().cloned());
                }
            }
            if on_member.is_empty()
                || !self.reaches_at(base, &bound, &space, owning_trait, &trait_args)
            {
                continue;
            }
            let mut written_in = space;
            written_in.extend(bound.space.iter().cloned());
            asked.extend((on_member.into_iter()).map(|on_member| {
                ScopedBound::new(on_member, bound.self_binding).in_space(written_in.clone())
            }));
        }
        asked
    }

    /// Which of the trait bounds `of` names declares `assoc_name`, making
    /// `base::assoc_name` mean `<base as ThatTrait>::assoc_name`.
    /// Resolution needs the qualifier: one type may implement two traits that
    /// declare the same associated-type name.
    pub(super) fn bound_declaring_assoc_type(
        &mut self,
        of: BoundsOf,
        assoc_name: &str,
    ) -> Option<DefId> {
        let bounds = self.frame_bounds(of);
        self.tysys.trait_env.bound_declaring_assoc_type(
            &bounds,
            assoc_name,
            &self.tysys.resolutions,
        )
    }

    /// The identity an impl header names: the trait, plus the arguments it
    /// writes beyond the declared defaults — `impl Add<Cm> for Cm` is the bare
    /// instantiation a bound reaches, `impl Add<Inch> for Cm` keys its own.
    pub(super) fn impl_trait_ref(
        &mut self,
        trait_type: &ast::Type,
        target: &ast::Type,
        trait_decl: DefId,
    ) -> TraitRef {
        let Some(header) = self.tysys.trait_env.decl_header_of(&trait_decl) else {
            return TraitRef::bare(trait_decl);
        };
        let written = written_arg_nodes(trait_type);
        let kept =
            non_default_arg_count(written, target, &header.defaults, &self.tysys.resolutions);
        let args = written
            .iter()
            .take(kept)
            .map(|arg| self.resolve_type(arg))
            .collect();
        TraitRef::new(trait_decl, args)
    }

    /// Report `T::Output` where two of `T`'s bounds declare `Output`, and say
    /// whether it did — answering with the first is a coin toss the writer
    /// never made. Supertraits do not count: a direct bound wins there.
    fn report_ambiguous_assoc_type(
        &mut self,
        of: BoundsOf,
        param_name: &str,
        assoc_name: &str,
        span: Span,
    ) -> bool {
        let bounds = self.frame_bounds(of);
        let declaring: Vec<(&ScopedBound, DefId)> = self
            .tysys
            .trait_env
            .bounds_on_declaring_trait(&bounds, assoc_name, &self.tysys.resolutions)
            .into_iter()
            .map(|(at, decl)| (&bounds[at], decl))
            .collect();
        if declaring.len() < 2 {
            return false;
        }
        // Bounds a frame took from several binders may state one trait twice;
        // it answers one way. Only bounds on one trait can be that, so only
        // theirs have their arguments read, each with its defaults filled:
        // `Tr` and `Tr<T>` under `trait Tr<U = Self>` are one instantiation.
        let decls: Vec<DefId> = declaring.iter().map(|&(_, decl)| decl).collect();
        let mut traits_seen: Vec<TraitRef> = Vec::new();
        let declaring: Vec<&ScopedBound> = declaring
            .into_iter()
            .filter(|&(bound, decl)| {
                if decls.iter().filter(|&&other| other == decl).count() < 2 {
                    return true;
                }
                let written = self.bound_args_where_written(bound, &ParamSpace::new());
                // One naming no type is reported where it is written.
                let Some(args) = self.trait_args_at(decl, of.base(), &written) else {
                    return true;
                };
                let trait_ref = TraitRef::new(decl, args);
                let fresh = !traits_seen.contains(&trait_ref);
                traits_seen.push(trait_ref);
                fresh
            })
            .map(|(bound, _)| bound)
            .collect();
        if declaring.len() < 2 {
            return false;
        }
        // Bounds pinning the name to one type still make `T::Output` a second
        // spelling of it, so the report names the type to write instead.
        let pins: Vec<Option<FqTypeName>> = declaring
            .iter()
            .map(|bound| {
                bound
                    .assoc_types
                    .iter()
                    .find(|constraint| constraint.name == assoc_name)
                    .map(|constraint| written_type_arg(&constraint.ty, &self.tysys.resolutions))
            })
            .collect();
        let agreed = pins
            .iter()
            .all(|pin| pin.is_some() && *pin == pins[0])
            .then(|| pins[0].as_ref().map(FqTypeName::to_display))
            .flatten();
        let family = declaring.iter().any(|bound| {
            self.trait_decl_of(bound)
                .and_then(|decl| self.tysys.trait_env.assoc_type_decl(&decl, assoc_name))
                .is_some_and(|decl| !decl.type_params.is_empty())
        });
        let traits: Vec<String> = declaring
            .iter()
            .map(|bound| {
                self.tysys
                    .bound_written(bound)
                    .map_or_else(|| bound.name.clone(), |named| named.to_display())
            })
            .collect();
        let binders = &self.annotate_ctx.trait_ctx.type_params;
        let local_items = &self.sem.decls.fn_local_items;
        #[expect(
            clippy::disallowed_methods,
            reason = "a suggested name is a spelling no walk visits, and must shadow nothing"
        )]
        let fresh = PIN_NAMES.iter().filter(|name| {
            !binders.contains_key(**name)
                && !local_items.contains_key(**name)
                && **name != param_name
                && self
                    .tysys
                    .resolutions
                    .resolve_in(&self.current_module_source, name)
                    .is_none()
        });
        let pinned = traits
            .iter()
            .zip(fresh)
            .map(|(spelled, fresh)| pin_assoc(spelled, assoc_name, fresh))
            .collect();
        let _ = self.emit(TypeError::AmbiguousAssocType {
            assoc: assoc_name.to_string(),
            param: param_name.to_string(),
            traits,
            pinned,
            agreed,
            family,
            span,
        });
        true
    }

    /// Which trait declares `assoc_name` for the `impl` block being elaborated:
    /// the trait it names, or the supertrait the name is inherited from.
    fn self_trait_declaring_assoc_type(&self, assoc_name: &str) -> Option<DefId> {
        let self_trait = self.annotate_ctx.trait_ctx.self_trait?;
        self.tysys
            .trait_env
            .trait_declaring_assoc_type(&self_trait, assoc_name)
    }

    /// Resolve a namespaced generic type like `ns::Type<T>` or `Self::Output`
    fn resolve_namespaced_generic_type(
        &mut self,
        namespaced: &NamespacedGenericType,
        list: ArgList,
    ) -> TypeId {
        if !self.projects(namespaced) {
            return self.resolve_namespace_member(namespaced, list);
        }
        let projected = self.resolve_written_projection(namespaced);
        // The site is read again wherever its declaration is replayed, at the
        // types of whoever replays it.
        if projected != TypeTable::ERROR
            && let Resolution::Projection(_) = self.tysys.resolutions.get(namespaced.id)
            && self.annotate_ctx.trait_ctx.stands_on_its_own()
        {
            (self.tysys.type_table.borrow_mut()).declare_projection(namespaced.id, projected);
        }
        projected
    }

    /// The associated type `namespaced` names off `Self` or a type parameter.
    fn resolve_written_projection(&mut self, namespaced: &NamespacedGenericType) -> TypeId {
        let Some(target) = self.assoc_target(namespaced) else {
            return TypeTable::ERROR;
        };
        match target {
            // A binding a type supplies is read where its impl stands, which
            // this frame does not see.
            AssocTarget::Family { owner, family } => {
                let site = FamilySite {
                    base: self.assoc_base(namespaced),
                    trait_args: None,
                };
                let Some(args) = self.assoc_args(namespaced, owner, &site) else {
                    return TypeTable::ERROR;
                };
                // One no declaration is known for takes no arguments.
                let Some(owner) = owner else {
                    return family;
                };
                self.tysys.type_table.borrow_mut().instantiate_family(
                    owner,
                    &namespaced.name,
                    family,
                    &args,
                )
            }
            // One whose trait's arguments name no type is no type: the
            // argument that names none is reported where it is written.
            AssocTarget::Projection { base, owner } => {
                let Some(trait_args) = self.trait_args_for(BoundsOf::Type(base), owner) else {
                    return TypeTable::ERROR;
                };
                let site = FamilySite {
                    base,
                    trait_args: Some(trait_args.clone()),
                };
                let Some(args) = self.assoc_args(namespaced, Some(owner), &site) else {
                    return TypeTable::ERROR;
                };
                self.make_projection_at(base, trait_args, owner, &namespaced.name, &args)
            }
        }
    }

    /// The type `namespaced` projects off: `Self` or the type parameter it
    /// names.
    fn assoc_base(&self, namespaced: &NamespacedGenericType) -> TypeId {
        let trait_ctx = &self.annotate_ctx.trait_ctx;
        if namespaced.namespace == "Self" {
            return trait_ctx
                .self_type
                .expect("a `Self::X` naming a binding is read where `Self` is bound");
        }
        self.projected_binder(namespaced)
            .expect("`projects` reached the binder")
            .type_id
    }

    /// The binder `namespaced`'s namespace reaches at its own site, not by its
    /// spelling: a trait parameter replayed under an outer one of its name
    /// shadows it only where the replay is written.
    fn projected_binder(&self, namespaced: &NamespacedGenericType) -> Option<&BinderInScope> {
        self.annotate_ctx.trait_ctx.binder_reached_at(
            &self.tysys.resolutions,
            namespaced.id,
            &namespaced.namespace,
        )
    }

    /// The arguments `namespaced` writes for its associated type's own
    /// parameters, as many as `owner`'s declaration takes and each meeting the
    /// bounds the declaration gives its parameter at `site`, or `None` once the
    /// count is reported wrong.
    fn assoc_args(
        &mut self,
        namespaced: &NamespacedGenericType,
        owner: Option<DefId>,
        site: &FamilySite,
    ) -> Option<Vec<TypeId>> {
        let params = owner
            .and_then(|owner| {
                self.tysys
                    .trait_env
                    .assoc_type_decl(&owner, &namespaced.name)
            })
            .map(|decl| decl.type_params.clone())
            .unwrap_or_default();
        if params.len() != namespaced.args.len() {
            let _ = self.emit(TypeError::TypeArgumentCount {
                name: namespaced_name(&namespaced.namespace, &namespaced.name),
                expected: params.len(),
                found: namespaced.args.len(),
                span: namespaced.span,
            });
            return None;
        }
        let Some(owner) = owner.filter(|_| !params.is_empty()) else {
            return Some(Vec::new());
        };
        let args: Vec<TypeId> = namespaced
            .args
            .iter()
            .map(|ty| self.resolve_type(ty))
            .collect();
        let owed = self.param_bounds_at(owner, &namespaced.name, site, &args);
        for (((param, &arg), written), bounds) in
            params.iter().zip(&args).zip(&namespaced.args).zip(owed)
        {
            self.enforce_declared_bounds(arg, bounds, &param.name, written.span());
        }
        Some(args)
    }

    /// What `namespaced` names off `Self` or a type parameter, with the trait
    /// declaring it: a binding a type or the frame supplies, or a projection
    /// to build. `None` once it is reported as naming nothing.
    fn assoc_target(&mut self, namespaced: &NamespacedGenericType) -> Option<AssocTarget> {
        // Handle Self::AssociatedType
        if namespaced.namespace == "Self" {
            let declared = self.self_trait_declaring_assoc_type(&namespaced.name);
            // What the impl in hand binds it to, a sibling written later too.
            if let Some(family) = self.impl_binding(&namespaced.name) {
                return Some(AssocTarget::Family {
                    owner: declared,
                    family,
                });
            }
            // One it binds but cannot say yet is asked inside itself, which no
            // impl elsewhere answers for it.
            if (self.annotate_ctx.trait_ctx.assoc_type_bindings).binds(&namespaced.name) {
                let _ = self.unknown_namespaced_type("Self", &namespaced.name, namespaced.span);
                return None;
            }
            // Where the frame stands at the trait's arguments, the impl at those
            // answers: a type may implement the trait at others too.
            if let Some(self_type) = self.annotate_ctx.trait_ctx.self_type
                && let Some(owner) = declared
                && let Some(family) = self
                    .self_trait_args_of(self_type, owner)
                    .into_iter()
                    .find_map(|args| {
                        self.tysys.type_table.borrow_mut().answer_projection(
                            self_type,
                            &owner,
                            Some(&args),
                            &namespaced.name,
                            &[],
                        )
                    })
            {
                return Some(AssocTarget::Family {
                    owner: Some(owner),
                    family,
                });
            }
            if let Some(self_type) = self.annotate_ctx.trait_ctx.self_type
                && let Some((owner, family)) = self.assoc_bound_by_type(self_type, &namespaced.name)
            {
                return Some(AssocTarget::Family {
                    owner: Some(owner),
                    family,
                });
            }
            // `Self` is a generic instance (`Cell<T>` elaborating a default body
            // it does not override), so the concrete-keyed lookup above is
            // skipped. The generic definition still answers: it substitutes the
            // instance's own arguments, which may themselves be type parameters.
            //
            // Qualified by the trait being implemented — or the supertrait that
            // declares the name — because the unqualified form gives up when two
            // traits declare it differently (WEP-2026-08-12).
            if let Some(self_type) = self.annotate_ctx.trait_ctx.self_type {
                let found = {
                    let mut table = self.tysys.type_table.borrow_mut();
                    declared
                        .and_then(|trait_key| {
                            let family = table.answer_projection(
                                self_type,
                                &trait_key,
                                None,
                                &namespaced.name,
                                &[],
                            )?;
                            Some((trait_key, family))
                        })
                        .or_else(|| table.member_by_name(self_type, &namespaced.name))
                };
                if let Some((owner, family)) = found {
                    return Some(AssocTarget::Family {
                        owner: Some(owner),
                        family,
                    });
                }
            }
            // A parameter standing in for `Self` carries the frame's bounds, so
            // `Self::Base` at `T: Constrained` asks what `T::Base` asks: what a
            // bound on the declaring trait binds it to, `T: Constrained<Base =
            // u8>`, else the projection. Where the bounds declare it, the
            // trait this frame is written in answers first: two of them may
            // each declare the name.
            if let Some(self_type) = self.annotate_ctx.trait_ctx.self_type
                && let Some(owner) = declared
                && let Some(family) = self.frame_projection_of_trait(
                    BoundsOf::Type(self_type),
                    owner,
                    None,
                    &namespaced.name,
                )
            {
                return Some(AssocTarget::Family {
                    owner: Some(owner),
                    family,
                });
            }
            if let Some(self_type) = self.annotate_ctx.trait_ctx.self_type
                && let Some(owner) = self
                    .bound_declaring_assoc_type(BoundsOf::Type(self_type), &namespaced.name)
                    .map(|bounds_owner| declared.unwrap_or(bounds_owner))
            {
                return Some(AssocTarget::Projection {
                    base: self_type,
                    owner,
                });
            }
            // `Self` implements the trait its frame stands in, whatever its
            // shape: `&mut P` is no declaration to register a definition
            // under, and carries no bound of its own.
            if let Some(self_type) = self.annotate_ctx.trait_ctx.self_type
                && let Some(owner) = declared
                && self
                    .tysys
                    .type_table
                    .borrow()
                    .contains_type_param(self_type)
            {
                return Some(AssocTarget::Projection {
                    base: self_type,
                    owner,
                });
            }
            let _ = self.unknown_namespaced_type("Self", &namespaced.name, namespaced.span);
            return None;
        }

        // Handle T::AssociatedType where T is a type parameter in scope
        let binder = *self
            .projected_binder(namespaced)
            .expect("`projects` reached the binder");
        self.project_off(BoundsOf::Binder(binder.key()), namespaced)
    }

    /// Each argument list the frame's trait stands at `owner` at on
    /// `self_type`: its own where it is `owner`, else the ones it reaches that
    /// supertrait at. Empty where the frame stands at none.
    fn self_trait_args_of(&mut self, self_type: TypeId, owner: DefId) -> Vec<Vec<TypeId>> {
        let trait_ctx = &self.annotate_ctx.trait_ctx;
        let args = trait_ctx.self_trait_args.clone();
        let Some(self_trait) = trait_ctx.self_trait.filter(|_| !args.is_empty()) else {
            return Vec::new();
        };
        if self_trait == owner {
            return vec![args];
        }
        // A clause may name the projection being resolved, as its argument.
        self.unless_on_walk(
            |scope| &mut scope.bound_args_stack,
            (self_type, owner),
            |e| Some(e.supertrait_args(self_type, self_trait, &args, owner)),
        )
        .unwrap_or_default()
    }

    /// `ns::Type` / `ns::Type<args>`, where `ns` is a namespace import or an
    /// interface declaring `Type`.
    fn resolve_namespace_member(
        &mut self,
        namespaced: &NamespacedGenericType,
        list: ArgList,
    ) -> TypeId {
        // The alias belongs to whichever module wrote this node, so a type a
        // travelled expression spells `ns::Type` reads its author's `use ns`.
        // The resolve walk answered an interface's type at the site.
        if self
            .namespace_alias_source(&namespaced.namespace, namespaced.id)
            .is_some()
            || self
                .tysys
                .resolutions
                .declared_if_walked(namespaced.id)
                .is_some()
        {
            // Resolve the `ns$Type` alias, which the import tier scopes to the
            // namespace's own module. Mirrors `canonical_ns_ref` for idents.
            let alias = namespace_member_alias(&namespaced.namespace, &namespaced.name);
            if namespaced.args.is_empty() {
                self.resolve_named_type(namespaced.id, &alias, namespaced.span, true)
            } else {
                let args = &namespaced.args;
                self.resolve_generic_type(namespaced.id, &alias, args, list, namespaced.span)
            }
        } else {
            self.unknown_namespaced_type(&namespaced.namespace, &namespaced.name, namespaced.span)
        }
    }

    /// What a concrete `base` itself binds `assoc` to, and the trait declaring
    /// it. A base still carrying a type parameter binds nothing yet, so the
    /// frame's bounds answer instead.
    fn assoc_bound_by_type(&self, base: TypeId, assoc: &str) -> Option<(DefId, TypeId)> {
        if self.tysys.type_table.borrow().contains_type_param(base) {
            return None;
        }
        self.tysys
            .type_table
            .borrow_mut()
            .member_by_name(base, assoc)
    }

    /// The associated type `namespaced` names, projected off the type its
    /// namespace names, which `of`'s bounds answer for.
    fn project_off(
        &mut self,
        of: BoundsOf,
        namespaced: &NamespacedGenericType,
    ) -> Option<AssocTarget> {
        let base_type_id = of.base();
        if let Some((owner, family)) = self.assoc_bound_by_type(base_type_id, &namespaced.name) {
            return Some(AssocTarget::Family {
                owner: Some(owner),
                family,
            });
        }
        // Telling two bounds on one trait apart reads their arguments, which
        // may project this name again; that ask reports nothing, since this
        // one reports what it finds.
        let ambiguous = self.unless_on_walk(
            |scope| &mut scope.ambiguity_stack,
            (base_type_id, namespaced.name.clone()),
            |e| {
                Some(e.report_ambiguous_assoc_type(
                    of,
                    &namespaced.namespace,
                    &namespaced.name,
                    namespaced.span,
                ))
            },
        );
        if ambiguous == Some(true) {
            return None;
        }
        let declared = self.bound_declaring_assoc_type(of, &namespaced.name);
        // What the frame's bounds bind it to, where they say: `I:
        // IntoIterator<Item = u8>` answers `I::Item` directly.
        if let Some(family) = self.frame_projection(of, &namespaced.name) {
            return Some(AssocTarget::Family {
                owner: declared,
                family,
            });
        }
        // The frame puts no bound on the base, so what the base itself
        // carries answers: a projection travels with its own.
        let found =
            declared.or_else(|| self.projection_member_owner(base_type_id, &namespaced.name));
        if let Some(owner) = found {
            return Some(AssocTarget::Projection {
                base: base_type_id,
                owner,
            });
        }
        let _ =
            self.unknown_namespaced_type(&namespaced.namespace, &namespaced.name, namespaced.span);
        None
    }

    /// The trait declaring `assoc` among the bounds projection `base` carries,
    /// or `None` where `base` is no projection or none declares it.
    fn projection_member_owner(&mut self, base: TypeId, assoc: &str) -> Option<DefId> {
        let ResolvedType::AssocTypeProjection {
            owning_trait,
            assoc_name,
            ..
        } = self.tysys.type_table.borrow().get(base).clone()
        else {
            return None;
        };
        let sig = self.assoc_type_sig(owning_trait, &assoc_name)?;
        sig.bounds.iter().find_map(|bound| {
            self.tysys
                .trait_env
                .trait_declaring_assoc_type(&bound.trait_.decl, assoc)
        })
    }

    /// The types a turbofish supplies, on a call or on a path segment
    /// (`Option::<i32>::None`, `Bx::<_>::make`). One naming what is not a type
    /// here, an `interface`, a `trait` or a type this module never imported,
    /// is rejected as an annotation's is, since `unknown` would satisfy every
    /// bound in silence.
    pub(super) fn resolve_turbofish_args(&mut self, args: &[Type]) -> Vec<TypeId> {
        self.with_writable_holes(|e| args.iter().map(|ty| e.resolve_type(ty)).collect())
    }

    /// Run `resolve` where a `_` the source wrote is a variable.
    pub(super) fn with_writable_holes<R>(&mut self, resolve: impl FnOnce(&mut Self) -> R) -> R {
        self.with_written_holes(WrittenHole::Variable, resolve)
    }

    /// Run `resolve` where a `_` the source wrote means `written_as`.
    pub(super) fn with_written_holes<R>(
        &mut self,
        written_as: WrittenHole,
        resolve: impl FnOnce(&mut Self) -> R,
    ) -> R {
        let outer = std::mem::replace(&mut self.infer_holes.written_as, written_as);
        let resolved = resolve(self);
        self.infer_holes.written_as = outer;
        resolved
    }

    /// The type a named reference site resolves to.
    ///
    /// `site` is what decides which declaration is meant; `name` is carried
    /// for the binder tiers the walk does not answer for — `Self` and the type
    /// parameters in the frame — and for the diagnostic.
    pub(super) fn resolve_named_type(
        &mut self,
        site: AstId,
        name: &str,
        span: Span,
        enforce_arity: bool,
    ) -> TypeId {
        self.resolve_named_type_at(Some(site), name, span, enforce_arity)
    }

    /// The type arguments an application of `def` supplies, one per parameter:
    /// each slot the site left out taken from the declaration's default, or a
    /// `_` where a turbofish stops short of a parameter without one. `None`
    /// once arguments that do not fit the parameters are reported.
    ///
    /// A written argument resolves at the use site and a default under the
    /// declaration, which is the whole point of filling them apart.
    pub(super) fn type_args_of_application(
        &mut self,
        def: DefId,
        name: &str,
        args: &[Type],
        list: ArgList,
        span: Span,
    ) -> Option<Vec<TypeId>> {
        let params = self
            .type_lookup()
            .declared_generic_params(def)
            .map_or_else(Vec::new, <[ast::GenericParam]>::to_vec);
        // An effect parameter takes no argument, but keeps its slot in `params`.
        let positional: Vec<(usize, &ast::GenericParam)> = (params.iter().enumerate())
            .filter(|(_, p)| !p.is_effect)
            .collect();
        let mut resolved: Vec<TypeId> = args.iter().map(|t| self.resolve_type(t)).collect();
        // Before the count: the surplus of a pack written flat is its elements.
        for ((&(_, param), &arg), written) in positional.iter().zip(&resolved).zip(args) {
            if param.is_pack && !self.fills_pack(arg) {
                let _ = self.emit(TypeError::PackArgNotTuple {
                    name: name.to_string(),
                    pack: param.name.clone(),
                    span: written.span(),
                });
                return None;
            }
        }
        if self.reject_surplus_turbofish(name, positional.len(), args.len(), span) {
            return None;
        }
        let omitted = &positional[args.len()..];
        let unwritten: Vec<String> = (omitted.iter())
            .filter(|(_, p)| p.default.is_none())
            .map(|(_, p)| p.name.clone())
            .collect();
        if list == ArgList::Type && !unwritten.is_empty() {
            let _ = self.emit(TypeError::UnwrittenTypeArgs {
                name: name.to_string(),
                params: unwritten,
                span,
            });
            return None;
        }
        for &(slot, param) in omitted {
            let filled = if param.default.is_some() {
                // What is wrong with a default is reported at the declaration.
                self.declared_default_type_arg(def, slot, &resolved)
                    .unwrap_or(TypeTable::ERROR)
            } else {
                self.resolve_type(&Type::Infer(span))
            };
            resolved.push(filled);
        }
        Some(resolved)
    }

    /// Whether `arg` can stand for a declaration's pack: a tuple, or a type
    /// still to be answered.
    fn fills_pack(&self, arg: TypeId) -> bool {
        let table = self.tysys.type_table.borrow();
        table.is_tuple(arg)
            || table.is_infer_var(arg)
            || table.receiver_head_awaits_substitution(arg)
            || matches!(arg, TypeTable::ERROR | TypeTable::UNKNOWN)
    }

    /// Report each default naming its own or a later parameter, which no
    /// argument has settled when the default is read.
    pub(super) fn report_forward_type_param_defaults(&self, params: &[ast::GenericParam]) {
        for (slot, referenced) in forward_type_param_defaults(params) {
            let _ = self.emit(TypeError::ForwardTypeParamDefault {
                param: params[slot].name.clone(),
                referenced,
                span: params[slot]
                    .default
                    .as_ref()
                    .expect("only a default names a parameter")
                    .span(),
            });
        }
    }

    /// Whether `def`'s declared defaults can be expanded at all: each names
    /// only parameters to its left, and the walk they set off terminates.
    pub(super) fn type_param_defaults_are_ordered(&mut self, def: DefId) -> bool {
        if let Some(&ordered) = self.checked_type_param_defaults.get(&def) {
            return ordered;
        }
        let Some(params) = self
            .type_lookup()
            .declared_generic_params(def)
            .map(<[ast::GenericParam]>::to_vec)
        else {
            return true;
        };
        if !self.type_lookup().type_param_defaults_terminate(def) {
            let name = self.tysys.resolutions.defs().name(def).to_string();
            let span = params
                .iter()
                .filter_map(|p| p.default.as_ref())
                .map(ast::Type::span)
                .next()
                .expect("a cycle through defaults needs a default");
            let _ = self.emit(TypeError::RecursiveTypeParamDefault { name, span });
            self.checked_type_param_defaults.insert(def, false);
            return false;
        }
        let ordered = forward_type_param_defaults(&params).is_empty();
        self.checked_type_param_defaults.insert(def, ordered);
        ordered
    }

    /// The type `def`'s slot takes from the `= Default` it declared, given the
    /// arguments `settled` ahead of it. `None` when the slot declares none, or
    /// the default names nothing this declaration can answer.
    ///
    /// Resolved with only the parameters `settled` covers in scope, so a
    /// default naming a parameter to its left (`struct Pair<A, B = A>`) stands
    /// for that parameter's argument and never for what the use site happens to
    /// call it.
    pub(super) fn declared_default_type_arg(
        &mut self,
        def: DefId,
        slot: usize,
        settled: &[TypeId],
    ) -> Option<TypeId> {
        // Asked here rather than by each caller: an ill-ordered declaration
        // answers nothing, and the one diagnostic that names why belongs to it
        // however the application reached it.
        if !self.type_param_defaults_are_ordered(def) {
            return None;
        }
        let params = self.type_lookup().declared_generic_params(def)?;
        let default = params.get(slot)?.default.clone()?;
        let space = ParamRef::space(params, settled, &self.tysys.resolutions);
        let (resolved, names_param) = self.with_type_param_args(&space, |e| {
            let names_param = matches!(&default, Type::Named(named)
                if e.binder_at(named.id, &named.name).is_some());
            (e.resolve_type(&default), names_param)
        });
        if resolved == TypeTable::ERROR {
            return None;
        }
        // A parameter whose argument the site left open is known all the same.
        if resolved == TypeTable::UNKNOWN && !names_param {
            // Nothing else reports a default: no application writes it, so the
            // name that reached nothing is named at the declaration instead.
            let _ = self.emit(TypeError::UnknownType {
                name: self.get_type_name(&default),
                span: default.span(),
            });
            return None;
        }
        Some(resolved)
    }

    /// The type the parameter the resolver bound `site` to stands for here,
    /// wherever the frame has moved it: a method's parameter shadowing an
    /// impl's letter is not the parameter the impl's bounds name.
    pub(super) fn binder_at(&self, site: AstId, name: &str) -> Option<TypeId> {
        let trait_ctx = &self.annotate_ctx.trait_ctx;
        let held = trait_ctx.binder_at(&self.tysys.resolutions, site, name)?;
        Some(held.type_id)
    }

    /// The pack minted for the `..name` written at `site`, where `name` names
    /// no pack.
    pub(super) fn repeat_pack_at(&self, site: AstId, name: &str) -> Option<TypeId> {
        let trait_ctx = &self.annotate_ctx.trait_ctx;
        let held = trait_ctx.repeat_pack(&self.tysys.resolutions, site, name)?;
        Some(held.type_id)
    }

    /// Whether `namespaced` projects through `Self` or a parameter rather
    /// than naming a namespace's member.
    fn projects(&self, namespaced: &NamespacedGenericType) -> bool {
        let ns = &namespaced.namespace;
        ns == "Self" || self.projected_binder(namespaced).is_some()
    }

    fn resolve_named_type_at(
        &mut self,
        site: Option<AstId>,
        name: &str,
        span: Span,
        enforce_arity: bool,
    ) -> TypeId {
        if name == "Self" {
            // A struct's or a variant's `Self` resolves to that declaration;
            // a `trait`'s, an `impl`'s or a resource's to the type in scope.
            if let Some(Resolution::Def(def)) =
                site.and_then(|site| self.tysys.resolutions.walked(site))
            {
                return self.declared_self_type(def).unwrap_or(TypeTable::UNKNOWN);
            }
            return self
                .annotate_ctx
                .trait_ctx
                .self_type
                .unwrap_or(TypeTable::UNKNOWN);
        }

        if let Some(type_id) = site.and_then(|site| self.binder_at(site, name)) {
            return type_id;
        }

        if let Some(def) = self.decl_key_at(site) {
            if let Some(primitive) =
                TypeTable::primitive_of_decl(self.tysys.resolutions.defs(), def)
            {
                return primitive;
            }
            if let Some(expected) = self.bare_generic_type_arity(def) {
                // Every parameter declaring a default makes the bare name the
                // defaulted instantiation; otherwise the site must write them.
                // The application writes no argument, so every slot is filled
                // from the declaration by the one path that fills them.
                if self.type_lookup().every_type_param_defaults(def) {
                    return self.resolve_generic_type_at(site, name, &[], ArgList::Type, span);
                }
                if enforce_arity {
                    let _ = self.emit(TypeError::MissingTypeArguments {
                        name: name.to_string(),
                        expected,
                        span,
                    });
                    return TypeTable::ERROR;
                }
            }
            if let Some(type_id) = self.lookup_newtype_of_decl(def) {
                return type_id;
            }
            if let Some(defined_at) = self
                .lookup_struct_fields_of_decl(def)
                .map(|info| info.defined_at)
                .or_else(|| {
                    self.lookup_variant_case_of_decl(def)
                        .map(|info| info.defined_at)
                })
                .or_else(|| {
                    self.lookup_enum_case_of_decl(def)
                        .map(|info| info.defined_at)
                })
                .or_else(|| {
                    self.lookup_resource_type_of_decl(def)
                        .map(|info| info.defined_at)
                })
            {
                return self.tysys.type_table.borrow().type_id_of_decl(defined_at);
            }
        }
        TypeTable::UNKNOWN
    }

    /// Resolve the base of `decl`, a generic newtype this module declared, in
    /// the declaration's own frame, and record it with the declaration.
    pub(super) fn resolve_generic_newtype_base(&mut self, decl: &ast::Newtype) {
        let def = self.tysys.def_at(decl.id);
        let base = self.sem.decls.local.generic_newtypes[&def]
            .base_type_ast
            .clone();
        let resolved = self
            .enter_decl_params_scope(def, &decl.type_params)
            .resolve_type(&base);
        self.sem.decls.local.generic_newtypes[&def].base_type = Some(resolved);
    }

    /// The instance of the generic newtype `def` over `type_args`: its declared
    /// base at those arguments, each projection answered by this frame. One that
    /// wraps no type is reported at `span`, `None` where every argument is a
    /// variable, a parameter or one an instance was reported over already.
    pub(super) fn generic_newtype_instance(
        &mut self,
        def: DefId,
        type_args: Vec<TypeId>,
        span: Option<Span>,
    ) -> TypeId {
        let gn_info = self
            .lookup_generic_newtype_of_decl(def)
            .cloned()
            .expect("`def` declares a generic newtype");
        // Without a base yet, what its own declaration names leads back to it:
        // no bound holds there for `T::Item` in the base to be read off.
        let declared = gn_info.base_type.unwrap_or_else(|| {
            let slots: Vec<ParamSlot> = gn_info.type_params.iter().map(ParamSlot::from).collect();
            let own = slot_type_ids(def, &slots, &mut self.tysys.type_table.borrow_mut());
            let space = ParamRef::space(&gn_info.type_params, &own, &self.tysys.resolutions);
            self.enter_decl_params_scope(def, &[])
                .with_type_params_bound(&space, |e| e.resolve_type(&gn_info.base_type_ast))
        });
        let base = self.substitute_in_frame(declared, def, &type_args);
        let Some(projection) = self.unanswered_projection(base) else {
            return (self.tysys.type_table.borrow_mut())
                .make_newtype_instance(def, type_args, base);
        };
        if let Some(span) = span {
            let args: Vec<String> = (type_args.iter())
                .map(|&arg| self.tysys.type_id_to_string(arg))
                .collect();
            let name = self.tysys.resolutions.defs().name(def);
            let _ = self.emit(TypeError::NewtypeOverNoType {
                newtype: format!("{name}<{}>", args.join(", ")),
                projection,
                span,
            });
        }
        TypeTable::ERROR
    }

    /// An associated type of a concrete type `ty` holds, which nothing answers.
    fn unanswered_projection(&self, ty: TypeId) -> Option<String> {
        let table = self.tysys.type_table.borrow();
        table
            .assoc_type_projections(ty)
            .into_iter()
            .find(|&projection| {
                let ResolvedType::AssocTypeProjection { param_id, .. } = table.get(projection)
                else {
                    unreachable!("`assoc_type_projections` answers projections")
                };
                !table.contains_type_param(*param_id) && !table.contains_undecided(*param_id)
            })
            .map(|projection| self.tysys.type_id_to_string(projection))
    }

    /// How many type arguments the declaration `def` requires, when it requires
    /// any. The three kinds are asked of one declaration, so "is this generic"
    /// and "whose parameters are these" can never be about two of them.
    pub(super) fn bare_generic_type_arity(&self, def: DefId) -> Option<usize> {
        Some(self.type_lookup().declared_generic_params(def)?.len())
    }

    /// [`Self::bare_generic_type_arity`] of the declaration `receiver` names.
    pub(super) fn receiver_generic_arity(&self, receiver: &ReceiverId) -> Option<usize> {
        self.bare_generic_type_arity(receiver.key().decl()?)
    }

    /// The type a generic application resolves to. `site` names the head's
    /// declaration; `name` is its spelling, for the diagnostics.
    pub(super) fn resolve_generic_type(
        &mut self,
        site: AstId,
        name: &str,
        args: &[Type],
        list: ArgList,
        span: Span,
    ) -> TypeId {
        self.resolve_generic_type_at(Some(site), name, args, list, span)
    }

    fn resolve_generic_type_at(
        &mut self,
        site: Option<AstId>,
        name: &str,
        args: &[Type],
        list: ArgList,
        span: Span,
    ) -> TypeId {
        let def = self.decl_key_at(site);
        let builder =
            def.and_then(|def| self.tysys.type_table.borrow().compiler_generic_builder(def));
        if let Some(make) = builder {
            let [arg] = args else {
                let _ = self.emit(TypeError::ArgumentCountMismatch {
                    expected: 1,
                    found: args.len(),
                    span,
                });
                return TypeTable::ERROR;
            };
            let elem = self.resolve_type(arg);
            let built = make(&mut self.tysys.type_table.borrow_mut(), elem);
            // A copy of a cell is the same cell, so what it holds is never
            // moved out: the other builders' types own what they hold.
            let affine_params = self.annotate_ctx.trait_ctx.affine_params();
            if self.tysys.type_table.borrow().is_cell(built)
                && let Some(affine) = self.affine_subject(false, elem, &affine_params)
            {
                let _ = self.emit(TypeError::AffineArgument {
                    type_name: self.tysys.type_id_to_string(affine),
                    param_name: "T".to_string(),
                    span,
                });
            }
            return built;
        }
        // The kind of the declaration the head names decides which shape is built.
        let Some(def) = def else {
            return self.resolve_generic_type_out_of_scope(site, name, args, list, span);
        };
        // A trait head (`impl Index<i32> for T`) keeps its parameters on
        // its own declaration, so only a type declaration's list is read here.
        let is_newtype = self.lookup_generic_newtype_of_decl(def).is_some();
        if !is_newtype
            && self.lookup_struct_fields_of_decl(def).is_none()
            && self.lookup_variant_case_of_decl(def).is_none()
            && self.lookup_resource_type_of_decl(def).is_none()
        {
            return self.resolve_generic_type_out_of_scope(site, name, args, list, span);
        }
        let Some(type_args) = self.type_args_of_application(def, name, args, list, span) else {
            return TypeTable::ERROR;
        };
        self.check_type_decl_arg_bounds(def, &type_args, span);
        if is_newtype {
            return self.generic_newtype_instance(def, type_args, Some(span));
        }
        // Named by the declaration its head resolved to, the arguments beside
        // it rather than fused into a rendered `Box<i32>` no `impl` header writes.
        self.tysys
            .type_table
            .borrow_mut()
            .make_generic_instance(def, type_args)
    }

    /// The retry a generic application gets when its head names nothing here.
    /// A travelled expression may spell a type only its own module imports
    /// (`entries: TreeMap<K, V> = TreeMap::new()` taken cross-module), and the
    /// aliases that spelling needs are that module's.
    fn resolve_generic_type_out_of_scope(
        &mut self,
        site: Option<AstId>,
        name: &str,
        args: &[Type],
        list: ArgList,
        span: Span,
    ) -> TypeId {
        let Some(home) = self.annotate_ctx.resolving_home.clone() else {
            return TypeTable::UNKNOWN;
        };
        if home == self.current_module_source {
            return TypeTable::UNKNOWN;
        }
        self.with_module_perspective_for(&home, |s| {
            s.resolve_generic_type_at(site, name, args, list, span)
        })
    }

    /// What the projection `base` carries `assoc` bound to (`S::SeqSerializer`
    /// knowing its `Ok`), `None` for any other base.
    pub(super) fn carried_binding(&self, base: TypeId, assoc: &str) -> Option<TypeId> {
        let table = self.tysys.type_table.borrow();
        let ResolvedType::AssocTypeProjection {
            assoc_type_bindings,
            ..
        } = table.get(base)
        else {
            return None;
        };
        assoc_type_bindings
            .iter()
            .find(|(name, _)| name == assoc)
            .map(|(_, type_id)| *type_id)
    }

    /// What this frame knows the projection `base::assoc` to be.
    ///
    /// Two sources answer, in order: the bindings a projection carries
    /// (`S::SeqSerializer` knowing its `Ok`), then the enclosing bound
    /// (`I: IntoIterator<Item = u8>` answers `I::Item`).
    pub(super) fn frame_projection(&mut self, of: BoundsOf, assoc: &str) -> Option<TypeId> {
        if let Some(carried) = self.carried_binding(of.base(), assoc) {
            return Some(carried);
        }
        let owner = self.bound_declaring_assoc_type(of, assoc)?;
        // Two bounds pinning it to each other's (`I: Src<Item = J::Item>, J:
        // Src<Item = I::Item>`) lead back here: the re-entrant ask states
        // nothing, and the projection stays abstract.
        self.unless_on_walk(
            |scope| &mut scope.assoc_binding_stack,
            (of.base(), assoc.to_string()),
            |e| {
                let closure = e.bound_closure_of(of)?;
                let binds = |bound: &ScopedBound| bound.assoc_types.iter().any(|b| b.name == assoc);
                if !closure.iter().any(|(bound, _)| binds(bound)) {
                    return None;
                }
                let trait_args = e.trait_args_in(&closure, of.base(), owner);
                e.projection_in(&closure, of.base(), owner, trait_args.as_deref(), assoc)
            },
        )
    }

    /// Every bound `of` names a projection may be answered from, each with the
    /// parameter space it was written in answered at this frame. A supertrait
    /// binds an assoc type too, so one walk serves every lookup. The bounds
    /// `of` carries itself come first, ahead of every clause they inherit.
    fn bound_closure_of(&mut self, of: BoundsOf) -> Option<Vec<FrameBound>> {
        // A bound's arguments are read while this closure is built, so
        // `T: Uses<T::Item>` asks for it again. The closure cannot answer
        // itself: the re-entrant ask gets nothing, and `T::Item` stays the
        // abstract projection its instantiation settles.
        let binder = match of {
            BoundsOf::Binder(_) => of.base(),
            BoundsOf::Type(ty) => {
                let table = self.tysys.type_table.borrow();
                self.annotate_ctx.trait_ctx.bounded_type(&table, ty)
            }
        };
        let bounds = self.frame_bounds(of);
        self.unless_on_walk(
            |scope| &mut scope.bound_closure_stack,
            binder,
            |e| {
                let mut out: Vec<FrameBound> = Vec::new();
                let mut reached: Vec<FrameBound> = Vec::new();
                for bound in bounds {
                    let Some(decl) = e.trait_decl_of(&bound) else {
                        out.push((bound, Vec::new()));
                        continue;
                    };
                    let written = e.bound_args_where_written(&bound, &ParamSpace::new());
                    let at_decl = e.param_space_of(decl, &written);
                    out.push((bound, at_decl));
                    let inherited = e.inherited_clauses(decl, &written, binder);
                    reached.extend(
                        inherited
                            .into_iter()
                            .map(|(_, clause, space)| (clause, space)),
                    );
                }
                out.extend(reached);
                Some(out)
            },
        )
    }

    /// The space an inherited clause's own bound is written in, reached from
    /// `root`'s parameters standing at `args`, `Self` being `subject`.
    ///
    /// Walking the chain is what carries a site's arguments down to the trait
    /// that declared the clause: each step is written in the one before it, so
    /// resolving them in order is the substitution — there is no spelling to
    /// rewrite (WEP-2026-08-12).
    pub(super) fn inherited_space(
        &mut self,
        root: DefId,
        args: &[TypeId],
        via: &[ViaClause],
        subject: TypeId,
    ) -> ParamSpace {
        // Each step is written in the trait before it, and a parameter's
        // default in its own trait, so each reads `Self::X` as that trait's `X`.
        let mut writer = root;
        let mut space = self.param_space_of_on(subject, root, args);
        for step in via {
            let binding = self.tysys.clause_self_binding(subject, writer, &space);
            let args = self.with_self_binding(binding, |e| {
                e.resolve_in_space(&space, &step.bound.type_args)
            });
            space = self.param_space_of_on(subject, step.decl, &args);
            writer = step.decl;
        }
        space
    }

    /// [`Self::param_space_of`] with `Self` the `subject` `decl` stands on, as
    /// written.
    fn param_space_of_on(&mut self, subject: TypeId, decl: DefId, args: &[TypeId]) -> ParamSpace {
        let binding = SelfBinding::of_static(subject, Some(decl));
        self.with_self_binding(binding, |e| e.param_space_of(decl, args))
    }

    /// `decl`'s declared parameters paired with what `args` answers for them.
    /// A position `args` leaves out stands at its declared default, read against
    /// the positions settled before it: `B<X, Y = i32>` written `B<T>` answers
    /// `Y` with `i32`, and `P<V, W = V>` answers `W` with `V`'s.
    ///
    /// Every parameter enters the space, an unanswered one as [`TypeTable::UNKNOWN`]:
    /// it stands for no type here, and leaving it out would let a same-named
    /// declaration at the reading site answer in its place. A pack answers the
    /// tuple of the arguments it absorbs.
    fn param_space_of(&mut self, decl: DefId, args: &[TypeId]) -> ParamSpace {
        let trait_env = Arc::clone(&self.tysys.trait_env);
        let params = trait_env.trait_type_params(decl);
        let args = self.per_trait_param(decl, args);
        let mut space = ParamSpace::new();
        for (index, param) in params.iter().enumerate() {
            let arg = match (args.get(index).copied().flatten(), param.default.clone()) {
                (Some(arg), _) => arg,
                (None, Some(default)) => {
                    self.resolve_in_space(&space, std::slice::from_ref(&default))[0]
                }
                (None, None) => TypeTable::UNKNOWN,
            };
            space.push((ParamRef::of(decl, &param.name), arg));
        }
        space
    }

    /// Run `body` in the frame `scoped` was written in: `space`, under the
    /// names `scoped` binds itself ([`ScopedBound::space`]), and the `Self` it
    /// meant. Resolving a bound's own types needs all three.
    pub(super) fn in_bound_frame<R>(
        &mut self,
        scoped: &ScopedBound,
        space: &ParamSpace,
        body: impl FnOnce(&mut Self) -> R,
    ) -> R {
        let binding = scoped.self_binding;
        self.with_type_params_bound(space, |e| {
            e.with_type_params_bound(&scoped.space, |e| e.under_self_binding(binding, body))
        })
    }

    /// The arguments `scoped` writes, read in the frame it was written in with
    /// `space` answering for its trait's parameters. A trait's own `Self`
    /// reaches it at its own parameters, which the registered frame holds by
    /// identity: a method parameter's name cannot shadow them.
    pub(super) fn bound_args_where_written(
        &mut self,
        scoped: &ScopedBound,
        space: &ParamSpace,
    ) -> Vec<TypeId> {
        if let Some(owner) = self.trait_decl_of(scoped)
            && self.is_own_self(owner, &scoped.bound)
        {
            let frame = self
                .trait_frame(owner)
                .expect("a trait whose `Self` is in scope has a frame");
            return (frame.params.iter())
                .map(|param| param.expect("a trait's frame binds each of its parameters"))
                .collect();
        }
        self.in_bound_frame(scoped, space, |e| e.written_bound_args(&scoped.bound))
    }

    /// `types` resolved with `space` answering for the names it was written in.
    fn resolve_in_space(&mut self, space: &ParamSpace, types: &[ast::Type]) -> Vec<TypeId> {
        let types = types.to_vec();
        self.with_type_params_bound(space, |e| {
            types.iter().map(|ty| e.resolve_type(ty)).collect()
        })
    }

    /// Report `base::member` as a name that denotes no type.
    fn unknown_namespaced_type(&self, base: &str, member: &str, span: Span) -> TypeId {
        let _ = self.emit(TypeError::UnknownType {
            name: format!("{base}::{member}"),
            span,
        });
        TypeTable::ERROR
    }

    /// The projection `base::assoc` as this frame builds it, or `None` when no
    /// bound on `base` declares `assoc`.
    // The single builder, so one written in a signature and one synthesized for
    // an expression intern to the same type.
    pub(super) fn make_frame_projection(&mut self, base: TypeId, assoc: &str) -> Option<TypeId> {
        let owning_trait = self.bound_declaring_assoc_type(BoundsOf::Type(base), assoc)?;
        let Some(trait_args) = self.trait_args_for(BoundsOf::Type(base), owning_trait) else {
            return Some(TypeTable::ERROR);
        };
        Some(self.make_projection_at(base, trait_args, owning_trait, assoc, &[]))
    }

    /// The projection `<base as owning_trait<trait_args>>::assoc<args>`,
    /// carrying what the declaration's bounds bind, read there.
    // The one place a projection is built from a trait. It interns by its
    // trait arguments and bindings, so those can only be the declaration's
    // read at the site (WEP 2026-08-12).
    pub(super) fn make_projection_at(
        &mut self,
        base: TypeId,
        trait_args: Vec<TypeId>,
        owning_trait: DefId,
        assoc: &str,
        args: &[TypeId],
    ) -> TypeId {
        let site = FamilySite {
            base,
            trait_args: Some(trait_args.clone()),
        };
        let trait_env = Arc::clone(&self.tysys.trait_env);
        let decl = trait_env
            .assoc_type_decl(&owning_trait, assoc)
            .expect("the trait a projection is built under declares its associated type");
        assert_eq!(
            args.len(),
            decl.type_params.len(),
            "a projection of `{assoc}` is built at the arguments its declaration takes"
        );
        // Its bounds are read off the signature, which every projection's
        // reader then finds, whichever pass built the projection.
        self.assoc_type_sig(owning_trait, assoc);
        // Built over the family's own parameters, which a bound may name, then
        // instantiated at `args`.
        let assoc_type_bindings =
            self.with_assoc_params(owning_trait, assoc, &decl.type_params, Some(&site), |e| {
                e.frame_assoc_bindings(&site, owning_trait, assoc, &decl.bounds)
            });
        let mut table = self.tysys.type_table.borrow_mut();
        let bindings_at: Vec<(String, TypeId)> = assoc_type_bindings
            .into_iter()
            .map(|(name, bound)| {
                (
                    name,
                    table.instantiate_family(owning_trait, assoc, bound, args),
                )
            })
            .collect();
        table.make_assoc_type_projection(
            base,
            owning_trait,
            trait_args,
            assoc.to_string(),
            args.to_vec(),
            bindings_at,
        )
    }

    /// The trait `impl_block` implements, and the site its bindings are read
    /// at: its target as `Self`, the arguments its header writes as the
    /// trait's, defaults filled.
    pub(super) fn impl_family_site(
        &mut self,
        impl_block: &ast::ImplBlock,
    ) -> Option<(DefId, FamilySite)> {
        let trait_type = impl_block.trait_type.as_ref()?;
        let owner = self.tysys.resolutions.impl_trait_decl(trait_type)?;
        let base = self.resolve_type(&impl_block.ty);
        let written: Vec<TypeId> = written_arg_nodes(trait_type)
            .iter()
            .map(|arg| self.resolve_type(arg))
            .collect();
        Some((owner, self.family_site(owner, base, &written)))
    }

    /// The site `owner`'s associated types are read at for `base`, the trait
    /// reached at `written` arguments, defaults filling the rest.
    pub(super) fn family_site(
        &mut self,
        owner: DefId,
        base: TypeId,
        written: &[TypeId],
    ) -> FamilySite {
        FamilySite {
            base,
            trait_args: self.trait_args_at(owner, base, written),
        }
    }

    /// The arguments `owner` is reached through for the type `of` names, one
    /// per parameter: the trait's own parameters inside its declaration, else
    /// the bound naming it among those the type carries
    /// ([`Self::frame_bounds`]). Defaults fill what a bound leaves out. `None`
    /// where nothing in the frame says.
    pub(super) fn trait_args_for(&mut self, of: BoundsOf, owner: DefId) -> Option<Vec<TypeId>> {
        let closure = self.bounds_reached(of);
        self.trait_args_in(&closure, of.base(), owner)
    }

    /// [`Self::bound_closure_of`], or where that is being built, the bounds
    /// `of` carries itself, which need no closure. A clause it inherits may
    /// name the type's own projection (`trait Lift<V>: Wrap<Self::X>`), asking
    /// while the closure is built.
    fn bounds_reached(&mut self, of: BoundsOf) -> Vec<FrameBound> {
        self.bound_closure_of(of).unwrap_or_else(|| {
            (self.frame_bounds(of).into_iter())
                .map(|bound| (bound, ParamSpace::new()))
                .collect()
        })
    }

    /// Whether `bound` on `base`, written in `space`, reaches `trait_` at
    /// `trait_args`: it names the trait, or a subtrait inheriting it.
    fn reaches_at(
        &mut self,
        base: TypeId,
        bound: &ScopedBound,
        space: &ParamSpace,
        trait_: DefId,
        trait_args: &[TypeId],
    ) -> bool {
        let Some(decl) = self.trait_decl_of(bound) else {
            return false;
        };
        let reached = if decl == trait_ {
            (self
                .bound_trait_args(base, bound, space, trait_)
                .into_iter())
            .collect()
        } else {
            self.inherited_trait_args(base, bound, space, decl, trait_)
        };
        reached.iter().any(|at| at.as_slice() == trait_args)
    }

    /// [`Self::trait_args_for`] read off the bounds `closure` holds on `base`.
    fn trait_args_in(
        &mut self,
        closure: &[FrameBound],
        base: TypeId,
        owner: DefId,
    ) -> Option<Vec<TypeId>> {
        let (bound, space) =
            (closure.iter()).find(|(bound, _)| self.trait_decl_of(bound) == Some(owner))?;
        // Reading the bound's arguments may ask for this projection again
        // (`T: Conv<T::Out>`, reported as projecting through its own bound);
        // that ask names no arguments. One another bound answers (`T::Item`
        // under `Src<Item = i32>`) is not that ask, so the walk holds the
        // trait as well as the base.
        let held_under = {
            let table = self.tysys.type_table.borrow();
            self.annotate_ctx.trait_ctx.bounded_type(&table, base)
        };
        self.unless_on_walk(
            |scope| &mut scope.bound_args_stack,
            (held_under, owner),
            |e| e.bound_trait_args(base, bound, space, owner),
        )
    }

    /// The arguments the bound `owner` on `base`, written in `space`, reaches
    /// its trait at, defaults filled. `None` where one names no type.
    pub(super) fn bound_trait_args(
        &mut self,
        base: TypeId,
        bound: &ScopedBound,
        space: &ParamSpace,
        owner: DefId,
    ) -> Option<Vec<TypeId>> {
        let written = self.bound_args_where_written(bound, space);
        self.trait_args_at(owner, base, &written)
    }

    /// Whether `bound` is the one `owner`'s frame synthesizes on the trait's
    /// own `Self`, standing at the declaration's node.
    pub(super) fn is_own_self(&self, owner: DefId, bound: &ast::TraitBound) -> bool {
        let own = self.tysys.resolutions.defs().ast_id(owner) == bound.id;
        assert!(
            !own || bound.type_args.is_empty(),
            "a trait's own `Self` carries only the bound its frame synthesizes"
        );
        own
    }

    /// Each argument list `bound`, on `decl`, reaches its supertrait `trait_`
    /// at on `base`: `T: Stacked` with `trait Stacked: Base<i32>` reaches
    /// `Base<i32>`, one list per path the closure inherits it by.
    pub(super) fn inherited_trait_args(
        &mut self,
        base: TypeId,
        bound: &ScopedBound,
        space: &ParamSpace,
        decl: DefId,
        trait_: DefId,
    ) -> Vec<Vec<TypeId>> {
<<<<<<< HEAD
        let Some(args) = self.bound_trait_args(base, bound, space, decl) else {
            return Vec::new();
        };
        self.args_inherited(decl, &args, base, trait_)
    }

    /// Each argument list `decl`, reached at `args` on `base`, reaches its
    /// supertrait `trait_` at, one per path the closure inherits it by.
    pub(super) fn args_inherited(
        &mut self,
        decl: DefId,
        args: &[TypeId],
        base: TypeId,
||||||| 383e3ca49ea
        let Some(args) = self.bound_trait_args(base, bound, space, decl) else {
            return Vec::new();
        };
        self.inherited_clauses(decl, &args, base)
=======
        match self.bound_trait_args(base, bound, space, decl) {
            Some(args) => self.supertrait_args(base, decl, &args, trait_),
            None => Vec::new(),
        }
    }

    /// Each argument list `decl`, reached at `args` on `base`, reaches its
    /// supertrait `trait_` at.
    fn supertrait_args(
        &mut self,
        base: TypeId,
        decl: DefId,
        args: &[TypeId],
>>>>>>> origin/main
        trait_: DefId,
    ) -> Vec<Vec<TypeId>> {
        self.inherited_clauses(decl, args, base)
            .into_iter()
            .filter(|(inherited, _, _)| *inherited == trait_)
            .filter_map(|(_, clause, space)| {
                let written = self.bound_args_where_written(&clause, &space);
                self.trait_args_at(trait_, base, &written)
            })
            .collect()
    }

    /// Each clause `decl` inherits, with the trait it names and the space it
    /// is written in, `decl` reached at `args` on `subject`. A clause is
    /// written in its declaring trait, where `Self` is `subject`.
    fn inherited_clauses(
        &mut self,
        decl: DefId,
        args: &[TypeId],
        subject: TypeId,
    ) -> Vec<(DefId, ScopedBound, ParamSpace)> {
        let closure = self.tysys.trait_env.supertrait_closure(&decl).to_vec();
        closure
            .into_iter()
            .map(|inherited| {
                let space = self.inherited_space(decl, args, &inherited.via, subject);
                let self_binding = BoundSelf::Bounded {
                    writer: inherited.writer(decl),
                }
                .at(subject);
                let clause = ScopedBound::new(inherited.bound, self_binding);
                (inherited.decl, clause, space)
            })
            .collect()
    }

    /// The trait arguments `bound` writes, resolved in this frame.
    pub(super) fn written_bound_args(&mut self, bound: &ast::TraitBound) -> Vec<TypeId> {
        self.rereading_bound(|e| {
            (bound.type_args.iter())
                .map(|ty| e.resolve_type(ty))
                .collect()
        })
    }

    /// `owner` reached on `base` at `written`, defaults filling the rest. A
    /// default is written in the trait, where `Self` is `base`. `None` where an
    /// argument names no type.
    pub(super) fn trait_args_at(
        &mut self,
        owner: DefId,
        base: TypeId,
        written: &[TypeId],
    ) -> Option<Vec<TypeId>> {
        let Some(frame) = self.trait_frame(owner) else {
            // An interface or a resource declares no defaults to fill.
            return Some(written.to_vec());
        };
        // A pack takes whatever run its neighbours leave over.
        if frame.pack.is_none() && written.len() > frame.params.len() {
            return None;
        }
        let filled = self
            .tysys
            .type_table
            .borrow_mut()
            .fill_trait_args(&frame, base, written)?;
        (!filled.contains(&TypeTable::UNKNOWN)).then_some(filled)
    }

    /// What the bounds bind `trait_`'s `assoc` to, so a second bound declaring
    /// the same name never answers for it: `T: Mul<Output = T>` answers
    /// `T::Output` where a bare `T: Mul` leaves it abstract. Reached at
    /// `trait_args`, only the bound written at them answers:
    /// `H: Holder<i32, Out = A> + Holder<String, Out = B>` is two answers.
    /// `of` names the type the bound is read at: the binder, or an element of
    /// the pack it binds, whose `Self` is the element. A binding whose space
    /// leaves its right-hand side unanswered is no answer, so the projection
    /// stays abstract rather than standing at a type nothing named.
    pub(super) fn frame_projection_of_trait(
        &mut self,
        of: BoundsOf,
        trait_: DefId,
        trait_args: Option<&[TypeId]>,
        assoc: &str,
    ) -> Option<TypeId> {
        let closure = self.bound_closure_of(of)?;
        self.projection_in(&closure, of.base(), trait_, trait_args, assoc)
    }

    /// [`Self::frame_projection_of_trait`] read off the bounds `closure` holds
    /// on `base`.
    fn projection_in(
        &mut self,
        closure: &[FrameBound],
        base: TypeId,
        trait_: DefId,
        trait_args: Option<&[TypeId]>,
        assoc: &str,
    ) -> Option<TypeId> {
        for (bound, space) in closure {
            // A bound on a subtrait binds what its supertraits declare too
            // (`T: Stacked<Load = Box>` with `Load` from `Base`), at whatever
            // arguments the subtrait reaches them.
            if !self.trait_decl_of(bound).is_some_and(|decl| {
                decl == trait_
                    || (self.tysys.trait_env.supertrait_decls(&decl))
                        .any(|inherited| inherited == trait_)
            }) {
                continue;
            }
            let Some(binding) = bound.assoc_types.iter().find(|b| b.name == assoc).cloned() else {
                continue;
            };
            if trait_args.is_some_and(|at| !self.reaches_at(base, bound, space, trait_, at)) {
                continue;
            }
            let resolved = self.in_bound_frame(bound, space, |e| {
                e.rereading_bound(|e| e.resolve_type(&binding.ty))
            });
            return (resolved != TypeTable::UNKNOWN).then_some(resolved);
        }
        None
    }

    /// A callee's parameter types as this frame's bounds answer them, before an
    /// argument is typed against one: `S::Item` under `S: Holder<Item = i64>`
    /// types the literal `5` as `i64`.
    pub(super) fn answer_frame_projections_in(&mut self, tys: &mut [TypeId]) {
        for ty in tys {
            *ty = self.answer_frame_projections(*ty);
        }
    }

    /// `ty` with each projection over this frame's parameters answered by its
    /// bounds: a use site handing `C` to `T` in `&T::Value` reads `C::Value`.
    pub(super) fn answer_frame_projections(&mut self, ty: TypeId) -> TypeId {
        if !self.annotate_ctx.trait_ctx.has_bounds() {
            return ty;
        }
        let asked: Vec<(TypeParamId, TypeId, ProjectionAnswer)> = {
            let table = self.tysys.type_table.borrow();
            let trait_ctx = &self.annotate_ctx.trait_ctx;
            table
                .assoc_type_projections(ty)
                .into_iter()
                .filter_map(|p| {
                    let ResolvedType::AssocTypeProjection {
                        param_id,
                        owning_trait,
                        trait_args,
                        assoc_name,
                        ..
                    } = table.get(p)
                    else {
                        unreachable!("assoc_type_projections answers projections");
                    };
                    let ResolvedType::TypeParam { id, .. } = table.get(*param_id) else {
                        return None;
                    };
                    let asked = ProjectionAnswer {
                        owning_trait: *owning_trait,
                        trait_args: Some(trait_args.clone()),
                        assoc_name: assoc_name.clone(),
                        answer: TypeTable::UNKNOWN,
                    };
                    trait_ctx.binder(*param_id).map(|_| (*id, *param_id, asked))
                })
                .collect()
        };
        let mut answers = SlotProjections::default();
        for (slot, base, mut asked) in asked {
            if let Some(answer) = self.frame_projection_of_trait(
                BoundsOf::Type(base),
                asked.owning_trait,
                asked.trait_args.as_deref(),
                &asked.assoc_name,
            ) {
                asked.answer = answer;
                answers.entry(slot).or_default().push(asked);
            }
        }
        if answers.is_empty() {
            return ty;
        }
        self.tysys
            .type_table
            .borrow_mut()
            .substitute_type_params_with(ty, &TypeArgMap::default(), &answers)
    }

    /// What `bounds`, declared on `owning_trait`'s associated type `assoc`, say
    /// that type's own associated types are, read at `site`:
    /// `I: IntoIterator<Item = u8>` answers what `I::Item` is. `Self` inside a
    /// bound names the base. A bare `Self::X` is answered by the frame's own
    /// projection, since resolving it would let the frame's bindings shadow it
    /// and recurse through a bound's right-hand side with no fixpoint.
    pub(super) fn frame_assoc_bindings(
        &mut self,
        site: &FamilySite,
        owning_trait: DefId,
        assoc: &str,
        bounds: &[TraitBound],
    ) -> Vec<(String, TypeId)> {
        let base = site.base;
        let mut answered = Vec::new();
        let mut projections: Vec<(String, String)> = Vec::new();
        for binding in bounds.iter().flat_map(|bound| &bound.assoc_types) {
            match &binding.ty {
                ast::Type::Named(named) if named.name == "Self" => {
                    answered.push((binding.name.clone(), base));
                }
                // A family takes its arguments where it is named, so naming
                // one resolves as any other type does.
                ast::Type::NamespacedGeneric(ns)
                    if ns.namespace == "Self" && !self.names_family(base, &ns.name) =>
                {
                    projections.push((binding.name.clone(), ns.name.clone()));
                }
                // One naming `base::assoc` again has no finite form, so it
                // stays abstract: inside itself the projection being built
                // answers without this binding, and a type holding that one is
                // not the projection it binds.
                ty => {
                    if let Some(answer) = self.unless_on_walk(
                        |scope| &mut scope.assoc_binding_stack,
                        (base, assoc.to_string()),
                        |e| {
                            let answer =
                                e.resolve_in_declaring_frame(site, owning_trait, assoc, ty)?;
                            (!e.names_projection(answer, base, assoc)).then_some(answer)
                        },
                    ) {
                        answered.push((binding.name.clone(), answer));
                    }
                }
            }
        }
        answered.extend(projections.into_iter().filter_map(|(name, assoc)| {
            // A frame that binds `Self::X` answers with the binding, one
            // that does not with the projection — which is built from
            // `assoc`'s own bounds, so a pair already on the walk recurses.
            let answer = self
                .frame_projection(BoundsOf::Type(base), &assoc)
                .or_else(|| {
                    self.unless_on_walk(
                        |scope| &mut scope.assoc_binding_stack,
                        (base, assoc.clone()),
                        |e| e.make_frame_projection(base, &assoc),
                    )
                })?;
            Some((name, answer))
        }));
        answered
    }

    /// Whether the associated type `assoc` that `base`'s bounds declare
    /// takes parameters of its own.
    fn names_family(&mut self, base: TypeId, assoc: &str) -> bool {
        self.bound_declaring_assoc_type(BoundsOf::Type(base), assoc)
            .and_then(|owner| self.tysys.trait_env.assoc_type_decl(&owner, assoc))
            .is_some_and(|decl| !decl.type_params.is_empty())
    }

    /// Whether `ty` holds the projection `base::assoc`.
    fn names_projection(&self, ty: TypeId, base: TypeId, assoc: &str) -> bool {
        let table = self.tysys.type_table.borrow();
        table.assoc_type_projections(ty).into_iter().any(|p| {
            matches!(
                table.get(p),
                ResolvedType::AssocTypeProjection { param_id, assoc_name, .. }
                    if *param_id == base && assoc_name == assoc
            )
        })
    }

    /// `ty`, written in `owning_trait`'s declaration of `assoc`, read at
    /// `site`: `Self` as its base, the trait's parameters as the arguments it
    /// is reached at. `None` where `ty` reads a parameter the site does not
    /// know, or names nothing.
    fn resolve_in_declaring_frame(
        &mut self,
        site: &FamilySite,
        owning_trait: DefId,
        assoc: &str,
        ty: &ast::Type,
    ) -> Option<TypeId> {
        let declaring = self.declaring_space(owning_trait, assoc, site.trait_args.as_deref());
        if declaring.reads_unknown(ty) {
            return None;
        }
        let self_binding = SelfBinding::of_static(site.base, Some(owning_trait));
        let resolved = self.with_type_params_bound(&declaring.space, |e| {
            e.under_self_binding(Some(self_binding), |e| {
                e.rereading_bound(|e| e.resolve_type(ty))
            })
        });
        (resolved != TypeTable::UNKNOWN).then_some(resolved)
    }

    /// `trait_`'s flat `args`, one per parameter: a pack's run as one tuple.
    pub(super) fn per_trait_param(&self, trait_: DefId, args: &[TypeId]) -> Vec<Option<TypeId>> {
        let params = self.tysys.trait_env.trait_type_params(trait_);
        args_per_param(
            args,
            params.len(),
            params.iter().position(|p| p.is_pack),
            |run| self.tysys.type_table.borrow_mut().make_tuple(run),
        )
    }

    /// The trait's parameters as `owning_trait`'s declaration of `assoc`
    /// reads them, reached at `trait_args`. The family's own parameters shadow
    /// a trait parameter they share a name with.
    pub(super) fn declaring_space(
        &self,
        owning_trait: DefId,
        assoc: &str,
        trait_args: Option<&[TypeId]>,
    ) -> DeclaringSpace {
        let family: Vec<&str> = self
            .tysys
            .trait_env
            .assoc_type_decl(&owning_trait, assoc)
            .expect("a declaration read in its trait is the trait's")
            .type_params
            .iter()
            .map(|p| p.name.as_str())
            .collect();
        let mut out = DeclaringSpace::default();
        let params = self.tysys.trait_env.trait_type_params(owning_trait);
        let per_param = trait_args.map(|args| self.per_trait_param(owning_trait, args));
        for (index, param) in params.iter().enumerate() {
            if family.contains(&param.name.as_str()) {
                continue;
            }
            match per_param
                .as_ref()
                .and_then(|args| args.get(index).copied().flatten())
            {
                Some(arg) => out
                    .space
                    .push((ParamRef::of(owning_trait, &param.name), arg)),
                None => out.unknown.push(param.name.clone()),
            }
        }
        out
    }

    /// The bounds the trait's `type A: Bound` puts on the projection `ty`,
    /// empty for any other type.
    ///
    /// They are the declaration's own, read in its trait's frame at the
    /// projection: `Self` its base, the trait's parameters the arguments it
    /// was reached at, the family's parameters its arguments.
    fn declared_projection_bounds(&self, ty: TypeId) -> Vec<ScopedBound> {
        let tt = self.tysys.type_table.borrow();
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
        let declaring = self.declaring_space(owning_trait, &assoc_name, Some(&trait_args));
        let tt = self.tysys.type_table.borrow();
        let decl = self
            .tysys
            .trait_env
            .assoc_type_decl(&owning_trait, &assoc_name)
            .expect("a projection's trait declares its associated type");
        let written_self = Some(SelfBinding::of_static(param_id, Some(owning_trait)));
        let mut space = declaring.space;
        let resolutions = &self.tysys.resolutions;
        space.extend(
            decl.type_params
                .iter()
                .map(|param| ParamRef::declared(param, resolutions))
                .zip(args.iter().copied()),
        );
        let sig = tt
            .assoc_type_sig(owning_trait, &assoc_name)
            .expect("a projection's signature is built before its bounds are read");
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
            .map(|bound| ScopedBound::new(bound.clone(), written_self).in_space(space.clone()))
            .collect()
    }
}

/// The trait parameters a declaration in the trait reads, at the arguments a
/// site gives them; see [`Elaborator::declaring_space`].
#[derive(Default)]
pub(super) struct DeclaringSpace {
    /// The parameters the site gives arguments, as a reading frame binds them.
    pub(super) space: ParamSpace,
    /// The parameters it does not, which a written type must not read.
    unknown: Vec<String>,
}

/// The names an ambiguity report offers for the parameters it pins each
/// associated type to, those the site already binds or that name a type there
/// skipped.
const PIN_NAMES: [&str; 7] = ["P", "Q", "R", "S", "U", "V", "W"];

/// `spelled` with `assoc` pinned to `param`: `Mix<i32>` becomes
/// `Mix<i32, Out = P>`.
fn pin_assoc(spelled: &str, assoc: &str, param: &str) -> String {
    match spelled.strip_suffix('>') {
        Some(open) => format!("{open}, {assoc} = {param}>"),
        None => format!("{spelled}<{assoc} = {param}>"),
    }
}

impl DeclaringSpace {
    /// Whether `ty` reads a parameter the site gives no argument.
    pub(super) fn reads_unknown(&self, ty: &ast::Type) -> bool {
        let mut mentioned = Vec::new();
        ty.mentioned_names(&mut mentioned);
        mentioned.iter().any(|name| self.unknown.contains(name))
    }
}

/// A declaration's own type-parameter list, which [`TypeLookup::resolve_in`]
/// resolves a type inside.
#[derive(Clone, Copy)]
pub(super) struct DeclParams<'a> {
    pub(super) owner: DefId,
    pub(super) slots: &'a [ParamSlot],
}

/// A `TypeId` per slot, in declaration order, so a slot's position is the
/// index [`TypeLookup::resolve_in`] gave it.
pub(super) fn slot_type_ids(
    owner: DefId,
    slots: &[ParamSlot],
    type_table: &mut TypeTable,
) -> Vec<TypeId> {
    slots
        .iter()
        .zip(0..)
        .map(|(slot, i)| type_table.make_declared_param(owner, slot.name.clone(), i, slot.is_pack))
        .collect()
}

/// The resolver for a written type that needs no elaborator: the declaration
/// pre-passes run before one exists, and reify after. It reads type info
/// through the same [`TypeLookup`] the elaborator does, so name resolution
/// stays in one place.
impl TypeLookup<'_> {
    /// `ty`, outside any type-parameter list.
    pub(super) fn resolve(&self, ty: &Type, type_table: &mut TypeTable) -> TypeId {
        self.resolve_in(ty, type_table, None)
    }

    /// Append each declared default to `settled`, resolved against the
    /// parameters `owner` declares and then substituted with the arguments
    /// settled before it: `Both<A, B = A>` binds `B` to `A`'s argument, not to
    /// whatever the use site calls `A`.
    fn fill_declared_defaults(
        &self,
        settled: &mut Vec<TypeId>,
        owner: DefId,
        slots: &[ParamSlot],
        defaults: &[Type],
        type_table: &mut TypeTable,
    ) {
        let mut substitution = positional_substitution(owner, settled);
        let frame = Some(DeclParams { owner, slots });
        for default in defaults {
            let resolved = self.resolve_in(default, type_table, frame);
            let filled = type_table.substitute_type_params(resolved, &substitution);
            let slot = TypeParamId {
                owner,
                index: settled.len() as u32,
            };
            substitution.insert(slot, filled);
            settled.push(filled);
        }
    }

    /// The type a struct, resource, variant, enum or flags declaration `def` declares,
    /// read from the registry entry that holds it; `UNKNOWN` for any other.
    pub(super) fn nominal_type_of(&self, def: DefId, type_table: &mut TypeTable) -> TypeId {
        if self.struct_fields_of(def).is_some() {
            type_table.make_struct(StructDef::Decl(def))
        } else if self.resource_type_of(def).is_some() {
            type_table.make_resource(def)
        } else if self.variant_cases_of(def).is_some() {
            type_table.make_variant(def)
        } else if self.enum_cases_of(def).is_some() {
            type_table.make_enum(def)
        } else if let Some(flags) = self.flags_members_of(def) {
            flags.type_id
        } else {
            TypeTable::UNKNOWN
        }
    }

    /// [`Self::resolve`] inside a declaration's own type-parameter list, so
    /// the `T` of `struct Node<T>` or `variant Result<T, E>` resolves.
    pub(super) fn resolve_in(
        &self,
        ty: &Type,
        type_table: &mut TypeTable,
        frame: Option<DeclParams<'_>>,
    ) -> TypeId {
        let type_params = frame.map_or(&[][..], |f| f.slots);
        let param = |type_table: &mut TypeTable, index: usize, name: &str, is_pack: bool| {
            let owner = frame.expect("a slot is found in a frame").owner;
            type_table.make_declared_param(owner, name.to_string(), index as u32, is_pack)
        };
        match ty {
            Type::Named(named) => {
                // Which declaration the name means is the site's answer, taken
                // once here and asked of every registry below.
                let def = self.declaration_at(Some(named.id));
                // Check newtypes first
                if let Some(alias_type_id) = def.and_then(|def| self.newtype_of(def)) {
                    return alias_type_id;
                }

                if let Some(index) = type_params.iter().position(|p| p.name == named.name) {
                    return param(type_table, index, &named.name, false);
                }

                if let Some(primitive) =
                    def.and_then(|def| TypeTable::primitive_of_decl(self.resolutions.defs(), def))
                {
                    return primitive;
                }

                // The newtype pre-pass (`annotate_modules`) calls this before
                // `intern_all_decl_types` mints and registers
                // struct/variant/enum/resource `TypeId`s. So this cannot reach
                // an identity through a type that may not be interned yet: it
                // reads the declaring node each registry entry already
                // carries, which is the same answer at every point in the
                // bootstrap and after it.
                let Some(def) = def else {
                    return TypeTable::UNKNOWN;
                };
                self.nominal_type_of(def, type_table)
            }
            Type::Generic(generic) => {
                let head = self.declaration_at(Some(generic.id));
                // Arity is the elaborator's to report, where the same head
                // resolves again with a span to report it at.
                if let Some(make) = head.and_then(|def| type_table.compiler_generic_builder(def))
                    && let [arg] = generic.args.as_slice()
                {
                    let elem = self.resolve_in(arg, type_table, frame);
                    return make(type_table, elem);
                }
                let mut type_args: Vec<TypeId> = generic
                    .args
                    .iter()
                    .map(|arg| self.resolve_in(arg, type_table, frame))
                    .collect();
                let Some(head) = head else {
                    return TypeTable::UNKNOWN;
                };
                // As in the elaborator's resolver, or a field type carries a
                // half-applied instantiation.
                if let Some((slots, defaults)) =
                    self.type_args_with_defaults(head, generic.args.len())
                {
                    self.fill_declared_defaults(
                        &mut type_args,
                        head,
                        &slots,
                        &defaults,
                        type_table,
                    );
                }
                // A `Newtype` over the instantiated base, as in the elaborator's
                // resolver: `UNKNOWN` here would hide the inherited base methods
                // from monomorphization.
                if let Some(gn_info) = self.generic_newtype_of(head).cloned() {
                    // Substituted after resolving: a base spelling `T::Assoc`
                    // names no type until `T` is one.
                    let slots: Vec<ParamSlot> =
                        gn_info.type_params.iter().map(ParamSlot::from).collect();
                    let base = self.resolve_in(
                        &gn_info.base_type_ast,
                        type_table,
                        Some(DeclParams {
                            owner: head,
                            slots: &slots,
                        }),
                    );
                    let base_type_id = type_table.substitute_positional(base, head, &type_args);
                    return type_table.make_newtype_instance(head, type_args, base_type_id);
                }
                if self.struct_fields_of(head).is_some()
                    || self.variant_cases_of(head).is_some()
                    || self.enum_cases_of(head).is_some()
                    || self.resource_type_of(head).is_some()
                {
                    type_table.make_generic_instance(head, type_args)
                } else {
                    TypeTable::UNKNOWN
                }
            }
            Type::Reference(inner) => {
                let inner_type = self.resolve_in(inner, type_table, frame);
                type_table.make_ref(inner_type)
            }
            Type::MutReference(inner) => {
                let inner_type = self.resolve_in(inner, type_table, frame);
                type_table.make_mut_ref(inner_type)
            }
            Type::NamespacedGeneric(namespaced) => {
                // Only a frame's bounds answer a projection, so the decl pass
                // resolves it and publishes the member it stands in.
                if type_params.iter().any(|p| p.name == namespaced.namespace) {
                    return TypeTable::UNKNOWN;
                }
                // `ns::Type` namespace-import alias in type position: resolve
                // the `ns$Type` alias via the `Named` / `Generic` arms, which
                // route through the import tier to the namespace's own module.
                // Mirrors the elaborator resolver's namespace-alias branch.
                if self.namespace_imports.contains_key(&namespaced.namespace) {
                    let alias = namespace_member_alias(&namespaced.namespace, &namespaced.name);
                    let aliased = if namespaced.args.is_empty() {
                        Type::Named(NamedType::new(namespaced.id, alias, namespaced.span))
                    } else {
                        Type::Generic(GenericType {
                            id: namespaced.id,
                            name: alias,
                            args: namespaced.args.clone(),
                            span: namespaced.span,
                        })
                    };
                    return self.resolve_in(&aliased, type_table, frame);
                }
                TypeTable::UNKNOWN
            }
            Type::Tuple(elements) => {
                let elem_types: Vec<TypeId> = elements
                    .iter()
                    .map(|e| self.resolve_in(e, type_table, frame))
                    .collect();
                type_table.make_tuple(elem_types)
            }
            Type::Function(func_type) => {
                let params: Vec<TypeId> = func_type
                    .params
                    .iter()
                    .map(|p| self.resolve_in(p, type_table, frame))
                    .collect();
                let return_type = self.resolve_in(&func_type.return_type, type_table, frame);
                // A name that is no effect is the module walk's to report.
                let effects = func_type
                    .effects
                    .iter()
                    .filter_map(|effect| self.resolutions.effect_at(effect.id, &effect.name))
                    .collect();
                type_table.make_function_with_mut(func_type.is_mut, params, return_type, effects)
            }
            // A variadic type-pack spread `..T` resolves to a `TypePack`
            // keyed by the param's positional index, mirroring the instance
            // resolver's `trait_ctx.type_params` lookup.
            // Without this arm a `[..T]` parameter resolves its element to
            // `UNKNOWN`, so a generic tuple method (`Tuple<..T>^Eq::eq`)
            // monomorphizes against `Tuple<unknown>` and never registers at
            // WIR build.
            Type::TypePackSpread(ast::NamedType { name, .. }) => {
                if let Some(index) = type_params.iter().position(|p| &p.name == name) {
                    param(type_table, index, name, true)
                } else {
                    TypeTable::UNKNOWN
                }
            }
            // Inference placeholder `_` resolves to the unknown type, matching
            // an omitted turbofish slot.
            Type::Infer(_) => TypeTable::UNKNOWN,
            // Parser error-recovery placeholder: resolve to the error type.
            Type::Error(_) => TypeTable::ERROR,
        }
    }
}
