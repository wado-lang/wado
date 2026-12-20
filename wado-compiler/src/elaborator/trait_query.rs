//! Trait query functions: checking trait implementations, bounds validation,
//! and associated type resolution.

use std::cell::RefCell;
use std::rc::Rc;

use crate::hashmap::{IndexMap, IndexSet};

use crate::ast;
use crate::compiler_host::CompilerHost;
use crate::compiler_item::CompilerItem;
use crate::defs::DefId;
use crate::module_source::ModuleSource;
use crate::name::{FqTypeName, Receiver, TypeHead, display_generic_name};
use crate::primitive::PrimitiveType;
use crate::tir::{ResolvedType, StructDef, TypeArgMap, TypeId, TypeParamId};
use crate::token::Span;
use crate::type_table::TypeTable;

use super::callee::CalleeRef;
use super::infer_hole::{DeclaredBound, Obligation, ProjectionLink};
use super::method_lookup::ImplParamSlots;
use super::scope::{
    BinderInScope, BoundSelf, BoundsOf, ElaboratedBound, FamilySite, ParamRef, ResolvedBound,
    Scope, ScopedBound, TraitCheckFrame, trait_params_from_impl,
};
use super::sem::decls::{Owed, OwedBounds, PendingBounds};
use super::solver_bridge::OwedBody;
use super::trait_env::{
    ImplMethodHeader, InheritedBound, ViaClause, clause_writer, header_as_written,
    receiver_as_written,
};
use super::type_resolution::ParamSpace;
use super::types::{
    MethodInfo, MethodOwner, OperatorImpl, OverloadedCallForm, ParamList, ResolvedTraitMethod,
    SigPosition, TraitMethodMatch, TypeError, TypeLookup,
};
use super::tysys::TypeSystem;
use super::util;
use super::{AbstractSelection, Elaborator};
use crate::ast::{AstId, Projections, SelfKind};
use crate::elaborator::sig;
use crate::elaborator::sig::{InstantiatedSig, TraitSig};
use crate::elaborator::synth::{ArgClass, ArgSource, param_takes};
use crate::elaborator::trait_env::{
    BlanketBound, BlanketImpl, BlanketReceiver, ImplHeader, TraitEnv, trait_args_answer,
    written_arg_nodes,
};
use crate::elaborator::types::{RequiredTrait, StructFieldInfo, VariantInfo};
use crate::name::FqTraitName;
use crate::resolve::{Resolution, Resolutions};
use crate::synthesis::template::{
    PairedEq, eq_from_written_cmp, written_impl_reaches, written_impl_reaches_by,
};
use crate::synthesis::traits::{
    REFLECT_CASE_PAYLOADS_ASSOC, REFLECT_FIELD_TYPES_ASSOC, REFLECT_HOLES_ASSOC,
};
use crate::tir::{
    AssocTypeSig, EffectRef, EffectRows, ProjectionAnswer, RowVar, SlotProjections, TraitRef,
};
use crate::unparse::unparse_generic_params_into;

/// Proof that a bound was asked and answered no. Its field is private here, so
/// [`TypeError::TraitBoundNotSatisfied`] can be raised from nowhere else.
#[derive(Clone, Debug)]
pub struct BoundUnmet(());

/// Whether a bound query may follow a newtype to its base. Dispatch does; rank
/// 2 does not (`docs/wep-2026-09-01-trait-resolution.md`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum NewtypePeel {
    Follow,
    Here,
}

/// What a derived method is asked of: an instance, whose bound must hold, or a
/// generic declaration at its own parameters, which the call's arguments have
/// yet to settle and which answers the name alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DerivedAt {
    Instance,
    Declaration,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum OnBoundTrait {
    Eq,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    Default,
    Reflect,
    ReflectStruct,
    ReflectVariant,
    ReflectEnum,
    ReflectFlags,
    ReflectNewtype,
    ReflectTemplate,
    Ref,
    RefMut,
    Inspect,
}

impl OnBoundTrait {
    /// The compiler item this classification came from. The traits that drive
    /// synthesis are all registered items, so a request records the
    /// declaration the registry holds rather than the spelling a bound wrote.
    pub(super) fn compiler_item(self) -> CompilerItem {
        match self {
            Self::Eq => CompilerItem::Eq,
            Self::Ord => CompilerItem::Ord,
            Self::Hash => CompilerItem::Hash,
            Self::Serialize => CompilerItem::Serialize,
            Self::Deserialize => CompilerItem::Deserialize,
            Self::Default => CompilerItem::Default,
            Self::Reflect => CompilerItem::Reflect,
            Self::ReflectStruct => CompilerItem::ReflectStruct,
            Self::ReflectVariant => CompilerItem::ReflectVariant,
            Self::ReflectEnum => CompilerItem::ReflectEnum,
            Self::ReflectFlags => CompilerItem::ReflectFlags,
            Self::ReflectNewtype => CompilerItem::ReflectNewtype,
            Self::ReflectTemplate => CompilerItem::ReflectTemplate,
            Self::Ref => CompilerItem::Ref,
            Self::RefMut => CompilerItem::RefMut,
            Self::Inspect => CompilerItem::Inspect,
        }
    }

    /// The inverse of [`Self::compiler_item`]. `None` for an item that drives
    /// no bound-time synthesis.
    pub(super) fn of_compiler_item(item: CompilerItem) -> Option<Self> {
        let found = match item {
            CompilerItem::Eq => Self::Eq,
            CompilerItem::Ord => Self::Ord,
            CompilerItem::Hash => Self::Hash,
            CompilerItem::Serialize => Self::Serialize,
            CompilerItem::Deserialize => Self::Deserialize,
            CompilerItem::Default => Self::Default,
            CompilerItem::Reflect => Self::Reflect,
            CompilerItem::ReflectStruct => Self::ReflectStruct,
            CompilerItem::ReflectVariant => Self::ReflectVariant,
            CompilerItem::ReflectEnum => Self::ReflectEnum,
            CompilerItem::ReflectFlags => Self::ReflectFlags,
            CompilerItem::ReflectNewtype => Self::ReflectNewtype,
            CompilerItem::ReflectTemplate => Self::ReflectTemplate,
            CompilerItem::Ref => Self::Ref,
            CompilerItem::RefMut => Self::RefMut,
            CompilerItem::Inspect => Self::Inspect,
            _ => return None,
        };
        Some(found)
    }

    /// Holds for every type, so the bound is satisfied before any body exists.
    /// `Display` is not: a `T: Display` bound is checked against a real impl.
    pub(super) fn is_total(self) -> bool {
        matches!(self, Self::Inspect)
    }

    pub(super) fn is_field_recursive(self) -> bool {
        matches!(
            self,
            Self::Eq | Self::Ord | Self::Hash | Self::Serialize | Self::Deserialize
        )
    }

    pub(super) fn is_reflect(self) -> bool {
        CompilerItem::REFLECT_KINDS.contains(&self.compiler_item())
    }

    /// The associated type listing a reflection kind's member types, which a
    /// derivation pins to bind its pack: `ReflectStruct<FieldTypes = [..F]>`.
    pub(super) fn member_channel(self) -> Option<&'static str> {
        match self {
            Self::ReflectStruct => Some(REFLECT_FIELD_TYPES_ASSOC),
            Self::ReflectVariant => Some(REFLECT_CASE_PAYLOADS_ASSOC),
            Self::ReflectTemplate => Some(REFLECT_HOLES_ASSOC),
            Self::Eq
            | Self::Ord
            | Self::Hash
            | Self::Serialize
            | Self::Deserialize
            | Self::Default
            | Self::Reflect
            | Self::ReflectEnum
            | Self::ReflectFlags
            | Self::ReflectNewtype
            | Self::Ref
            | Self::RefMut
            | Self::Inspect => None,
        }
    }
}

#[derive(Clone, Copy)]
enum StructuralMember<'a> {
    Field(&'a str),
    Case(&'a str),
}

impl StructuralMember<'_> {
    fn describe(self) -> String {
        match self {
            Self::Field(name) => format!("field `{name}`"),
            Self::Case(name) => format!("variant `{name}`"),
        }
    }
}

/// The declaration a `Type::CONST` use site qualifies its constant with, read
/// off the qualifier's own reference site. `None` for a bare name, which
/// qualifies nothing and so names no associated constant, and for a qualifier
/// that reaches no declaration. Shared by annotate and reify so both resolve a
/// constant to the same identity.
pub(super) fn assoc_const_owner(
    qualifier: Option<&ast::Type>,
    resolutions: &Resolutions,
) -> Option<DefId> {
    let site = match qualifier? {
        ast::Type::Named(t) => t.id,
        ast::Type::Generic(t) => t.id,
        ast::Type::NamespacedGeneric(t) => t.id,
        _ => return None,
    };
    match resolutions.get(site) {
        Resolution::Def(def) => Some(def),
        _ => None,
    }
}

/// [`assoc_const_owner`] for a qualified path written in expression position
/// (`f64::PI`, `ns::Config::MAX`): the segment before the constant's own name
/// is the qualifier, and the resolve walk answered for it — so the owner is
/// read off that site rather than off the fused spelling `IdentExpr::name`
/// holds.
pub(super) fn assoc_const_owner_of_path(
    ident: &ast::IdentExpr,
    resolutions: &Resolutions,
) -> Option<DefId> {
    match resolutions.get(ident.owner_segment()?.id) {
        Resolution::Def(def) => Some(def),
        _ => None,
    }
}

/// A bound as the asking site states it: its arguments are spelled in the
/// declaring item's parameter space, and become what the site wrote there.
/// `None` where an argument is yet to be decided — a variable, whose slot
/// carries the bound to its answer, or a type already reported — or names a
/// binder that is none of `frame_binders`.
fn asked_at(
    trait_: FqTraitName,
    at_call: &[(FqTypeName, FqTypeName)],
    frame_binders: &[FqTypeName],
) -> Option<FqTraitName> {
    let asked = spelled_at(&trait_, at_call);
    let undecided = |head: &TypeHead| {
        matches!(head, TypeHead::Infer { .. }) || names_nothing_here(head, frame_binders)
    };
    (!asked.args().iter().any(|arg| arg.mentions(&undecided))).then_some(asked)
}

/// Whether `head` is a type already reported, or a binder that is none of
/// `frame_binders`.
fn names_nothing_here(head: &TypeHead, frame_binders: &[FqTypeName]) -> bool {
    match head {
        TypeHead::Unresolved(_) => true,
        TypeHead::Binder { .. } => !frame_binders.iter().any(|binder| binder.head() == head),
        _ => false,
    }
}

/// Whether the one thing keeping `trait_` from being asked at the site
/// ([`asked_at`]) is a variable the site wrote for one of its slots.
fn reads_open_slot(
    trait_: &FqTraitName,
    at_call: &[(FqTypeName, FqTypeName)],
    frame_binders: &[FqTypeName],
) -> bool {
    let asked = spelled_at(trait_, at_call);
    let mentions = |pred: &dyn Fn(&TypeHead) -> bool| {
        asked
            .args()
            .iter()
            .any(|arg| arg.mentions(&|head| pred(head)))
    };
    mentions(&|head| matches!(head, TypeHead::Infer { .. }))
        && !mentions(&|head| names_nothing_here(head, frame_binders))
}

/// `trait_` with each binder `at` settles replaced by what it settles it to.
pub(super) fn spelled_at(trait_: &FqTraitName, at: &[(FqTypeName, FqTypeName)]) -> FqTraitName {
    trait_.rewrite_args(&|name| {
        at.iter()
            .find(|(param, _)| param == name)
            .map(|(_, arg)| arg.clone())
    })
}

/// A bound question on the open stack, closed when dropped.
struct OpenQuestion<'s>(&'s RefCell<Vec<TraitCheckFrame>>);

impl<'s> OpenQuestion<'s> {
    fn open(stack: &'s RefCell<Vec<TraitCheckFrame>>, frame: TraitCheckFrame) -> Self {
        stack.borrow_mut().push(frame);
        Self(stack)
    }
}

impl Drop for OpenQuestion<'_> {
    fn drop(&mut self) {
        self.0.borrow_mut().pop();
    }
}

/// What a bound's `Self::Assoc` projects off at a call: the receiver, the
/// trait whose declaration wrote the constraint, and the arguments that trait
/// stands at, as one interned tuple, where something settles them.
#[derive(Clone, Copy, Debug)]
pub(super) struct SelfBinding {
    pub(super) type_id: TypeId,
    pub(super) declaring_trait: Option<DefId>,
    pub(super) trait_args: Option<TypeId>,
}

impl SelfBinding {
    /// `target` as written, at arguments nothing settles. A static call's
    /// target is one: no receiver adjustment reads through it, so an
    /// `impl … for &A` answers there with `Self = &A`.
    pub(super) fn of_static(target: TypeId, declaring_trait: Option<DefId>) -> Self {
        Self {
            type_id: target,
            declaring_trait,
            trait_args: None,
        }
    }

    /// The arguments `declaring_trait` stands at, one per parameter.
    pub(super) fn trait_args_in(&self, table: &TypeTable) -> Option<Vec<TypeId>> {
        table.as_tuple(self.trait_args?)
    }
}

impl TypeSystem {
    /// [`SelfBinding`] for a clause `writer` wrote, which `subject` owes with
    /// `writer`'s parameters standing as `space` says: `Self` is the subject
    /// as written, `&A` on `impl … for &A`, and `Self::X` what its impl of
    /// `writer` there binds, wherever it implements `writer` at other
    /// arguments too.
    pub(super) fn clause_self_binding(
        &self,
        subject: TypeId,
        writer: DefId,
        space: &ParamSpace,
    ) -> SelfBinding {
        // Flat, as an impl's arguments are keyed: a pack's tuple is its run.
        let params = self.trait_env.trait_type_params(writer);
        let mut table = self.type_table.borrow_mut();
        let args = space
            .iter()
            .zip(params.iter())
            .flat_map(|((_, arg), param)| {
                if param.is_pack {
                    table.elem_types_or_self(*arg)
                } else {
                    vec![*arg]
                }
            })
            .collect();
        SelfBinding {
            type_id: subject,
            declaring_trait: Some(writer),
            trait_args: Some(table.make_tuple(args)),
        }
    }

    /// [`SelfBinding`] for a call on `receiver`, read past its references to
    /// the type an `impl` block targets.
    pub(super) fn base_self_binding(
        &self,
        receiver: TypeId,
        declaring_trait: Option<DefId>,
    ) -> SelfBinding {
        SelfBinding::of_static(self.get_base_type(receiver), declaring_trait)
    }
}

/// The recorded declaration facts of the trait `decl` declares, for a caller
/// holding the inputs rather than an `Elaborator` — reify's default-method
/// pass. Reads the digest the decl pass recorded, never the declaring module's
/// AST, and answers `None` for a declaration that is no trait.
pub(crate) fn trait_sig_of_with<'a>(
    decl: DefId,
    trait_env: &TraitEnv,
    signatures: &'a sig::Signatures,
) -> Option<&'a TraitSig> {
    if !trait_env.declares_trait(&decl) {
        return None;
    }
    signatures.trait_sig(decl)
}

/// The structural-conformance rule's answer for one type: whether every member
/// satisfies the trait, and which one decided when they do not.
#[derive(Debug, PartialEq, Eq)]
enum StructuralConformance {
    /// Not a shape the rule applies to.
    NotApplicable,
    Holds,
    Fails {
        member: String,
        type_id: TypeId,
    },
}

impl TypeSystem {
    /// The traits the compiler auto-derives for eligible aggregate types
    /// (`struct` / `variant` / `enum` / generic instance) and exposes through
    /// method-call and operator dispatch, each paired with the method it
    /// declares. The single source for the auto-derive method ↔ trait mapping:
    /// the dispatch sites read it instead of hardcoding the `"eq"` / `"cmp"`
    /// strings and the per-trait return type. Adding a new auto-derived trait
    /// is one entry here (plus its synthesis in `synthesis::traits`).
    const AUTO_DERIVED_METHODS: &'static [(CompilerItem, &'static str)] =
        &[(CompilerItem::Eq, "eq"), (CompilerItem::Ord, "cmp")];

    /// The return type an auto-derived trait fixes, regardless of what any user
    /// impl writes (`Eq` → `bool`, `Ord` → `Ordering`).
    pub(super) fn auto_derive_return_type(&self, item: CompilerItem) -> TypeId {
        match item {
            CompilerItem::Eq => TypeTable::BOOL,
            _ => self
                .type_table
                .borrow_mut()
                .make_compiler_enum(CompilerItem::Ordering),
        }
    }

    /// Resolve the auto-derived trait that declares `method_name`, returning its
    /// trait name and fixed return type, or `None` when no auto-derived trait
    /// declares that method.
    pub(super) fn auto_derive_by_method(
        &self,
        method_name: &str,
    ) -> Option<(CompilerItem, String, TypeId)> {
        let item = Self::AUTO_DERIVED_METHODS
            .iter()
            .find(|(_, m)| *m == method_name)
            .map(|(it, _)| *it)?;
        let trait_name = self
            .type_table
            .borrow()
            .compiler_trait_name(item)
            .to_string();
        Some((item, trait_name, self.auto_derive_return_type(item)))
    }

    /// [`Self::auto_derive_by_method`] for operator dispatch, which knows the
    /// trait: its compiler item and return type, if `trait_` is auto-derived.
    pub(super) fn auto_derive_by_trait(&self, trait_: DefId) -> Option<(CompilerItem, TypeId)> {
        let item = self.compiler_item_of_trait(trait_)?;
        Self::AUTO_DERIVED_METHODS
            .iter()
            .any(|(derived, _)| *derived == item)
            .then(|| (item, self.auto_derive_return_type(item)))
    }
}

impl<H: CompilerHost> Elaborator<'_, H> {
    /// The written head of `impl Trait for T`, its name, and the declaration it
    /// names. The head carries its own reference site, so an aliased
    /// `impl B for T` answers `Base` rather than a spelling two modules share.
    fn impl_trait_head<'i>(
        &self,
        impl_block: &'i ast::ImplBlock,
    ) -> Option<(&'i ast::Type, String, DefId)> {
        let trait_type = impl_block.trait_type.as_ref()?;
        let decl = self.tysys.resolutions.impl_trait_decl(trait_type)?;
        Some((trait_type, self.get_type_name(trait_type), decl))
    }

    /// Enforce a trait's associated-type bounds (`type X: Bound`) against an
    /// impl's bindings (`type X = Concrete`), skipping still-parametric
    /// bindings, pins included (`type X: Iterator<Item = i32>`). An affine
    /// binding needs `affine type X`, parametric or not.
    pub(super) fn enforce_impl_assoc_type_bounds(&mut self, impl_block: &ast::ImplBlock) {
        let Some(impl_site) = self.impl_family_site(impl_block) else {
            return;
        };
        let (owner, site) = &impl_site;
        for binding in &impl_block.associated_types {
            let Some(decl) = self
                .tysys
                .trait_env
                .assoc_type_decl(owner, &binding.name)
                .cloned()
            else {
                continue;
            };
            let sig = self
                .assoc_type_sig(*owner, &binding.name)
                .expect("an impl is checked outside any signature's build");
            self.check_assoc_binding_params(*owner, &decl, &sig, site, binding);
            let type_id = self
                .annotate_ctx
                .trait_ctx
                .assoc_type_bindings
                .resolved
                .get(&binding.name)
                .copied()
                .unwrap_or_else(|| self.resolve_assoc_binding(Some(&impl_site), binding));
            if !decl.is_affine
                && self
                    .tysys
                    .is_affine(type_id, &self.annotate_ctx.trait_ctx.affine_params())
            {
                let _ = self.emit(TypeError::AffineAssocBinding {
                    type_name: self.tysys.type_id_to_string(type_id),
                    assoc_name: binding.name.clone(),
                    span: binding.span,
                });
            }
            if sig.bounds.is_empty() || !self.tysys.type_table.borrow().binding_is_concrete(type_id)
            {
                continue;
            }
            // The binding answers for every argument the declaration admits,
            // so it is checked over the family's own parameters, which carry
            // the bounds the declaration gives them and nothing more.
            self.with_assoc_params(*owner, &decl.name, &decl.type_params, Some(site), |scope| {
                let owed = scope.bounds_at(*owner, &decl.name, site, &sig.params);
                scope.enforce_trait_refs(type_id, &owed, &binding.name, binding.span);
                // A header whose arguments name no type is reported as such.
                let Some(args) = &site.trait_args else {
                    return;
                };
                scope.in_clause_space(*owner, args, &[], site.base, |e, self_binding| {
                    for bound in &decl.bounds {
                        e.enforce_assoc_type_bounds(
                            type_id,
                            bound,
                            Some(self_binding),
                            binding.span,
                        );
                    }
                });
            });
        }
    }

    /// Report an impl binding `decl` with parameters other than the trait
    /// declares: another count, or other bounds at a position, arguments
    /// included. Names may differ, since each is read as the family's own.
    fn check_assoc_binding_params(
        &mut self,
        owning_trait: DefId,
        decl: &ast::AssociatedTypeDecl,
        sig: &AssocTypeSig,
        site: &FamilySite,
        binding: &ast::AssociatedTypeBinding,
    ) {
        // A header whose trait arguments name no type is reported as such, and
        // a declared bound reading them has nothing to be compared at; the
        // count needs no arguments.
        let agrees = decl.type_params.len() == binding.type_params.len()
            && (site.trait_args.is_none() || {
                let declared = self.param_bounds_at(owning_trait, &decl.name, site, &sig.params);
                let written: Vec<Vec<TraitRef>> = self.with_assoc_params(
                    owning_trait,
                    &decl.name,
                    &binding.type_params,
                    None,
                    |e| e.family_param_bounds(owning_trait, &decl.name, &binding.type_params),
                );
                declared.iter().zip(&written).all(|(d, w)| {
                    d.len() == w.len()
                        && d.iter().all(|bound| {
                            w.iter()
                                .any(|b| bound.decl == b.decl && bound.args == b.args)
                        })
                })
            });
        if agrees {
            return;
        }
        let params_as_written = |params: &[ast::GenericParam]| {
            let mut out = String::new();
            unparse_generic_params_into(params, &mut out);
            out
        };
        let trait_name = self
            .tysys
            .trait_env
            .decl_header_of(&owning_trait)
            .expect("the trait declaring `decl` has a header")
            .name
            .clone();
        let _ = self.emit(TypeError::ImplAssocTypeParamsMismatch {
            trait_name,
            assoc_name: binding.name.clone(),
            declared: params_as_written(&decl.type_params),
            written: params_as_written(&binding.type_params),
            span: binding.span,
        });
    }

    /// Enforce a trait's supertraits against `impl Trait for T`. The whole
    /// closure, not just the direct ones: a supertrait satisfied structurally
    /// has no impl block of its own to carry the rest of the chain. A marker is
    /// held to the derivation's own check, which a member lacking a supertrait
    /// already fails.
    pub(super) fn enforce_impl_supertraits(&mut self, impl_block: &ast::ImplBlock) {
        if impl_block.is_synthesize_request {
            return;
        }
        let Some((trait_type, trait_name, trait_decl)) = self.impl_trait_head(impl_block) else {
            return;
        };
        let self_type = self.resolve_type(&impl_block.ty);
        // The header's arguments as this impl answers them, `Self` included:
        // resolving is what turns `Self::Base` into the type the block binds,
        // and a clause inherited through another trait is answered the same.
        let arg_ids: Vec<TypeId> = written_arg_nodes(trait_type)
            .iter()
            .map(|arg| self.resolve_type(arg))
            .collect();
        let clauses: Vec<(DefId, ast::TraitBound, Vec<ViaClause>)> = self
            .tysys
            .trait_env
            .supertrait_closure(&trait_decl)
            .iter()
            .map(|inherited| {
                (
                    inherited.decl,
                    inherited.bound.clone(),
                    inherited.via.clone(),
                )
            })
            .collect();
        for (decl, bound, via) in clauses {
            let named = self
                .tysys
                .bound_written(&bound)
                .unwrap_or_else(|| FqTraitName::declared(self.tysys.resolutions.defs(), decl));
            let pick = vec![true; bound.type_args.len()];
            let implements =
                self.in_clause_space(trait_decl, &arg_ids, &via, self_type, |e, binding| {
                    let supertrait_trait = e.trait_named_with_resolved_args(named, &bound, &pick);
                    let implements = e.tysys.type_implements_trait(
                        &e.annotate_ctx,
                        self_type,
                        &supertrait_trait,
                    );
                    // The clause's pins are owed as its arguments are:
                    // `Mul<Output = Self>` asks `Output` to be the target.
                    if implements {
                        e.enforce_assoc_type_bounds(
                            self_type,
                            &bound,
                            Some(binding),
                            impl_block.span,
                        );
                    }
                    implements
                });
            if implements {
                continue;
            }
            let supertrait = self.tysys.resolutions.defs().name(decl).to_string();
            let type_name = self.tysys.type_id_to_string(self_type);
            let reason = self.tysys.trait_unimpl_reason_chain(
                &self.annotate_ctx,
                &self.type_lookup(),
                self_type,
                decl,
                &supertrait,
            );
            let _ = self.emit(TypeError::SupertraitNotSatisfied {
                type_name,
                trait_name: trait_name.clone(),
                supertrait,
                reason,
                span: impl_block.span,
            });
        }
    }

    /// Run `body` where a clause an impl owes is read: `root`'s parameters at
    /// `args`, each step of `via` resolved in turn, and `Self` the `subject` as
    /// the trait writing the clause sees it. A spelling carries none of that:
    /// `X::Item` under `X = Feed` is what `impl Src for Feed` binds it to, and
    /// a default left to the trait reads `Self` as the target (`Add<Rhs =
    /// Self>` at `impl Add for P` is `Add<P>`).
    fn in_clause_space<R>(
        &mut self,
        root: DefId,
        args: &[TypeId],
        via: &[ViaClause],
        subject: TypeId,
        body: impl FnOnce(&mut Self, SelfBinding) -> R,
    ) -> R {
        let space = self.inherited_space(root, args, via, subject);
        let binding = self
            .tysys
            .clause_self_binding(subject, clause_writer(root, via), &space);
        self.with_type_params_bound(&space, |e| {
            e.with_self_binding(binding, |e| body(e, binding))
        })
    }

    /// Require each method an impl writes for its trait to take and return
    /// what the trait declares, read at this impl: `Self` as the target, the
    /// trait's parameters as the header's arguments, `Self::X` as the impl's
    /// binding, and the method's own parameters as the impl method's. A call
    /// through a bound is typed against the trait, so a disagreeing impl
    /// receives values it was never written for.
    pub(super) fn enforce_impl_method_signatures(&mut self, impl_block: &ast::ImplBlock) {
        if impl_block.is_synthesize_request {
            return;
        }
        let signatures = Rc::clone(&self.tysys.signatures);
        let impl_def = self.tysys.def_at(impl_block.id);
        let impl_sig = signatures.impl_sig(impl_def);
        let Some(trait_decl) = impl_sig.trait_decl else {
            return;
        };
        if self.tysys.resolutions.defs().kind(trait_decl).is_effect() {
            self.enforce_handler_method_signatures(
                impl_block,
                trait_decl,
                &impl_sig.trait_type_args,
            );
            return;
        }
        let Some(trait_sig) = signatures.trait_sig(trait_decl) else {
            return;
        };
        let Some(header) = self.tysys.trait_env.decl_header_of(&trait_decl).cloned() else {
            return;
        };
        let target = self.tysys.type_table.borrow().impl_target_whole(impl_def);
        let Some(trait_args) = self.trait_args_at(trait_decl, target, &impl_sig.trait_type_args)
        else {
            return;
        };
        let slot = |index| TypeParamId {
            owner: trait_decl,
            index,
        };
        let self_slot = TypeParamId::trait_self(trait_decl);
        let mut slots = TypeArgMap::default();
        slots.insert(self_slot, target);
        let mut header_space = ParamSpace::new();
        for supplied in trait_params_from_impl(&header.type_params, &trait_args) {
            let arg =
                (supplied.written(&self.tysys.type_table)).expect("defaults fill every argument");
            slots.insert(slot(supplied.slot), arg);
            header_space.push((
                ParamRef::declared(supplied.param, &self.tysys.resolutions),
                arg,
            ));
        }
        let answers: Vec<ProjectionAnswer> = impl_sig
            .associated_types
            .iter()
            .map(|(name, &answer)| ProjectionAnswer::at_any(trait_decl, name.clone(), answer))
            .collect();
        let projections = SlotProjections::from_iter([(self_slot, answers)]);

        for method in &impl_block.methods {
            let Some(declared) = trait_sig.method(&method.name) else {
                continue;
            };
            let Some(written) = signatures.method_sig(self.tysys.def_at(method.id)) else {
                continue;
            };
            // A count disagreement is reported on its own, and leaves no
            // positions to pair.
            if declared.sig.decl.param_types.len() != written.decl.param_types.len()
                || declared.sig.own_type_params().len() != written.own_type_params().len()
            {
                continue;
            }
            let mut method_slots = slots.clone();
            {
                let table = self.tysys.type_table.borrow();
                for ((_, from), (_, to)) in declared
                    .sig
                    .own_type_params()
                    .iter()
                    .zip(written.own_type_params())
                {
                    method_slots.insert(table.declared_param(*from), *to);
                }
            }
            // The impl's own effect parameters stand where the trait's do, in
            // the order both declare them.
            let renamed: EffectRows = declared
                .sig
                .decl
                .own_effects
                .iter()
                .zip(&written.decl.own_effects)
                .map(|(from, to)| {
                    (
                        RowVar::Param(from.binder),
                        vec![EffectRef::Param(to.clone())],
                    )
                })
                .collect();
            let expected = declared.sig.decl.instantiate_bound(
                &self.tysys.type_table,
                &method_slots,
                &projections,
                &renamed,
            );
            // A closure bound is part of the signature: a caller through the
            // trait passes what the trait's bound admits.
            let closure_bounds: Vec<(SigPosition, TypeId, TypeId)> = declared
                .sig
                .own_type_params()
                .iter()
                .zip(written.own_type_params())
                .filter_map(|((_, from), (name, to))| {
                    let mut table = self.tysys.type_table.borrow_mut();
                    let declared = table.declared_fn_bound(table.type_param_id(*from)?);
                    let found = table.declared_fn_bound(table.type_param_id(*to)?);
                    let expected = declared.map(|bound| {
                        let bound = table.substitute_type_params(bound, &method_slots);
                        table.substitute_effect_rows(bound, &renamed)
                    });
                    (expected != found).then(|| {
                        (
                            SigPosition::ClosureBound(name.clone()),
                            expected.unwrap_or(*from),
                            found.unwrap_or(*to),
                        )
                    })
                })
                .collect();
            let value_params = method
                .params
                .iter()
                .filter(|p| p.self_kind == SelfKind::None);
            let positions = std::iter::repeat_n(SigPosition::Receiver, written.first_value_param())
                .chain(value_params.map(|p| SigPosition::Param(p.name.clone())))
                .zip(expected.param_types.iter().zip(&written.decl.param_types))
                .map(|(position, (&expected, &found))| (position, expected, found))
                .chain(std::iter::once((
                    SigPosition::Return,
                    expected.return_type,
                    written.decl.return_type.unwrap_or(TypeTable::UNIT),
                )))
                .chain(closure_bounds);
            self.report_signature_mismatches(&header.name, method, positions);
            self.enforce_impl_method_bounds(
                method,
                &declared.sig,
                written,
                &header_space,
                &renamed,
            );
        }
    }

    /// Require each of `method`'s own type parameters to need no more than
    /// the trait method `declared` does of it: a caller through the trait
    /// passes what the trait's bounds admit. The impl's bounds are asked of
    /// the parameter bounded by the trait's alone, read at this impl with
    /// `renamed` standing the impl's effect parameters where the trait's are,
    /// so a supertrait of a trait bound is met as any bound is.
    fn enforce_impl_method_bounds(
        &mut self,
        method: &ast::Function,
        declared: &sig::MethodSig,
        written: &sig::MethodSig,
        header_space: &ParamSpace,
        renamed: &EffectRows,
    ) {
        let impl_params = sig::own_params_of(&method.type_params);
        let ids = written.own_type_param_ids();
        let mut space = header_space.clone();
        space.extend(ParamRef::space(
            &declared.own_params,
            &ids,
            &self.tysys.resolutions,
        ));
        // The trait's bounds name the trait's parameters, which the impl's
        // frame does not bind, so they are resolved here rather than read
        // where they are written.
        let trait_bounds: Vec<Vec<ResolvedBound>> = declared
            .own_params
            .iter()
            .map(|trait_param| {
                trait_param
                    .real_bounds()
                    .iter()
                    .filter_map(|bound| {
                        let named = self.tysys.bound_written(bound)?;
                        let pick = vec![true; bound.type_args.len()];
                        Some(self.with_type_params_bound(&space, |e| {
                            let trait_ = e.trait_named_with_resolved_args(named, bound, &pick);
                            let pins = bound
                                .assoc_types
                                .iter()
                                .map(|pin| {
                                    let ty = e.resolve_type(&pin.ty);
                                    let ty = e
                                        .tysys
                                        .type_table
                                        .borrow_mut()
                                        .substitute_effect_rows(ty, renamed);
                                    (pin.name.clone(), ty)
                                })
                                .collect();
                            ResolvedBound {
                                trait_: TypeTable::trait_at_rows(&trait_, renamed),
                                pins,
                            }
                        }))
                    })
                    .collect()
            })
            .collect();
        let self_binding = self.self_binding();
        let mut scope = self.enter_inherited_type_param_scope();
        for ((bounds, impl_param), &id) in trait_bounds.into_iter().zip(&impl_params).zip(&ids) {
            let index = scope
                .tysys
                .type_table
                .borrow()
                .type_param_id(id)
                .expect("a method's own parameter is a declared slot")
                .index;
            // The `affine` mark is compared on its own, where the impl's is
            // checked against the trait's.
            let binder = BinderInScope::declared(index, id, impl_param);
            scope.bind_param(&impl_param.name, binder, Vec::new());
            scope.give_resolved_bounds(id, bounds);
        }
        scope.enforce_type_arg_bounds(
            &impl_params,
            &ids,
            &[],
            self_binding,
            &EffectRows::default(),
            method.name_span,
        );
    }

    /// Require each handler method to take and return what its operation
    /// declares: after the handler's own receiver, if any, the operation's
    /// parameters, a resource instance method's handle first. `resume` hands
    /// the result to a caller typed against the operation, and an async
    /// operation's caller waits on the `AsyncCall<T>` that carries it.
    fn enforce_handler_method_signatures(
        &self,
        impl_block: &ast::ImplBlock,
        handled: DefId,
        handled_args: &[TypeId],
    ) {
        let signatures = Rc::clone(&self.tysys.signatures);
        let effect_name = self.tysys.resolutions.defs().name(handled).to_string();
        for method in &impl_block.methods {
            let Some(op) = signatures.resource_method_sig(handled, &method.name) else {
                continue;
            };
            let Some(written) = signatures.method_sig(self.tysys.def_at(method.id)) else {
                continue;
            };
            let found_params = &written.decl.param_types[written.first_value_param()..];
            let expected = op.instantiate_call(&self.tysys.type_table, handled_args, &[]);
            if expected.param_types.len() != found_params.len() {
                let _ = self.emit(TypeError::TraitMethodArityMismatch {
                    trait_name: effect_name.clone(),
                    method_name: method.name.clone(),
                    list: ParamList::Value,
                    expected: expected.param_types.len(),
                    found: found_params.len(),
                    span: method.name_span,
                });
                continue;
            }
            // The handle crosses by whatever reference the handler takes it.
            let handle_at = (op.self_kind != SelfKind::None).then_some(0);
            let table = self.tysys.type_table.borrow();
            let resumed = if op.is_async {
                table.as_async_call(expected.return_type)
            } else {
                Some(expected.return_type)
            };
            // An async operation declared without `AsyncCall<T>` is reported
            // at its declaration, which leaves nothing to compare.
            let Some(resumed) = resumed else {
                continue;
            };
            let value_params = method
                .params
                .iter()
                .filter(|p| p.self_kind == SelfKind::None)
                .map(|p| SigPosition::Param(p.name.clone()));
            let positions: Vec<(SigPosition, TypeId, TypeId)> = value_params
                .zip(expected.param_types.iter().zip(found_params))
                .enumerate()
                .map(|(index, (position, (&expected, &found)))| {
                    if handle_at == Some(index) {
                        (position, table.peel_refs(expected), table.peel_refs(found))
                    } else {
                        (position, expected, found)
                    }
                })
                .chain(std::iter::once((
                    SigPosition::Return,
                    resumed,
                    written.decl.return_type.unwrap_or(TypeTable::UNIT),
                )))
                .collect();
            drop(table);
            self.report_signature_mismatches(&effect_name, method, positions);
        }
    }

    /// Report each position where `method` writes a type other than the one
    /// `owner` declares.
    fn report_signature_mismatches(
        &self,
        owner: &str,
        method: &ast::Function,
        positions: impl IntoIterator<Item = (SigPosition, TypeId, TypeId)>,
    ) {
        for (position, expected, found) in positions {
            let table = self.tysys.type_table.borrow();
            // A closure bound one side declares and the other does not, which
            // stands as the parameter itself, differs whatever it names.
            let one_sided = matches!(position, SigPosition::ClosureBound(_))
                && table.type_param_id(expected).is_some() != table.type_param_id(found).is_some();
            // A projection left open names a type only an instantiation
            // settles, so only the structure around it can differ here.
            if expected == found || (!one_sided && table.may_be_one_type(expected, found)) {
                continue;
            }
            drop(table);
            let _ = self.emit(TypeError::TraitMethodTypeMismatch {
                trait_name: owner.to_string(),
                method_name: method.name.clone(),
                position,
                expected: self.tysys.type_id_to_string(expected),
                found: self.tysys.type_id_to_string(found),
                span: method.name_span,
            });
        }
    }

    /// `trait_` with every argument that reads an associated type resolved at
    /// `type_args`, what the site answers for `params`. `T::Assoc` denotes no
    /// type until `T` is one, so re-spelling it at the site drops its base.
    pub(super) fn bound_trait_at_args(
        &mut self,
        trait_: FqTraitName,
        bound: &ast::TraitBound,
        params: &[ast::GenericParam],
        type_args: &[TypeId],
        self_binding: Option<SelfBinding>,
    ) -> FqTraitName {
        let pick = self.args_reading_a_projection(bound, params, self_binding);
        if !pick.contains(&true) {
            return trait_;
        }
        let space = ParamRef::space(params, type_args, &self.tysys.resolutions);
        self.with_type_params_bound(&space, |e| {
            e.under_self_binding(self_binding, |e| {
                e.trait_named_with_resolved_args(trait_, bound, &pick)
            })
        })
    }

    /// Which of `bound`'s arguments read an associated type off a parameter the
    /// site supplies: a written `T::Assoc`, or a base a substitution put there.
    /// Such an argument names no type until its base is one, so the site
    /// resolves it at its own arguments rather than re-spelling it
    /// (WEP-2026-08-12).
    ///
    /// Matched by the binder the projection stands on, not by its spelling.
    /// `Self` is the one base no binder carries, and a receiver is what supplies
    /// it, so an argument mentioning it is read only where one is bound.
    fn args_reading_a_projection(
        &self,
        bound: &ast::TraitBound,
        params: &[ast::GenericParam],
        self_binding: Option<SelfBinding>,
    ) -> Vec<bool> {
        let binders: Vec<AstId> = params.iter().map(|param| param.id).collect();
        bound
            .type_args
            .iter()
            .map(|ty| {
                self.tysys.reads_a_projection(ty, &binders)
                    || (self_binding.is_some() && ty.mentions("Self"))
            })
            .collect()
    }

    /// `fq` with each argument `pick` marks resolved in this frame rather than
    /// read as the spelling it was written with. `pick` is by position, since
    /// deciding it may need the resolutions the walk cannot borrow.
    pub(super) fn trait_named_with_resolved_args(
        &mut self,
        fq: FqTraitName,
        bound: &ast::TraitBound,
        pick: &[bool],
    ) -> FqTraitName {
        debug_assert_eq!(pick.len(), bound.type_args.len());
        let resolved: Vec<Option<TypeId>> = bound
            .type_args
            .iter()
            .zip(pick)
            .map(|(ty, &take)| take.then(|| self.resolve_type(ty)))
            .collect();
        if resolved.iter().all(Option::is_none) {
            return fq;
        }
        let table = self.tysys.type_table.borrow();
        trait_named_by_position(fq, &table, |i| resolved.get(i).copied().flatten())
    }
}

impl TypeSystem {
    /// The declared type parameters of an already-identified trait: the
    /// `<T, U>` of `trait Foo<T, U>`.
    pub(super) fn trait_decl_type_params_of(&self, key: &DefId) -> Option<Vec<ast::GenericParam>> {
        self.trait_env
            .decl_header_of(key)
            .map(|header| header.type_params.clone())
    }

    fn reads_a_projection(&self, ty: &ast::Type, binders: &[AstId]) -> bool {
        ty.any(&mut |ty| {
            matches!(ty, ast::Type::NamespacedGeneric(ns)
                if matches!(self.resolutions.get(ns.id),
                    Resolution::Projection(base) if binders.contains(&base)))
        })
    }

    /// The trait a compiler item names, as an identity.
    ///
    /// A compiler item is a declaration the compiler knows by construction, so
    /// a check phrased against one asks for *that* declaration — never for
    /// whatever a module's `Iterator` happens to be.
    pub(super) fn compiler_trait_def(&self, item: CompilerItem) -> Option<DefId> {
        self.type_table.borrow().compiler_items().trait_def(item)
    }

    /// [`Self::compiler_trait_def`] as a trait reference. A compiler item
    /// declares its own parameter defaults, so the reference writes no argument.
    pub(super) fn compiler_trait(&self, item: CompilerItem) -> Option<FqTraitName> {
        Some(FqTraitName::declared(
            self.resolutions.defs(),
            self.compiler_trait_def(item)?,
        ))
    }

    /// The declaration `type_id` is an instance of. `None` where its head names
    /// none: a type parameter, a projection, an anonymous shape.
    pub(crate) fn type_def(&self, type_id: TypeId) -> Option<DefId> {
        let table = self.type_table.borrow();
        let peeled = table.peel_refs(type_id);
        if let Some(def) = table.nominal_def(peeled) {
            return Some(def);
        }
        // `Array<T>` is declared definitionless, so its instantiation carries no
        // `def` and the compiler item names the declaration instead.
        let decl = table.decl_of_type(peeled)?;
        drop(table);
        self.resolutions.defs().of_ast_id(decl)
    }

    /// Whether `type_id` implements `trait_`, at the arguments `trait_` writes
    /// for the trait's own parameters.
    ///
    /// The trait arrives as one value carrying both. There is no name beside it
    /// to compare instead, and no way to pass the identity while dropping the
    /// arguments — the two shapes that let this query answer about a trait the
    /// caller did not ask about.
    pub(super) fn type_implements_trait(
        &self,
        ctx: &Scope,
        type_id: TypeId,
        trait_: &FqTraitName,
    ) -> bool {
        // A binder-headed name declares nothing, so no impl answers it.
        if trait_.canonical().is_none() {
            return false;
        }
        // The answer is the solver's, and so are the bodies it owes
        // (WEP 2026-09-01).
        let answer = self.solver().answer_owing(self, ctx, type_id, trait_);
        let holds = answer.is_some();
        self.record_owed(answer.into_iter().flatten());
        holds
    }

    fn record_owed(&self, bodies: impl IntoIterator<Item = OwedBody>) {
        let mut table = self.type_table.borrow_mut();
        for body in bodies {
            table.record_bound_driven_synth_request(&body.head, &body.module, &body.trait_);
        }
    }

    /// The errors for a tie the order left among one trait's impls
    /// (`docs/wep-2026-09-01-trait-resolution.md`), naming value blankets by
    /// their bounds and every other impl, a variadic one included, by its header.
    pub(super) fn tied_impl_errors(
        &self,
        tied: &[Option<DefId>],
        trait_: &FqTraitName,
        receiver: TypeId,
        span: Span,
    ) -> Vec<TypeError> {
        let env = &self.trait_env;
        let (blankets, heads): (Vec<DefId>, Vec<DefId>) = tied
            .iter()
            .flatten()
            .copied()
            .collect::<IndexSet<_>>()
            .into_iter()
            .partition(|&def| {
                env.blanket_of_block(def)
                    .is_some_and(|b| matches!(b.receiver, BlanketReceiver::Value))
            });
        let receiver = self.type_id_to_string(receiver);
        let mut errors = Vec::new();
        if let [_, _, ..] = blankets.as_slice() {
            errors.push(TypeError::AmbiguousValueBlankets {
                trait_name: trait_.to_display(),
                receiver: receiver.clone(),
                bounds: blankets
                    .iter()
                    .map(|def| receiver_as_written(&env.impl_headers[def]))
                    .collect(),
                span,
            });
        }
        if let [_, _, ..] = heads.as_slice() {
            errors.push(TypeError::AmbiguousHeadImpls {
                trait_name: trait_.to_display(),
                receiver,
                headers: heads
                    .iter()
                    .map(|def| header_as_written(&env.impl_headers[def]))
                    .collect(),
                span,
            });
        }
        errors
    }

    /// The trait a bound names, with the arguments it writes for that trait's
    /// own parameters, spelled the way the impl that answers it spells them.
    pub(super) fn bound_written(&self, bound: &ast::TraitBound) -> Option<FqTraitName> {
        let decl = self.resolutions.bound_decl(bound)?;
        let named = FqTraitName::declared(self.resolutions.defs(), decl);
        if bound.type_args.is_empty() {
            return Some(named);
        }
        Some(
            self.trait_env
                .fq_trait_named_by_bound(named, bound, &self.resolutions),
        )
    }

    /// The first of `bounds` that `type_id` does not answer, each at the
    /// arguments it writes. A type or argument naming only variables a pending
    /// call is still to answer may become one that does, and is checked once it
    /// is answered.
    fn unmet_bound<'b>(
        &self,
        ctx: &Scope,
        type_id: TypeId,
        bounds: &'b [FqTraitName],
        unsettled: Unsettled,
    ) -> Option<&'b FqTraitName> {
        let table = self.type_table.borrow();
        if ctx.awaits_pending_call(&table, type_id) {
            return None;
        }
        let awaiting: Vec<bool> = bounds
            .iter()
            .map(|trait_| ctx.trait_awaits_pending_call(&table, trait_))
            .collect();
        let unsettled = match unsettled {
            Unsettled::MayHold if table.infer_vars_in(type_id).is_empty() => Unsettled::Fails,
            Unsettled::MayHold | Unsettled::Fails => unsettled,
        };
        drop(table);
        bounds
            .iter()
            .zip(awaiting)
            .find(|&(trait_, awaits)| {
                !awaits
                    && !self.type_implements_trait(ctx, type_id, trait_)
                    && match unsettled {
                        Unsettled::Fails => true,
                        Unsettled::MayHold => !self.solver().may_hold(self, ctx, type_id, trait_),
                    }
            })
            .map(|(trait_, _)| trait_)
    }

    /// `answer` under the recursion guard. A question already open does not
    /// hold: reached through bounds alone, it grounds nothing (WEP 2026-09-01).
    fn asking(
        ctx: &Scope,
        type_id: TypeId,
        trait_: DefId,
        wanted: &[FqTypeName],
        answer: impl FnOnce() -> bool,
    ) -> bool {
        // Keyed by the arguments too: the same trait asked at two
        // instantiations is two questions, and only one of them may hold.
        let frame = TraitCheckFrame {
            type_id,
            trait_,
            wanted: wanted.to_vec(),
        };
        if ctx.trait_check_stack.borrow().contains(&frame) {
            return false;
        }
        let _open = OpenQuestion::open(&ctx.trait_check_stack, frame);
        answer()
    }

    /// Whether `type_id` satisfies `trait_` at the type itself, without peeling
    /// a newtype — rank 1's question, where [`Self::type_implements_trait`]
    /// answers dispatch's (`docs/wep-2026-09-01-trait-resolution.md`).
    pub(super) fn type_implements_trait_here(
        &self,
        ctx: &Scope,
        scope: &TypeLookup,
        type_id: TypeId,
        trait_: &FqTraitName,
    ) -> bool {
        let is_newtype = matches!(
            self.type_table.borrow().get(type_id),
            ResolvedType::Newtype { .. }
        );
        if !is_newtype {
            return self.type_implements_trait(ctx, type_id, trait_);
        }
        // The two facts a newtype owns rather than inherits: it has a name, and
        // it is a newtype (WEP 2026-06-13). Both are synthesized, so no impl
        // block exists for the index search below to find, and both hold at
        // depth 0 — which is what makes a `ReflectNewtype`-keyed blanket
        // outrank one the base satisfies.
        let Some(decl) = trait_.canonical() else {
            return false;
        };
        if matches!(
            self.on_bound_of(decl),
            Some(OnBoundTrait::Reflect | OnBoundTrait::ReflectNewtype)
        ) {
            return true;
        }
        let wanted = trait_.args();
        // The newtype's own arguments: an impl naming `W<i32>` answers nothing
        // at `W<String>`.
        let (receiver, args) = {
            let table = self.type_table.borrow();
            (
                table.impl_receiver_key(type_id),
                table.declared_type_args(type_id),
            )
        };
        Self::asking(ctx, type_id, decl, wanted, || {
            self.find_trait_impl_for_type_with_args(
                ctx,
                scope,
                Some(type_id),
                &receiver,
                decl,
                args.as_deref(),
                NewtypePeel::Here,
                wanted,
            )
        })
    }

    /// Whether every member of `resolved` satisfies `trait_` under `tr`'s
    /// structural rule, and which one decided when they do not. One walk: the
    /// check takes the yes and the diagnostic the no, so they cannot disagree.
    fn structural_conformance(
        &self,
        ctx: &Scope,
        scope: &TypeLookup,
        resolved: &ResolvedType,
        tr: OnBoundTrait,
        trait_: &FqTraitName,
    ) -> StructuralConformance {
        let mut failing: Option<(String, TypeId)> = None;
        let walked =
            self.walk_structural_derive_members(scope, resolved, tr, &mut |member, member_tid| {
                if self.type_implements_trait(ctx, member_tid, trait_) {
                    true
                } else {
                    failing = Some((member.describe(), member_tid));
                    false
                }
            });
        match (walked, failing) {
            (Some(true), _) => StructuralConformance::Holds,
            (_, Some((member, type_id))) => StructuralConformance::Fails { member, type_id },
            _ => StructuralConformance::NotApplicable,
        }
    }

    /// Why `type_id` does not implement a derived trait, one step per member,
    /// deepest cause last; empty when no member explains it.
    pub(super) fn trait_unimpl_reason_chain(
        &self,
        ctx: &Scope,
        scope: &TypeLookup,
        type_id: TypeId,
        trait_: DefId,
        trait_name: &str,
    ) -> Vec<String> {
        let mut chain = Vec::new();
        let Some(tr) = self
            .on_bound_of(trait_)
            .filter(|tr| tr.is_field_recursive())
        else {
            return chain;
        };
        let fq_trait = FqTraitName::declared(self.resolutions.defs(), trait_);
        let mut type_id = type_id;
        // Bounded, so a pathologically nested (or cyclic) type cannot produce
        // an unbounded chain.
        while chain.len() < 8 {
            let written_instead = match tr {
                OnBoundTrait::Eq
                    if self.comparison_written_alone(type_id) == Some(OnBoundTrait::Ord) =>
                {
                    Some(format!(
                        "`{}` takes `Eq` from its written `cmp`, and does not implement `Ord`",
                        self.type_id_to_string(type_id)
                    ))
                }
                _ => self.comparison_withheld_note(tr, type_id),
            };
            if let Some(why) = written_instead {
                chain.push(why);
                break;
            }
            // A written impl reads none of the members the walk below names.
            if let Some(bounded) = self.written_bounded_args(type_id, trait_) {
                let unmet = bounded.into_iter().find(|&(arg, bound)| {
                    !self.type_implements_trait(
                        ctx,
                        arg,
                        &FqTraitName::declared(self.resolutions.defs(), bound),
                    )
                });
                let Some((arg, bound)) = unmet else {
                    break;
                };
                let owner = self.type_id_to_string(type_id);
                let arg_ty = self.type_id_to_string(arg);
                if bound != trait_ {
                    let bound_name = self.resolutions.defs().name(bound);
                    chain.push(format!(
                        "`{owner}` implements `{trait_name}` only where `{arg_ty}` implements `{bound_name}`"
                    ));
                    break;
                }
                chain.push(format!(
                    "`{owner}` implements `{trait_name}` only where `{arg_ty}` does"
                ));
                type_id = arg;
                continue;
            }
            if let Some(why) = self.unsourced_note(scope, type_id, trait_) {
                chain.push(why);
                break;
            }
            let resolved = self.type_table.borrow().get(type_id).clone();
            let StructuralConformance::Fails {
                member: label,
                type_id: member_tid,
            } = self.structural_conformance(ctx, scope, &resolved, tr, &fq_trait)
            else {
                break;
            };
            let owner = self.type_id_to_string(type_id);
            let member_ty = self.type_id_to_string(member_tid);
            chain.push(format!(
                "`{owner}` does not implement `{trait_name}` because {label} of type `{member_ty}` does not implement `{trait_name}`"
            ));
            type_id = member_tid;
        }
        chain
    }

    /// [`SolverBridge::written_over`] at `type_id`'s declaration, each bound
    /// with the argument it is on.
    fn written_bounded_args(&self, type_id: TypeId, trait_: DefId) -> Option<Vec<(TypeId, DefId)>> {
        let bounds = self
            .solver()
            .written_over(self.represented_decl(type_id)?, trait_)?;
        if bounds.is_empty() {
            return Some(Vec::new());
        }
        let table = self.type_table.borrow();
        let args = table
            .generic_type_args(table.representation_head(type_id))
            .expect("an argument the impl bounds is one the instance carries");
        Some(
            bounds
                .into_iter()
                .map(|(position, bound)| (args[position], bound))
                .collect(),
        )
    }

    /// The declaration `type_id` represents, where no source of `trait_` holds
    /// of it ([`SolverBridge::sourced`]).
    fn unsourced(&self, type_id: TypeId, trait_: DefId) -> Option<DefId> {
        self.represented_decl(type_id)
            .filter(|&decl| !self.solver().sourced(decl, trait_))
    }

    /// Why `type_id` derives no `trait_`: no source of it holds of the type.
    /// `None` where one does.
    pub(super) fn unsourced_note(
        &self,
        scope: &TypeLookup,
        type_id: TypeId,
        trait_: DefId,
    ) -> Option<String> {
        let decl = self.unsourced(type_id, trait_)?;
        Some(
            match scope
                .struct_fields_of(decl)
                .and_then(|info| info.closure(self.resolutions.defs().reaches()))
            {
                Some(closure) => format!(
                    "{}\n  hint: {}, or write the impl",
                    closure.explain(),
                    closure.widen()
                ),
                None => format!(
                    "`{}` does not meet the reflection bound the derivation of `{}` states",
                    self.type_id_to_string(type_id),
                    self.resolutions.defs().name(trait_)
                ),
            },
        )
    }

    /// Which [`OnBoundTrait`] `trait_` is, by identity.
    pub(super) fn on_bound_of(&self, trait_: DefId) -> Option<OnBoundTrait> {
        OnBoundTrait::of_compiler_item(self.compiler_item_of_trait(trait_)?)
    }

    /// Whether `trait_` is the prelude's `Display`. Not an [`OnBoundTrait`] —
    /// it is never auto-derived except for a plain enum.
    pub(super) fn is_display_trait_of(&self, trait_: DefId) -> bool {
        self.compiler_trait_def(CompilerItem::Display) == Some(trait_)
    }

    fn walk_structural_derive_members(
        &self,
        scope: &TypeLookup,
        resolved: &ResolvedType,
        tr: OnBoundTrait,
        visit: &mut dyn FnMut(StructuralMember<'_>, TypeId) -> bool,
    ) -> Option<bool> {
        // A member is read at the instance: `items: List<T>` is `List<i32>`
        // at `Gen<i32>`, however deep the parameter sits.
        let at_instance = |params: &[TypeId], type_args: &[TypeId], tid: TypeId| {
            if type_args.is_empty() {
                return tid;
            }
            let mut table = self.type_table.borrow_mut();
            let substitution = table.bind_params(params, type_args);
            table.substitute_type_params(tid, &substitution)
        };
        let walk_struct = |info: &StructFieldInfo,
                           type_args: &[TypeId],
                           visit: &mut dyn FnMut(StructuralMember<'_>, TypeId) -> bool|
         -> bool {
            info.fields.iter().all(|(fname, tid, _)| {
                let member = at_instance(&info.type_param_type_ids, type_args, *tid);
                visit(StructuralMember::Field(fname), member)
            })
        };
        let walk_variant = |info: &VariantInfo,
                            type_args: &[TypeId],
                            visit: &mut dyn FnMut(StructuralMember<'_>, TypeId) -> bool|
         -> bool {
            info.cases
                .iter()
                .filter(|c| c.has_payload(&self.type_table.borrow()))
                .all(|c| {
                    let member = at_instance(&info.type_param_type_ids, type_args, c.payload);
                    visit(StructuralMember::Case(&c.name), member)
                })
        };
        let resource = self.type_table.borrow().resource_def_in(resolved);
        if let Some(def) = resource {
            // Two extern handles are equal exactly when they are one object.
            return (tr == OnBoundTrait::Eq
                && self.type_table.borrow().is_unrestricted_resource(def))
            .then_some(true);
        }
        match resolved {
            ResolvedType::Enum { .. } => Some(true),
            // A bitmask has no members to recurse into, like a plain `enum`.
            ResolvedType::Flags { .. } => Some(true),
            ResolvedType::Struct {
                def: StructDef::Decl(def),
                type_args,
            } if !type_args.is_empty() => {
                let info = scope.struct_fields_of(*def)?;
                Some(walk_struct(info, type_args, visit))
            }
            ResolvedType::Struct { def, .. } => {
                // An anonymous struct has fields to walk like any other; it
                // just has no declaration to reach them through. Asking the
                // head answers for both, which is what lets a `{ ..ctx, x }`
                // literal satisfy a structural bound at all.
                let info = scope.struct_fields_of_head(*def)?;
                Some(walk_struct(info, &[], visit))
            }
            ResolvedType::Variant { def, type_args } => {
                let info = scope.variant_cases_of(*def)?;
                Some(walk_variant(info, type_args, visit))
            }
            _ => None,
        }
    }

    pub(super) fn structurally_derivable_for_explicit_request(
        &self,
        ctx: &Scope,
        scope: &TypeLookup,
        type_id: TypeId,
        tr: OnBoundTrait,
    ) -> bool {
        let Some(trait_def) = self.compiler_trait_def(tr.compiler_item()) else {
            return false;
        };
        let trait_ = FqTraitName::declared(self.resolutions.defs(), trait_def);
        if tr.is_total() {
            return true;
        }
        if tr == OnBoundTrait::Default {
            return self.is_defaultable_struct(scope, type_id);
        }
        match tr {
            OnBoundTrait::Eq
                if self.comparison_written_alone(type_id) == Some(OnBoundTrait::Ord) =>
            {
                return true;
            }
            OnBoundTrait::Ord if self.ord_withheld_by(type_id).is_some() => return false,
            OnBoundTrait::Hash if self.hash_withheld_by(type_id).is_some() => return false,
            _ => {}
        }
        let resolved = self.type_table.borrow().get(type_id).clone();
        match &resolved {
            ResolvedType::Newtype { base_type, .. } => {
                self.type_implements_trait(ctx, *base_type, &trait_)
            }
            ResolvedType::Flags { .. } => self.type_implements_trait(ctx, TypeTable::U32, &trait_),
            _ if self.unsourced(type_id, trait_def).is_some() => false,
            nominal => {
                // A marker on a generic declaration (`impl<T> Eq for Pair<T>;`)
                // asks whether the *declaration* derives, and its body is
                // emitted per instantiation: a member that is one of the
                // declaration's own parameters is that instantiation's to
                // answer (WEP 2026-06-25). Not the receiver-versus-impl-bound
                // question `enforce_impl_type_arg_bounds` asks, which admits no
                // such deferral.
                self.walk_structural_derive_members(scope, nominal, tr, &mut |_, member| {
                    matches!(
                        self.type_table.borrow().get(member),
                        ResolvedType::TypeParam { .. }
                            | ResolvedType::TypePack { .. }
                            | ResolvedType::PackElement { .. }
                    ) || self.type_implements_trait(ctx, member, &trait_)
                }) == Some(true)
            }
        }
    }

    /// Why `type_id` derives no `Default`, which only a non-generic struct
    /// whose every field declares a default does.
    pub(super) fn default_withheld_note(&self, scope: &TypeLookup, type_id: TypeId) -> String {
        let Some(info) = self
            .represented_decl(type_id)
            .and_then(|def| scope.struct_fields_of(def))
        else {
            return "only a struct derives `Default`; write the impl".to_string();
        };
        if !info.type_param_type_ids.is_empty() {
            return "a generic struct derives no `Default`; write the impl".to_string();
        }
        let (name, _, _) = info
            .fields
            .iter()
            .zip(&info.field_defaults)
            .find_map(|(field, default)| default.is_none().then_some(field))
            .expect("a non-generic struct deriving no `Default` has a field without one");
        format!("field `{name}` has no default expression")
    }

    fn is_defaultable_struct(&self, scope: &TypeLookup, type_id: TypeId) -> bool {
        self.represented_decl(type_id)
            .and_then(|def| self.auto_derive_default_struct_type(scope, def))
            .is_some()
    }

    /// The declaration `type_id`'s representation instantiates: a newtype has
    /// no derivation of its own, and the one its representation carries answers.
    fn represented_decl(&self, type_id: TypeId) -> Option<DefId> {
        let table = self.type_table.borrow();
        table.nominal_def(table.representation_head(type_id))
    }

    /// The `Ref` marker's eligibility: whether a value of this type is a Wasm GC
    /// reference (WEP 2026-01-20). A `Newtype` follows its base type.
    pub(super) fn is_ref_identity(&self, resolved: &ResolvedType) -> bool {
        let resource = self.type_table.borrow().resource_def_in(resolved);
        if let Some(def) = resource {
            // An affine resource is an object, its box (WEP: Affine Types).
            return !self.type_table.borrow().is_unrestricted_resource(def);
        }
        match resolved {
            // `i128` / `u128` are prelude structs, so they answer through the
            // `Struct` arm rather than here.
            ResolvedType::Primitive(_) => false,
            ResolvedType::Struct { .. }
            | ResolvedType::Variant { .. }
            | ResolvedType::Tuple(_)
            | ResolvedType::BuiltinArray(_)
            | ResolvedType::Function { .. }
            | ResolvedType::Ref(_)
            | ResolvedType::MutRef(_)
            | ResolvedType::Shared(_) => true,
            ResolvedType::Newtype { base_type, .. } => {
                let base = self.type_table.borrow().get(*base_type).clone();
                self.is_ref_identity(&base)
            }
            ResolvedType::Resource { .. } => unreachable!("a resource is answered above"),
            ResolvedType::Enum { .. }
            | ResolvedType::Flags { .. }
            | ResolvedType::Unit
            | ResolvedType::Never
            | ResolvedType::Unknown
            | ResolvedType::Error
            | ResolvedType::TypeParam { .. }
            | ResolvedType::AssocParam { .. }
            | ResolvedType::TypePack { .. }
            | ResolvedType::PackElement { .. }
            | ResolvedType::InferVar(_)
            | ResolvedType::PackVar { .. }
            | ResolvedType::AssocTypeProjection { .. } => false,
        }
    }

    /// The `RefMut` marker's eligibility: a `Ref` type whose value is mutated in
    /// place rather than replaced on assign (WEP 2026-01-20). A copyable
    /// `variant`, `fn`, a `&` and a cell are `Ref` but replaced on assign (WEP
    /// 2026-06-13), so a `&mut` cannot write through them. An affine value is
    /// never copied, so an `affine variant` and a `&mut` qualify, as every
    /// other `Ref` type does. A `Newtype` follows its base.
    pub(super) fn is_ref_mut_identity(&self, resolved: &ResolvedType) -> bool {
        match resolved {
            ResolvedType::Variant { def, .. } => self.type_table.borrow().is_affine_decl(*def),
            ResolvedType::MutRef(_) => true,
            ResolvedType::Function { .. } | ResolvedType::Ref(_) | ResolvedType::Shared(_) => false,
            ResolvedType::Newtype { base_type, .. } => {
                let base = self.type_table.borrow().get(*base_type).clone();
                self.is_ref_mut_identity(&base)
            }
            _ => self.is_ref_identity(resolved),
        }
    }

    /// Whether a reference is denied `trait_`'s bound, which it otherwise
    /// inherits from its pointee by auto-deref at the call. `==` on a reference
    /// is identity, so `&T` is no `Ord`; and see below for the other rules.
    pub(super) fn ref_denies_bound(&self, on_bound: Option<OnBoundTrait>, trait_: DefId) -> bool {
        if on_bound == Some(OnBoundTrait::Ord) {
            return true;
        }
        trait_sig_of_with(trait_, &self.trait_env, &self.signatures).is_some_and(|sig| {
            sig.methods.values().any(|m| match m.sig.self_kind {
                // A receiverless method has no receiver to deref, so `&T`
                // inherits it by forwarding — which works only where `Self`
                // is absent from the signature: `kind() -> String` forwards,
                // `-> Option<Self>` cannot.
                SelfKind::None => self.method_names_self(trait_, &m.sig, Projections::Counted),
                // A by-value `self` is the value itself, which a deref would
                // read out of the reference: a copy the caller of a `&mut`
                // did not ask for, or a second owner of an affine pointee.
                SelfKind::Value => true,
                // The referent's method takes and gives the referent where the
                // signature says `Self`, which the bound reads as the
                // reference: `-> Routing<Self>` hands back a `Routing<T>`
                // where a `Routing<&T>` is owed. A projection off `Self` is
                // the answering impl's, so it reads through.
                SelfKind::Ref | SelfKind::MutRef => {
                    self.method_names_self(trait_, &m.sig, Projections::Exempt)
                }
            })
        })
    }

    /// Whether a method's signature names `Self` past its receiver, a
    /// projection off it counted as `projections` says — in a parameter, the
    /// return type, or a bound on one of its own type parameters. Slot 0 of a
    /// trait's frame is `Self`.
    fn method_names_self(
        &self,
        trait_: DefId,
        sig: &sig::MethodSig,
        projections: Projections,
    ) -> bool {
        let table = self.type_table.borrow();
        let mentions = match projections {
            Projections::Counted => TypeTable::mentions_param,
            Projections::Exempt => TypeTable::mentions_param_unprojected,
        };
        let in_types = sig
            .value_param_types()
            .iter()
            .chain(sig.decl.return_type.iter())
            .any(|t| mentions(&table, *t, TypeParamId::trait_self(trait_)));
        in_types
            || sig
                .own_params
                .iter()
                .any(|p| p.bounds.iter().any(|b| b.names_self(projections)))
    }

    /// Whether an impl block makes `type_key` implement `decl`. `subject` is
    /// the receiver's own `TypeId` where the caller holds one: a blanket
    /// pinning an assoc type to its receiver is decidable only against that.
    pub(super) fn find_trait_impl_for_subject(
        &self,
        ctx: &Scope,
        scope: &TypeLookup,
        subject: Option<TypeId>,
        type_key: &Receiver,
        trait_: DefId,
        peel: NewtypePeel,
        wanted: &[FqTypeName],
    ) -> bool {
        self.find_trait_impl_for_type_with_args(
            ctx, scope, subject, type_key, trait_, None, peel, wanted,
        )
    }

    pub(super) fn has_real_trait_impl_for_type(
        &self,
        ctx: &Scope,
        scope: &TypeLookup,
        type_id: TypeId,
        trait_: DefId,
    ) -> bool {
        let receiver = {
            let table = self.type_table.borrow();
            if written_impl_reaches_by(&self.trait_env, trait_, type_id, &table, |block| {
                self.impl_reaches_instance(ctx, block, type_id)
            }) {
                return true;
            }
            table.impl_receiver_key(type_id)
        };
        self.blanket_trait_impl_applies(
            ctx,
            scope,
            Some(type_id),
            &receiver,
            trait_,
            NewtypePeel::Follow,
        )
    }

    /// Which comparison trait `type_id` writes without the other, by
    /// [`SolverBridge::comparison_written_alone`].
    pub(super) fn comparison_written_alone(&self, type_id: TypeId) -> Option<OnBoundTrait> {
        let (written, _) = self
            .solver()
            .comparison_written_alone(&self.type_table.borrow(), type_id)?;
        OnBoundTrait::of_compiler_item(written)
    }

    /// The link of `type_id`'s newtype chain, itself included, that leaves it
    /// no `Ord`: the first writing `eq` alone, below every link writing an
    /// `Ord`. No member derives an `Ord` then, and no base lends one
    /// (spec-traits.md §Derivation Policy). A primitive's `Ord` is
    /// the compiler's, so one writing `eq` (`v128`) still has it.
    pub(super) fn ord_withheld_by(&self, type_id: TypeId) -> Option<TypeId> {
        let ord = self.compiler_trait_def(CompilerItem::Ord)?;
        let tt = self.type_table.borrow();
        let solver = self.solver();
        let mut link = type_id;
        loop {
            if matches!(tt.get(link), ResolvedType::Primitive(_)) {
                return None;
            }
            if let Some((CompilerItem::Eq, _)) = solver.comparison_written_alone(&tt, link) {
                return Some(link);
            }
            if written_impl_reaches(&self.trait_env, ord, link, &tt) {
                return None;
            }
            link = tt.get_newtype_base(link)?;
        }
    }

    /// Why `type_id` has no `Ord`, where a written `eq` is the cause.
    pub(super) fn ord_withheld_note(&self, type_id: TypeId) -> Option<String> {
        let link = self.ord_withheld_by(type_id)?;
        Some(format!(
            "`{}` writes `eq`, so no `Ord` is derived for it; write `cmp` beside it",
            self.type_id_to_string(link)
        ))
    }

    /// The link of `type_id`'s newtype chain, itself included, that leaves it
    /// no `Hash`, with the comparison it writes: the first writing `eq` or
    /// `cmp`, below every link writing `Hash`. That comparison may equate
    /// values whose members differ, which a derived `hash` would tell apart. A
    /// primitive's `Hash` is written or absent, never withheld.
    fn hash_withheld_by(&self, type_id: TypeId) -> Option<(TypeId, CompilerItem)> {
        let hash = self.compiler_trait_def(CompilerItem::Hash)?;
        let tt = self.type_table.borrow();
        let solver = self.solver();
        let mut link = type_id;
        loop {
            if matches!(tt.get(link), ResolvedType::Primitive(_))
                || written_impl_reaches(&self.trait_env, hash, link, &tt)
            {
                return None;
            }
            if let Some(written) = solver.hash_withheld_by(&tt, link) {
                return Some((link, written));
            }
            link = tt.get_newtype_base(link)?;
        }
    }

    /// Why `type_id` has no `tr`, where a written comparison withholds it.
    pub(super) fn comparison_withheld_note(
        &self,
        tr: OnBoundTrait,
        type_id: TypeId,
    ) -> Option<String> {
        match tr {
            OnBoundTrait::Ord => self.ord_withheld_note(type_id),
            OnBoundTrait::Hash => self.hash_withheld_note(type_id),
            OnBoundTrait::Eq
            | OnBoundTrait::Serialize
            | OnBoundTrait::Deserialize
            | OnBoundTrait::Default
            | OnBoundTrait::Reflect
            | OnBoundTrait::ReflectStruct
            | OnBoundTrait::ReflectVariant
            | OnBoundTrait::ReflectEnum
            | OnBoundTrait::ReflectFlags
            | OnBoundTrait::ReflectNewtype
            | OnBoundTrait::ReflectTemplate
            | OnBoundTrait::Ref
            | OnBoundTrait::RefMut
            | OnBoundTrait::Inspect => None,
        }
    }

    /// Why `type_id` has no `Hash`, where a written comparison is the cause.
    fn hash_withheld_note(&self, type_id: TypeId) -> Option<String> {
        let (link, written) = self.hash_withheld_by(type_id)?;
        let method = self
            .type_table
            .borrow()
            .compiler_items()
            .trait_method_name(written)
            .to_string();
        Some(format!(
            "`{}` writes `{method}`, so no `Hash` is derived for it; write `hash` beside it",
            self.type_id_to_string(link),
        ))
    }

    /// Whether a bound writing `wanted` selects the header — see
    /// [`super::trait_env::trait_args_answer`] — at the receiver whose
    /// arguments are `type_args`: an impl parameter the target places stands
    /// for the receiver's argument there, not for any type. One whose argument
    /// inference has yet to settle stays open.
    fn header_answers_bound_args(
        &self,
        ctx: &Scope,
        block: DefId,
        header: &ImplHeader,
        wanted: &[FqTypeName],
        type_args: Option<&[TypeId]>,
    ) -> bool {
        let Some(decl) = header.trait_def() else {
            return true;
        };
        let Some(decl_header) = self.trait_env.decl_header_of(&decl) else {
            return true;
        };
        // Most headers write no argument an impl parameter stands in.
        let written = header.trait_arg_ids();
        let target = Some(&header.target_id);
        let Some(type_args) = type_args.filter(|_| written.iter().any(FqTypeName::mentions_binder))
        else {
            return trait_args_answer(written, wanted, &decl_header.defaults, target);
        };
        let slots = ImplParamSlots::of(&header.ty, &header.type_params);
        // Matched against the target at any depth: `T` in
        // `impl<T> Mark<T> for W<List<T>>` is the receiver's `List` element.
        let placed = self.impl_slots(ctx, block, type_args);
        let at_receiver: Vec<FqTypeName> = {
            let table = self.type_table.borrow();
            // A pack's slot is where its spread stands in the target, not one
            // receiver argument, so it stays open.
            let settled: IndexMap<FqTypeName, FqTypeName> = header
                .type_params
                .iter()
                .filter(|param| !param.is_pack)
                .filter_map(|param| {
                    let index = slots.of_name(&param.name)?;
                    let &arg = placed.get(&TypeParamId {
                        owner: block,
                        index,
                    })?;
                    let binder =
                        ParamRef::declared(param, &self.resolutions).binder(&self.resolutions);
                    (!table.awaits_inference(arg)).then(|| (binder, table.fq_type_name(arg)))
                })
                .collect();
            // All at once: a receiver argument spelled like another impl
            // parameter is not that parameter.
            written
                .iter()
                .map(|written| written.rewrite(&|node| settled.get(node).cloned()))
                .collect()
        };
        trait_args_answer(&at_receiver, wanted, &decl_header.defaults, target)
    }

    /// Check if there's a trait impl for a type, with optional type args for bounds checking.
    /// For `impl<T: Eq> Eq for List<T>`, when checking `List<Foo>`, passes `[Foo]` as `type_args`.
    pub(super) fn find_trait_impl_for_type_with_args(
        &self,
        ctx: &Scope,
        scope: &TypeLookup,
        subject: Option<TypeId>,
        type_key: &Receiver,
        trait_: DefId,
        type_args: Option<&[TypeId]>,
        peel: NewtypePeel,
        wanted: &[FqTypeName],
    ) -> bool {
        let trait_env = self.trait_env.clone();
        // A `&X` block answers only for the reference to `X`.
        let subject_ref = subject.and_then(|id| {
            let fq = self.type_table.borrow().fq_type_name(id);
            let (kind, _) = fq.split_reference()?;
            Some(Receiver::of_ref_impl(kind, &fq))
        });
        {
            for entry in trait_env.entries_by_receiver_vec(type_key) {
                let header = &trait_env.impl_headers[&entry];
                if let Some(referent) = header.ref_receiver()
                    && subject_ref
                        .as_ref()
                        .is_some_and(|subject| *subject != referent)
                {
                    continue;
                }
                // Both sides are declarations: the query's comes from the
                // reference site that asked (a bound, a `T::method()` prefix),
                // the header's from the site it writes, and each was resolved by
                // the module that wrote it. Comparing spellings instead is what
                // made an aliased bound unsatisfiable and a same-named foreign
                // trait satisfied (#1785).
                if header.trait_def() == Some(trait_)
                    && self.header_answers_bound_args(ctx, entry, header, wanted, type_args)
                    && self.impl_reaches(ctx, entry, type_args)
                    && self.check_impl_block_bounds(
                        ctx,
                        entry,
                        subject,
                        type_args,
                        Unsettled::Fails,
                    )
                {
                    return true;
                }
            }
        }

        // The current module's trait impls are already covered by
        // `impl_index` above (the index is built from every loaded module,
        // including this one), so no separate current-module scan is needed.

        self.blanket_trait_impl_applies(ctx, scope, subject, type_key, trait_, peel)
    }

    /// Whether a primitive receiver key meets `bound` by what the compiler
    /// supplies. An impl-index lookup finds `impl Ord for i32` but not the
    /// compiler-supplied `Add`, so a blanket bounded by one needs this.
    fn primitive_satisfies_builtin_trait(&self, type_key: &Receiver, bound: &BlanketBound) -> bool {
        let Receiver::Type(fq) = type_key else {
            return false;
        };
        let TypeHead::Builtin(name) = fq.head() else {
            return false;
        };
        if !PrimitiveType::is_primitive_name(name) {
            return false;
        }
        let Some(trait_) = bound.decl() else {
            return false;
        };
        matches!(
            self.on_bound_of(trait_),
            Some(OnBoundTrait::Eq | OnBoundTrait::Ord)
        ) || self
            .compiler_item_of_trait(trait_)
            .is_some_and(|op| primitive_has_operator(name, op))
    }

    /// Which compiler item `trait_` is, or `None` for a trait the compiler does
    /// not know.
    pub(super) fn compiler_item_of_trait(&self, trait_: DefId) -> Option<CompilerItem> {
        let decl = self.resolutions.defs().ast_id(trait_);
        self.type_table
            .borrow()
            .compiler_items()
            .trait_item_of_decl(decl)
    }

    /// Whether one of a blanket's receiver bounds holds at the level `peel`
    /// names. `Follow` also asks the subject query, the one entry a
    /// structurally derived `Eq` / `Ord` has; `Here` asks only the guarded one,
    /// since an unguarded index lookup cannot stop a cycle among bounds.
    fn blanket_bound_holds(
        &self,
        ctx: &Scope,
        scope: &TypeLookup,
        subject: Option<TypeId>,
        type_key: &Receiver,
        bound_trait: &FqTraitName,
        peel: NewtypePeel,
    ) -> bool {
        match (peel, subject) {
            (NewtypePeel::Here, Some(id)) => {
                self.type_implements_trait_here(ctx, scope, id, bound_trait)
            }
            // The general question already searches the impls, under the guard.
            (NewtypePeel::Follow, Some(id)) => self.type_implements_trait(ctx, id, bound_trait),
            (_, None) => bound_trait.canonical().is_some_and(|decl| {
                self.find_trait_impl_for_subject(
                    ctx,
                    scope,
                    subject,
                    type_key,
                    decl,
                    peel,
                    bound_trait.args(),
                )
            }),
        }
    }

    fn blanket_trait_impl_applies(
        &self,
        ctx: &Scope,
        scope: &TypeLookup,
        subject: Option<TypeId>,
        type_key: &Receiver,
        trait_: DefId,
        peel: NewtypePeel,
    ) -> bool {
        // A structural obligation is derivation's to answer, so a
        // `Reflect*`-bounded blanket does not get to answer it: its bound holds
        // for every type of that kind, while the bound that decides eligibility
        // is the pack's (`..F: Serialize`), which this index does not carry.
        // Letting it answer would admit a type whose own members refuse the
        // trait being asked for, and lose the reason chain that says which one.
        // Only that shape is skipped — a user-written blanket over the same
        // trait still answers for itself.
        let structural = self
            .on_bound_of(trait_)
            .is_some_and(OnBoundTrait::is_field_recursive);
        let trait_env = self.trait_env.clone();
        for blanket in trait_env
            .blanket_impls
            .get(&trait_)
            .into_iter()
            .flatten()
            // A value blanket mints no instance for a reference, so it does not
            // answer one. This is what left `&i32: Sum` holding with nothing to
            // dispatch to.
            .filter(|b| {
                b.receiver == BlanketReceiver::Value && !matches!(type_key, Receiver::Ref(_))
            })
            .filter(|b| !(structural && self.is_reflect_bounded(b)))
        {
            let bounds_satisfied = blanket.bounds.iter().all(|bound| {
                self.synthesized_reflect_bound_holds(scope, type_key, bound)
                    || self.primitive_satisfies_builtin_trait(type_key, bound)
                    || bound.trait_.as_ref().is_some_and(|bound_trait| {
                        self.blanket_bound_holds(ctx, scope, subject, type_key, bound_trait, peel)
                    })
            });
            if bounds_satisfied && self.blanket_assoc_constraints_hold(subject, &blanket.bounds) {
                return true;
            }
        }

        false
    }

    /// Whether `subject` satisfies the associated-type constraints a blanket's
    /// bounds pin to its receiver param (`impl<T: Mul<Output = T>> Product for
    /// T`). Compared as `TypeId`s, so a generic argument counts.
    pub(super) fn blanket_assoc_constraints_hold(
        &self,
        subject: Option<TypeId>,
        bounds: &[BlanketBound],
    ) -> bool {
        bounds.iter().all(|bound| {
            if bound.pinned_to_receiver.is_empty() {
                return true;
            }
            let (Some(subject), Some(trait_)) = (subject, bound.decl()) else {
                return false;
            };
            bound.pinned_to_receiver.iter().all(|assoc| {
                self.type_table
                    .borrow_mut()
                    .answer_projection(subject, &trait_, None, assoc, &[])
                    .is_none_or(|actual| actual == subject)
            })
        })
    }

    /// Whether `blanket`'s receiver bound is a reflection trait — the shape the
    /// stdlib derives structural traits through.
    fn is_reflect_bounded(&self, blanket: &BlanketImpl) -> bool {
        blanket.bounds.iter().any(|bound| {
            bound
                .decl()
                .and_then(|trait_| self.on_bound_of(trait_))
                .is_some_and(OnBoundTrait::is_reflect)
        })
    }

    /// The module declaring `def`, when `def` is a newtype. The kind with no
    /// members carries no member info to read a module off, so the declaration
    /// answers directly.
    fn newtype_declaring_module(&self, scope: &TypeLookup, def: DefId) -> Option<ModuleSource> {
        // A generic declaration is a newtype too, and it is recorded in its own
        // table: each instantiation resolves the base afresh, so there is no
        // single type to key it by.
        if scope.newtype_of(def).is_none() && scope.generic_newtype_of(def).is_none() {
            return None;
        }
        Some(self.type_table.borrow().defs().module(def).clone())
    }

    /// Whether `bound` is a synthesized reflection trait the subject is eligible
    /// for by kind. A hit records the bound-driven synth request.
    fn synthesized_reflect_bound_holds(
        &self,
        scope: &TypeLookup,
        subject: &Receiver,
        bound: &BlanketBound,
    ) -> bool {
        let Some(on_bound) = bound.decl().and_then(|trait_| self.on_bound_of(trait_)) else {
            return false;
        };
        let Some(def) = subject.def() else {
            return false;
        };
        let subject = match on_bound {
            // The root asks for a name, not for a shape, so whichever kind
            // answers answers for it.
            OnBoundTrait::Reflect => [
                OnBoundTrait::ReflectStruct,
                OnBoundTrait::ReflectVariant,
                OnBoundTrait::ReflectEnum,
                OnBoundTrait::ReflectFlags,
            ]
            .into_iter()
            .find_map(|kind| declaring_module_of_kind(scope, def, kind))
            .or_else(|| self.newtype_declaring_module(scope, def)),
            OnBoundTrait::ReflectStruct
            | OnBoundTrait::ReflectVariant
            | OnBoundTrait::ReflectEnum
            | OnBoundTrait::ReflectFlags => declaring_module_of_kind(scope, def, on_bound),
            OnBoundTrait::ReflectNewtype => self.newtype_declaring_module(scope, def),
            // A template shape names no declaration; its request is recorded
            // at the site that mints it.
            OnBoundTrait::ReflectTemplate => None,
            OnBoundTrait::Eq
            | OnBoundTrait::Ord
            | OnBoundTrait::Hash
            | OnBoundTrait::Serialize
            | OnBoundTrait::Deserialize
            | OnBoundTrait::Default
            | OnBoundTrait::Ref
            | OnBoundTrait::RefMut
            | OnBoundTrait::Inspect => None,
        };
        let Some(module_source) = subject else {
            return false;
        };
        let Some(key) = self.compiler_trait_def(on_bound.compiler_item()) else {
            return false;
        };
        let head = {
            let tt = self.type_table.borrow();
            FqTypeName::declared(tt.defs(), def).head().clone()
        };
        self.type_table
            .borrow_mut()
            .record_bound_driven_synth_request(&head, &module_source, &key);
        true
    }
}

/// The module declaring `def`, when `def` is the kind `on_bound` names.
/// `None` for any other kind, and for a bound that is not a reflection kind.
fn declaring_module_of_kind(
    scope: &TypeLookup,
    def: DefId,
    on_bound: OnBoundTrait,
) -> Option<ModuleSource> {
    match on_bound {
        OnBoundTrait::ReflectStruct => scope.struct_fields_of(def).map(|i| i.module_source.clone()),
        OnBoundTrait::ReflectVariant => {
            scope.variant_cases_of(def).map(|i| i.module_source.clone())
        }
        OnBoundTrait::ReflectEnum => scope.enum_cases_of(def).map(|i| i.module_source.clone()),
        OnBoundTrait::ReflectFlags => scope.flags_members_of(def).map(|i| i.module_source.clone()),
        OnBoundTrait::Reflect
        | OnBoundTrait::ReflectNewtype
        | OnBoundTrait::ReflectTemplate
        | OnBoundTrait::Eq
        | OnBoundTrait::Ord
        | OnBoundTrait::Hash
        | OnBoundTrait::Serialize
        | OnBoundTrait::Deserialize
        | OnBoundTrait::Default
        | OnBoundTrait::Ref
        | OnBoundTrait::RefMut
        | OnBoundTrait::Inspect => None,
    }
}

/// An associated type paired with the trait that *declares* it: a subtrait's
/// default body may name a supertrait's, and keying the projection to the
/// dispatched-through trait made `<T as Base>::Elem` and `Derived`'s two types.
type DeclaredAssocType = (DefId, ast::AssociatedTypeDecl);

impl<H: CompilerHost> Elaborator<'_, H> {
    /// The trait, interface or resource `bound` names.
    pub(super) fn trait_decl_of(&self, bound: &ast::TraitBound) -> Option<DefId> {
        let resolutions = &self.tysys.resolutions;
        resolutions
            .bound_decl(bound)
            .filter(|def| resolutions.defs().kind(*def).is_trait_like())
    }

    /// The recorded signature of `method_name` on the trait `trait_name` names
    /// in this frame, with the associated-type declarations its body may name —
    /// the trait's own and every supertrait's, since `Self::Elem` in a
    /// `Derived` default body is `Base`'s.
    ///
    /// The header answers whether the method exists, the digest what it says.
    /// A method the header lists but the digest lacks is a decl-pass bug, so it
    /// panics rather than reading as "no such method".
    pub(super) fn trait_method_of(
        &self,
        key: &DefId,
        method_name: &str,
    ) -> Option<(sig::MethodSig, Vec<DeclaredAssocType>)> {
        let header = self.tysys.trait_env.decl_header_of(key)?;
        if !header.methods.iter().any(|m| m.name == method_name) {
            return None;
        }
        let mut assoc_types: Vec<DeclaredAssocType> = header
            .assoc_types
            .iter()
            .map(|decl| (*key, decl.clone()))
            .collect();
        let inherited: Vec<DeclaredAssocType> = self
            .tysys
            .trait_env
            .supertrait_decls(key)
            .filter_map(|decl| Some((decl, self.tysys.trait_env.decl_header_of(&decl)?)))
            .flat_map(|(decl, super_header)| {
                super_header
                    .assoc_types
                    .iter()
                    .map(move |a| (decl, a.clone()))
                    .collect::<Vec<_>>()
            })
            .collect();
        for entry in inherited {
            if !assoc_types.iter().any(|(_, own)| own.name == entry.1.name) {
                assoc_types.push(entry);
            }
        }
        let sig = self
            .tysys
            .trait_sig_of(key)
            .and_then(|sig| sig.method(method_name))
            .expect("the decl pass records every trait method's signature")
            .sig
            .clone();
        Some((sig, assoc_types))
    }

    /// What `Self::X` means for a receiver reached through a trait bound, for
    /// each associated type `X` the trait declares.
    ///
    /// The declaration cannot say: `I: IntoIterator<Item = u8>` is written at
    /// the caller. Every name gets an answer, because the projection over the
    /// receiver carries the caller's bindings and instantiating the recorded
    /// one would not. A generic associated type's answer is its family, over
    /// its own parameters, which each projection's arguments then fill.
    ///
    /// The trait `bound` names is reached at the arguments `slots` give it, so
    /// of two bounds on it (`Holder<i32> + Holder<String>`) the one answering
    /// is the one read.
    fn trait_assoc_answers(
        &mut self,
        assoc_types: &[DeclaredAssocType],
        self_type_id: TypeId,
        candidate: &BoundCandidate,
    ) -> Vec<ProjectionAnswer> {
        let bound_args = self.candidate_trait_args(candidate, self_type_id);
        let mut answers = Vec::with_capacity(assoc_types.len());
        for (declaring, decl) in assoc_types {
            let at_bound = *declaring == candidate.decl;
            let trait_args = if at_bound {
                bound_args.clone()
            } else {
                self.trait_args_for(self_type_id, *declaring)
            };
            // Reached at the bound's own arguments, only what that bound binds
            // answers: another bound on the trait is another instantiation.
            let known = match (at_bound, trait_args.as_deref()) {
                (true, Some(args)) => self
                    .frame_projection_of_trait(self_type_id, *declaring, Some(args), &decl.name)
                    .or_else(|| self.carried_binding(self_type_id, &decl.name)),
                _ => self.frame_projection(BoundsOf::Type(self_type_id), &decl.name),
            };
            let answer = known.unwrap_or_else(|| {
                let open = self.family_params(*declaring, &decl.name);
                let site = FamilySite {
                    base: self_type_id,
                    trait_args,
                };
                self.make_projection_at(site, *declaring, &decl.name, &open)
            });
            answers.push(ProjectionAnswer::at_any(
                *declaring,
                decl.name.clone(),
                answer,
            ));
        }
        answers
    }

    /// The space `elaborated`'s written types are read in: empty for a bound the
    /// frame wrote itself, and for an inherited one the chain from what `bounds`
    /// writes down to the trait that declared it, `Self` being `subject`.
    fn bound_space(
        &mut self,
        bounds: &[ScopedBound],
        elaborated: &ElaboratedBound,
        subject: TypeId,
    ) -> ParamSpace {
        let own = elaborated.space.clone();
        let Some((root, via)) = elaborated.inherited.clone() else {
            return own;
        };
        let root_args = self.with_type_params_bound(&own, |e| e.trait_args_of_bound(bounds, root));
        self.inherited_space(root, &root_args, &via, subject)
    }

    /// [`Self::bound_slots`] read in the space the candidate's bound was written in.
    fn bound_slots_in_space(
        &mut self,
        candidate: &BoundCandidate,
        self_type_id: TypeId,
    ) -> TypeArgMap {
        let BoundCandidate {
            bound,
            space,
            decl,
            written_self,
        } = candidate;
        let (bound, decl, written_self) = (bound.clone(), *decl, *written_self);
        self.with_type_params_bound(space, |e| {
            e.bound_slots(&bound, decl, self_type_id, written_self)
        })
    }

    /// The arguments `candidate` reaches its trait at on `self_type_id`.
    fn candidate_trait_args(
        &mut self,
        candidate: &BoundCandidate,
        self_type_id: TypeId,
    ) -> Option<Vec<TypeId>> {
        let read_as = ScopedBound::new(
            candidate.bound.clone(),
            candidate.written_self.at(self_type_id),
        );
        self.bound_trait_args(self_type_id, &read_as, &candidate.space, candidate.decl)
    }

    /// The candidates reaching their trait at `wanted`, the arguments a
    /// qualifier spells (`Base::<i64>::load`): another bound on the trait is
    /// another instantiation, whatever else would select it.
    fn reaching_at(
        &mut self,
        candidates: Vec<BoundCandidate>,
        self_type_id: TypeId,
        wanted: &[TypeId],
    ) -> Vec<BoundCandidate> {
        let mut reaching = Vec::with_capacity(candidates.len());
        for candidate in candidates {
            // `Base<<T as Mid>::Item>` reaches `Base<i32>` where the frame
            // binds `Mid<Item = i32>`.
            let at = self
                .candidate_trait_args(&candidate, self_type_id)
                .map(|mut at| {
                    self.answer_frame_projections_in(&mut at);
                    at
                });
            let wanted = self.trait_args_at(candidate.decl, self_type_id, wanted);
            if at.is_some() && at == wanted {
                reaching.push(candidate);
            }
        }
        reaching
    }

    /// One bound per trait declaration. Several bounds on one trait are one
    /// method at several instantiations, which the call's arguments choose.
    fn one_bound_per_trait(
        &mut self,
        candidates: Vec<BoundCandidate>,
        method_name: &str,
        self_type_id: TypeId,
        args: ArgSource<'_, '_>,
        span: Span,
    ) -> Vec<BoundCandidate> {
        let mut groups: Vec<Vec<BoundCandidate>> = Vec::new();
        for candidate in candidates {
            match groups
                .iter_mut()
                .find(|group| group[0].decl == candidate.decl)
            {
                Some(group) => group.push(candidate),
                None => groups.push(vec![candidate]),
            }
        }
        let mut args = args;
        groups
            .into_iter()
            .map(|group| {
                self.select_instantiation(group, method_name, self_type_id, args.reborrow(), span)
            })
            .collect()
    }

    /// The instantiation of one trait that the call's arguments admit. The
    /// written bounds are an overload set, unique-or-error as impls are; a
    /// bare one beside them names only the declared default, and loses to
    /// them where nothing selects.
    fn select_instantiation(
        &mut self,
        group: Vec<BoundCandidate>,
        method_name: &str,
        self_type_id: TypeId,
        args: ArgSource<'_, '_>,
        span: Span,
    ) -> BoundCandidate {
        let group = self.distinct_instantiations(group, self_type_id);
        let written: Vec<usize> = (0..group.len())
            .filter(|&i| !group[i].bound.type_args.is_empty())
            .collect();
        let mut args = args;
        let expected = args.expected();
        if written.len() > 1
            || (group.len() > 1 && !written.is_empty() && (!args.is_empty() || expected.is_some()))
        {
            // Classification costs something, so it waits for an overload set,
            // as `select_trait_match` makes it wait (WEP 2026-07-31).
            let classes: Vec<ArgClass> = (0..args.len()).map(|i| args.class(self, i)).collect();
            let sigs: Vec<Option<InstantiatedSig>> = group
                .iter()
                .map(|c| self.bound_sig(c, method_name, self_type_id))
                .collect();
            let mut admitted: Vec<usize> = (0..group.len())
                .filter(|&i| {
                    sigs[i].as_ref().is_some_and(|sig| {
                        classes.len() <= sig.param_types.len()
                            && classes
                                .iter()
                                .zip(sig.param_types.iter())
                                .all(|(class, &param)| self.class_admits(param, class))
                    })
                })
                .collect();
            if let Some(expected) = expected {
                self.narrow_to_expected_return(&mut admitted, expected, |&i| {
                    sigs[i]
                        .as_ref()
                        .expect("an admitted candidate has a signature")
                        .return_type
                });
            }
            self.narrow_by_function_rows(&mut admitted, &classes, |&i, position| {
                sigs[i]
                    .as_ref()
                    .and_then(|sig| sig.param_types.get(position).copied())
            });
            // One exact answer decides on its own. A parameter that is the
            // caller’s own type parameter is a bare slot to `class_admits`,
            // which admits every argument, so without this tier an exactly
            // matching instantiation never wins over a slot-shaped sibling.
            let exact: Vec<usize> = {
                let tt = self.tysys.type_table.borrow();
                admitted
                    .iter()
                    .copied()
                    .filter(|&i| {
                        sigs[i].as_ref().is_some_and(|sig| {
                            !classes.is_empty()
                                && classes.len() == sig.param_types.len()
                                && classes.iter().zip(sig.param_types.iter()).all(
                                    |(class, &param)| {
                                        matches!(class, &ArgClass::Exact(arg) if param_takes(&tt, param, arg))
                                    },
                                )
                        })
                    })
                    .collect()
            };
            if let [winner] = exact.as_slice() {
                let mut group = group;
                return group.swap_remove(*winner);
            }
            if let [winner] = admitted.as_slice() {
                let mut group = group;
                return group.swap_remove(*winner);
            }
            admitted.retain(|i| written.contains(i));
            if let [winner] = admitted.as_slice() {
                let mut group = group;
                return group.swap_remove(*winner);
            }
            if let [first, _, ..] = admitted.as_slice() {
                let first = *first;
                self.report_bounds_tied_at_call(
                    &group,
                    &admitted,
                    self_type_id,
                    method_name,
                    &classes,
                    span,
                );
                let mut group = group;
                return group.swap_remove(first);
            }
        }
        let first_written = written.first().copied().unwrap_or(0);
        let mut group = group;
        group.swap_remove(first_written)
    }

    /// `group` with each instantiation once: two bounds asking for one
    /// argument list, as a bound and a supertrait's can, are one candidate.
    fn distinct_instantiations(
        &mut self,
        group: Vec<BoundCandidate>,
        self_type_id: TypeId,
    ) -> Vec<BoundCandidate> {
        if group.len() < 2 {
            return group;
        }
        // A written bound outranks a bare one, so the one kept of a pair is
        // the written one wherever either stands.
        let mut seen: Vec<(Vec<TypeId>, usize)> = Vec::with_capacity(group.len());
        let mut distinct: Vec<BoundCandidate> = Vec::with_capacity(group.len());
        for candidate in group {
            if let Some(at) = self.candidate_trait_args(&candidate, self_type_id) {
                if let Some(&(_, kept)) = seen.iter().find(|(args, _)| *args == at) {
                    if distinct[kept].bound.type_args.is_empty() {
                        distinct[kept] = candidate;
                    }
                    continue;
                }
                seen.push((at, distinct.len()));
            }
            distinct.push(candidate);
        }
        distinct
    }

    /// Two written bounds the call's arguments both admit: reported as two
    /// impls tied on the arguments are.
    fn report_bounds_tied_at_call(
        &mut self,
        group: &[BoundCandidate],
        admitted: &[usize],
        self_type_id: TypeId,
        method_name: &str,
        classes: &[ArgClass],
        span: Span,
    ) {
        let traits: Vec<String> = admitted
            .iter()
            .filter_map(|&i| {
                let candidate = &group[i];
                let args = self.candidate_trait_args(candidate, self_type_id)?;
                let tt = self.tysys.type_table.borrow();
                let args: Vec<String> = args.iter().map(|&arg| tt.name(arg)).collect();
                Some(format!(
                    "{}<{}>",
                    candidate.bound.written_name(),
                    args.join(", ")
                ))
            })
            .collect();
        if traits.len() < admitted.len() {
            assert!(
                self.logger.has_errors(),
                "a bound whose argument names no type is reported where it is written"
            );
            return;
        }
        let _ = self.emit(TypeError::AmbiguousTraitArguments {
            method: method_name.to_string(),
            traits,
            arguments: self.tysys.describe_arg_classes(classes),
            form: OverloadedCallForm::Receiver,
            span,
        });
    }

    /// What `method_name` takes and returns under `candidate`, its value
    /// parameters only, for selection.
    fn bound_sig(
        &mut self,
        candidate: &BoundCandidate,
        method_name: &str,
        self_type_id: TypeId,
    ) -> Option<InstantiatedSig> {
        let decl = candidate.decl;
        let (sig, trait_assoc_types) = self.trait_method_of(&decl, method_name)?;
        let slots = self.bound_slots_in_space(candidate, self_type_id);
        let answers = self.trait_assoc_answers(&trait_assoc_types, self_type_id, candidate);
        let mut instantiated = sig.decl.instantiate_slots_with(
            &self.tysys.type_table,
            &slots,
            &SlotProjections::from_iter([(TypeParamId::trait_self(decl), answers)]),
        );
        let first_value_param = sig.first_value_param().min(instantiated.param_types.len());
        instantiated.param_types.drain(..first_value_param);
        Some(instantiated)
    }

    /// Find a method in the trait declarations the bound names give, read in
    /// elaborated form: `T: Ord` searches `Ord` and its supertraits. `call` is
    /// the node [`Scope::abstract_selections`] records the selection under,
    /// and `through_ref` whether its receiver was a reference to `self_type_id`.
    pub(super) fn find_method_in_trait_bounds(
        &mut self,
        call: Option<AstId>,
        through_ref: bool,
        bounds: &[ScopedBound],
        method_name: &str,
        self_type_id: TypeId,
        span: Span,
        required_trait: Option<&RequiredTrait>,
        args: ArgSource<'_, '_>,
    ) -> Option<(FqTraitName, MethodInfo)> {
        let elaborated = self.elaborate_bounds(bounds);
        let keyed: Vec<(ElaboratedBound, DefId)> = elaborated
            .iter()
            .filter_map(|b| self.trait_decl_of(&b.bound).map(|key| (b.clone(), key)))
            .collect();
        // Every bound is scanned so an ambiguity is reported. A qualified call
        // filters after elaboration, so `Base::tag(x)` reaches `T: Derived`'s `Base`.
        let kept: Vec<(ElaboratedBound, DefId)> = keyed
            .into_iter()
            .filter(|(_, key)| {
                required_trait.is_none_or(|w| match w.decl {
                    // A binder or an unreached name declares no trait, so it
                    // competes with none — which is what the fabricated key
                    // amounted to.
                    Resolution::Def(def) => def == *key,
                    _ => false,
                }) && self
                    .tysys
                    .trait_method_header_of(key, method_name)
                    .is_some()
            })
            .collect();
        // The space each bound's written types are read in, settled once here:
        // every reader below resolves in it rather than re-spelling.
        let mut candidates = Vec::with_capacity(kept.len());
        for (elaborated, decl) in kept {
            let space = self.bound_space(bounds, &elaborated, self_type_id);
            candidates.push(BoundCandidate {
                bound: elaborated.bound,
                space,
                decl,
                written_self: elaborated.self_type,
            });
        }
        if let Some(wanted) = required_trait.and_then(|w| w.args.as_deref()) {
            candidates = self.reaching_at(candidates, self_type_id, wanted);
        }
        let mut candidates =
            self.one_bound_per_trait(candidates, method_name, self_type_id, args, span);
        // Two traits declaring the method select neither.
        let selects_one_trait = candidates.len() == 1;
        // A reserved name answers only where no method of its kind does.
        let header = |c: &BoundCandidate| self.tysys.trait_method_header_of(&c.decl, method_name);
        let answers = |receiver: bool| {
            candidates
                .iter()
                .any(|c| header(c).is_some_and(|m| !m.is_reserved && m.has_receiver == receiver))
        };
        let answered = [answers(false), answers(true)];
        candidates.retain(|c| {
            header(c).is_none_or(|m| !m.is_reserved || !answered[usize::from(m.has_receiver)])
        });
        let resolved = candidates.first().and_then(|candidate| {
            self.trait_method_of(&candidate.decl, method_name)
                .map(|found| (candidate.clone(), found))
        });
        if candidates.len() > 1 {
            // Two candidates can share a spelling; reporting both as "Base"
            // names no escape from the collision.
            let ambiguous_spelling = |c: &BoundCandidate| {
                candidates.iter().any(|other| {
                    other.bound.written_name() == c.bound.written_name() && other.decl != c.decl
                })
            };
            let traits = candidates
                .iter()
                .map(|c| {
                    if ambiguous_spelling(c) {
                        format!(
                            "{}::{}",
                            self.tysys.resolutions.defs().module(c.decl),
                            c.bound.name
                        )
                    } else {
                        c.bound.written_name()
                    }
                })
                .collect();
            // Keep going with the first candidate: `None` reads to the caller
            // as "no such method", which it would then report as well.
            let _ = self.emit(TypeError::AmbiguousTraitMethod {
                method: method_name.to_string(),
                traits,
                span,
            });
        }
        let (candidate, (sig, trait_assoc_types)) = resolved?;
        let answers = self.trait_assoc_answers(&trait_assoc_types, self_type_id, &candidate);
        let BoundCandidate {
            bound,
            space,
            decl,
            written_self,
        } = candidate;
        let fq_trait_name = FqTraitName::declared(self.tysys.resolutions.defs(), decl);
        // The arguments the bound writes name the trait the way the impl that
        // answers it is named, so `T: Add<String>` reaches `impl Add<String>`.
        let fq_trait_name = self.tysys.trait_env.fq_trait_named_by_bound(
            fq_trait_name,
            &bound,
            &self.tysys.resolutions,
        );
        // An inherited bound wrote its arguments in the declaring trait's
        // parameter space, so a spelling read here means the wrong binder.
        let pick = args_to_resolve(&bound);
        let fq_trait_name = self.with_type_params_bound(&space, |e| {
            e.trait_named_with_resolved_args(fq_trait_name, &bound, &pick)
        });

        let slots = self.with_type_params_bound(&space, |e| {
            e.bound_slots(&bound, decl, self_type_id, written_self)
        });
        let fq_trait_name = self
            .tysys
            .trait_named_from_slots(fq_trait_name, &bound, decl, &slots);
        let instantiated = sig.instantiate_received(
            &self.tysys.type_table,
            &slots,
            &SlotProjections::from_iter([(TypeParamId::trait_self(decl), answers)]),
            &EffectRows::default(),
        );
        let trait_args = self.trait_args_at_slots(decl, &slots);
        if selects_one_trait && self.annotate_ctx.abstract_selections.is_some() {
            let on_own_self = self.is_own_self(self_type_id, decl, &bound);
            let trait_args = (!on_own_self).then(|| trait_args.clone());
            if let (Some(call), Some(selections)) =
                (call, self.annotate_ctx.abstract_selections.as_mut())
            {
                selections.insert(
                    call,
                    AbstractSelection {
                        trait_decl: decl,
                        trait_args,
                        through_ref,
                    },
                );
            }
        }
        // A bare bound dispatches on the parameter itself, off no `impl` block.
        Some((
            fq_trait_name,
            MethodInfo {
                trait_args,
                ..MethodInfo::of_sig(&sig, instantiated)
            },
        ))
    }
}

impl TypeSystem {
    /// The header of `method_name` on the trait `key` names: the cheap form of
    /// [`Elaborator::trait_method_of`], cloning no declaration.
    fn trait_method_header_of(&self, key: &DefId, method_name: &str) -> Option<&ImplMethodHeader> {
        self.trait_env
            .decl_header_of(key)?
            .methods
            .iter()
            .find(|m| m.name == method_name)
    }

    /// The recorded signature of an already-identified trait, which every by-name
    /// form funnels through: resolving a name twice misses an aliased import.
    pub(super) fn trait_sig_of(&self, key: &DefId) -> Option<&TraitSig> {
        if !self.trait_env.declares_trait(key) {
            return None;
        }
        self.signatures.trait_sig(*key)
    }

    /// The types a bound falls on at `type_arg`: each element where the bound
    /// is on a pack, `type_arg` itself otherwise.
    ///
    /// `..T: Foo` binds every element of the pack, not the tuple that carries
    /// them: `f<..T: Foo>([1, "x"])` asks `i32: Foo` and `String: Foo`, never
    /// `[i32, String]: Foo`, which would ask for a variadic impl of `Foo` for
    /// tuples. A non-tuple argument is a pack of one.
    pub(super) fn bound_subjects(&self, each_element: bool, type_arg: TypeId) -> Vec<TypeId> {
        if each_element {
            self.type_table.borrow().elem_types_or_self(type_arg)
        } else {
            vec![type_arg]
        }
    }

    /// Whether what the receiver substitutes for an `impl` block's parameters
    /// satisfies their bounds and kinds: `impl<T: Ord> List<T>` wants an `Ord`
    /// element, and `impl<T> List<T>` a copyable one (WEP: Affine Types).
    pub(super) fn check_impl_block_bounds(
        &self,
        ctx: &Scope,
        def: DefId,
        receiver: Option<TypeId>,
        type_args: Option<&[TypeId]>,
        unsettled: Unsettled,
    ) -> bool {
        self.unmet_impl_bound(ctx, def, receiver, type_args, unsettled)
            .is_none()
    }

    /// The first bound or kind of an `impl` block's parameters that what the
    /// receiver substitutes for them misses, which is why the block does not
    /// apply to it.
    pub(super) fn unmet_impl_bound(
        &self,
        ctx: &Scope,
        def: DefId,
        receiver: Option<TypeId>,
        type_args: Option<&[TypeId]>,
        unsettled: Unsettled,
    ) -> Option<UnmetImplBound> {
        let trait_env = self.trait_env.clone();
        let header = &trait_env.impl_headers[&def];
        if header
            .type_params
            .iter()
            .all(|p| p.bounds.is_empty() && p.is_affine)
        {
            return None;
        }
        let affine_params = ctx.trait_ctx.affine_params();
        let unmet = |param: &str, subjects: &[TypeId]| {
            self.unmet_param_bound(
                ctx,
                def,
                header,
                param,
                subjects,
                &affine_params,
                &[],
                unsettled,
            )
        };

        // `impl<T: Bound> Trait for &T` writes no position, so `T` stands for
        // the receiver's pointee rather than for an argument of it.
        if let ast::Type::Reference(boxed) | ast::Type::MutReference(boxed) = &header.ty
            && let ast::Type::Named(inner) = boxed.as_ref()
        {
            let pointee = receiver.and_then(|id| self.pointee_of(id))?;
            return unmet(inner.name.as_str(), &[pointee]);
        }
        // An existence or bounds check that threaded no positions has nothing
        // to compare against.
        let type_args = type_args?;

        // `&Container<T>` reads the pointee's arguments, as its positions do.
        let impl_ty = header.ty.referent();
        if let ast::Type::Generic(_) = impl_ty {
            let slots = self.impl_slots(ctx, def, type_args);
            return self.unmet_slot_bound(ctx, def, &slots, unsettled);
        }
        // Variadic tuple impl (`impl<..T: Trait> Trait for [..T]`, e.g.
        // `Eq`/`Ord` for tuples in core:prelude/tuple.wado): every entry in
        // `type_args` is one element of the same pack.
        if let ast::Type::Tuple(elements) = impl_ty {
            return elements.iter().find_map(|elem| {
                let ast::Type::TypePackSpread(ast::NamedType { name, .. }) = elem else {
                    return None;
                };
                unmet(name.as_str(), type_args)
            });
        }
        None
    }

    /// The first bound or kind of `def`'s parameters that `slots`, what a use
    /// settles them to, misses.
    pub(super) fn unmet_slot_bound(
        &self,
        ctx: &Scope,
        def: DefId,
        slots: &TypeArgMap,
        unsettled: Unsettled,
    ) -> Option<UnmetImplBound> {
        let trait_env = self.trait_env.clone();
        let header = &trait_env.impl_headers[&def];
        let names = ImplParamSlots::of(&header.ty, &header.type_params);
        // A bound may name another of the block's parameters (`U: Uses<T>`),
        // which means what the use settles that one to.
        let at: Vec<(FqTypeName, FqTypeName)> = {
            let tt = self.type_table.borrow();
            slots
                .iter()
                .filter_map(|(slot, &arg)| {
                    let name = names.name_of(slot.index)?;
                    let binder = ParamRef::of(def, name).binder(&self.resolutions);
                    Some((binder, tt.fq_type_name(arg)))
                })
                .collect()
        };
        let affine_params = ctx.trait_ctx.affine_params();
        slots.iter().find_map(|(slot, &type_arg)| {
            let param = names.name_of(slot.index)?;
            let is_pack = header
                .type_params
                .iter()
                .any(|p| p.name == param && p.is_pack);
            let subjects = self.bound_subjects(is_pack, type_arg);
            self.unmet_param_bound(
                ctx,
                def,
                header,
                param,
                &subjects,
                &affine_params,
                &at,
                unsettled,
            )
        })
    }

    /// The bound or kind `header`'s parameter `param` places that one of
    /// `subjects`, each taken whole, misses. The bound's own site says which
    /// trait it names and what it writes for that trait's parameters, so the
    /// check compares declarations rather than the spelling the impl header
    /// happened to write.
    fn unmet_param_bound(
        &self,
        ctx: &Scope,
        def: DefId,
        header: &ImplHeader,
        param: &str,
        subjects: &[TypeId],
        affine_params: &[TypeId],
        at: &[(FqTypeName, FqTypeName)],
        unsettled: Unsettled,
    ) -> Option<UnmetImplBound> {
        let declared = header.type_params.iter().find(|p| p.name == param)?;
        // A bound reading a slot only the trait arguments settle (`T: Add<R>`
        // in `impl<T: Add<R>, R> Add<Bx<R>> for Bx<T>`) is owed once the use
        // settles that slot, which `settle_trait_arg_slots` defers.
        let unsettled_slots: Vec<String> = {
            let names = ImplParamSlots::of(&header.ty, &header.type_params);
            self.type_table
                .borrow()
                .impl_trait_arg_slots(def)
                .iter()
                .filter_map(|slot| names.name_of(slot.index))
                .filter(|&name| {
                    let binder = ParamRef::of(def, name).binder(&self.resolutions);
                    !at.iter().any(|(settled, _)| *settled == binder)
                })
                .map(str::to_string)
                .collect()
        };
        let bounds: Vec<FqTraitName> = declared
            .bounds
            .iter()
            .filter(|b| !b.reads_any(&unsettled_slots))
            .filter_map(|b| self.bound_written(b))
            .map(|bound| spelled_at(&bound, at))
            .collect();
        subjects.iter().find_map(|&subject| {
            let missing = if !declared.is_affine && self.is_affine(subject, affine_params) {
                UnmetKind::Affine
            } else {
                UnmetKind::Trait(self.unmet_bound(ctx, subject, &bounds, unsettled)?.clone())
            };
            Some(UnmetImplBound {
                param: param.to_string(),
                type_arg: subject,
                missing,
            })
        })
    }
}

/// A bound or kind an `impl` block places on one of its parameters that the
/// receiver's argument there misses.
pub(super) struct UnmetImplBound {
    pub(super) param: String,
    pub(super) type_arg: TypeId,
    pub(super) missing: UnmetKind,
}

/// How a bound check answers a type whose variables have not settled.
#[derive(Clone, Copy)]
pub(super) enum Unsettled {
    /// As it stands: no impl answers a variable.
    Fails,
    /// In three values, as a selection asks it: a bound the type may yet meet
    /// keeps the candidate, and selecting it requires the bound.
    MayHold,
}

pub(super) enum UnmetKind {
    Trait(FqTraitName),
    /// The parameter is not declared `affine`, and the argument is.
    Affine,
}

impl<H: CompilerHost> Elaborator<'_, H> {
    /// Check trait bounds on a generic function's type arguments.
    ///
    /// A type argument list is dense: an effect parameter holds no slot in it
    /// (see [`ast::GenericParam::is_real_type_param`], the filter inference and
    /// projection pair by). Zipping the declared list instead would shift every
    /// parameter after one onto the next argument's bounds. `effect_rows` is
    /// what the call binds the callee's own effect parameters to.
    pub(super) fn check_function_type_arg_bounds(
        &mut self,
        callee: &CalleeRef,
        type_args: &[TypeId],
        effect_rows: &EffectRows,
        span: Span,
    ) {
        let type_params: Vec<ast::GenericParam> = self
            .lookup_function_type_params(callee)
            .into_iter()
            .filter(ast::GenericParam::is_real_type_param)
            .collect();
        self.enforce_type_arg_bounds(&type_params, type_args, &[], None, effect_rows, span);
    }

    /// Check the bounds on a generic type declaration's type arguments, for
    /// every `struct`, `variant` and generic newtype instantiation.
    pub(super) fn check_type_decl_arg_bounds(
        &mut self,
        def: DefId,
        type_args: &[TypeId],
        span: Span,
    ) {
        let owes = self
            .type_lookup()
            .declared_generic_params(def)
            .is_some_and(|params| self.args_owe_anything(params, type_args));
        if !owes {
            return;
        }
        self.owe_bounds(OwedBounds {
            span,
            owed: Owed::DeclArgs {
                def,
                type_args: type_args.to_vec(),
            },
        });
    }

    /// Whether filling `params` with `type_args` owes anything: a trait bound
    /// to meet, a closure bound to fit under, or an argument that is or may yet
    /// be affine for a parameter not declared `affine`.
    fn args_owe_anything<'p>(
        &self,
        params: impl IntoIterator<Item = &'p ast::GenericParam>,
        type_args: &[TypeId],
    ) -> bool {
        let affine_params = self.annotate_ctx.trait_ctx.affine_params();
        params.into_iter().zip(type_args).any(|(p, &arg)| {
            p.bounds.iter().any(ast::TraitBound::names_a_trait)
                || p.fn_bound().is_some()
                || (!p.is_affine
                    && (self.tysys.type_table.borrow().contains_infer_var(arg)
                        || self.tysys.is_affine(arg, &affine_params)))
        })
    }

    /// Check a trait reference's arguments against what the trait's parameters
    /// ask of them, `Self` standing for `subject`. As in Rust, nothing implies
    /// a parameter's bounds onto its argument: an `impl` header or a bound
    /// naming `Tr<U>` under `trait Tr<T: Q>` owes `U: Q` itself.
    pub(super) fn check_trait_ref_arg_bounds(
        &mut self,
        trait_: DefId,
        written: &[TypeId],
        subject: TypeId,
        span: Span,
    ) {
        let written: Vec<TypeId> = (self.per_trait_param(trait_, written).into_iter())
            .map_while(|arg| arg)
            .collect();
        // A default may read `Self`, so it owes its bounds where it is filled:
        // `impl Tr for X` under `trait Tr<T: Q = Self>` owes `X: Q`. A position
        // with no default is the arity check's to report.
        let Some(type_args) = self.trait_args_at(trait_, subject, &written) else {
            return;
        };
        let written = written.len();
        if !self.args_owe_anything(&self.trait_ref_params(trait_, written), &type_args) {
            return;
        }
        self.owe_bounds(OwedBounds {
            span,
            owed: Owed::TraitArgs {
                trait_,
                type_args,
                written,
                subject,
            },
        });
    }

    /// `trait_`'s parameters as a reference writing its first `written`
    /// arguments binds them. A default is the trait's own argument, so its
    /// kind is the trait's to answer: an affine trait treats `Self` as affine,
    /// which `affine trait Tr<R = Self>` passes on to `R` for an affine
    /// implementor.
    fn trait_ref_params(&self, trait_: DefId, written: usize) -> Vec<ast::GenericParam> {
        let mut params: Vec<ast::GenericParam> = self
            .tysys
            .trait_env
            .trait_type_params(trait_)
            .into_iter()
            .cloned()
            .collect();
        for param in params.iter_mut().skip(written) {
            param.is_affine = true;
        }
        params
    }

    /// Read each of `bounds`' trait arguments where written, so an ill-formed
    /// one is an error whether or not anything else reads it, then
    /// [`Self::check_trait_ref_arg_bounds`] on the type its parameter binds.
    /// Every parameter is bound first, since a bound may name one declared
    /// after its own.
    pub(super) fn check_bound_trait_args(&mut self, bounds: Vec<(ScopedBound, TypeId)>) {
        for (bound, subject) in bounds {
            if self.trait_decl_of(&bound).is_none() {
                continue;
            }
            self.owe_bounds(OwedBounds {
                span: bound.span,
                owed: Owed::BoundArgs {
                    bound: Box::new(bound),
                    subject,
                },
            });
        }
    }

    /// Check the bounds the decl pass met before the solver was built, each
    /// in the frame it was met in.
    pub(super) fn check_deferred_decl_arg_bounds(&mut self) {
        assert!(
            self.tysys.solver_built,
            "deferred bounds wait for the solver"
        );
        let pending = std::mem::take(&mut self.sem.decls.pending_bounds);
        self.release_bounds(pending);
    }

    /// The frame's own parameters, as a bound's arguments name them.
    fn frame_binder_names(&self) -> Vec<FqTypeName> {
        let tt = self.tysys.type_table.borrow();
        self.annotate_ctx
            .trait_ctx
            .binders()
            .iter()
            .filter(|binder| matches!(tt.get(binder.type_id), ResolvedType::TypeParam { .. }))
            .map(|binder| tt.fq_type_name(binder.type_id))
            .collect()
    }

    /// The affine type a slot not declared `affine` is given in `type_arg`,
    /// each element where the slot is a pack, read in a scope whose affine
    /// parameters are `affine_params`.
    pub(super) fn affine_subject(
        &self,
        is_pack: bool,
        type_arg: TypeId,
        affine_params: &[TypeId],
    ) -> Option<TypeId> {
        self.tysys
            .bound_subjects(is_pack, type_arg)
            .into_iter()
            .find(|&subject| self.tysys.is_affine(subject, affine_params))
    }

    /// Require each of `type_args` the source wrote for a closure-bound one of
    /// `params` to fit under its bound, read with `params` bound to
    /// `type_args`. An argument inference still owes fits as it settles
    /// (`Obligation::FnBound`), and one naming a reported error was reported
    /// where it failed.
    fn enforce_fn_bounds(
        &mut self,
        params: &[ast::GenericParam],
        type_args: &[TypeId],
        implementing: Option<SelfBinding>,
        span: Span,
    ) {
        let site = ParamRef::space(params, type_args, &self.tysys.resolutions);
        for (param, &type_arg) in params.iter().zip(type_args) {
            let Some(sig) = param.fn_bound() else {
                continue;
            };
            if !self.is_settled(type_arg) || self.tysys.type_table.borrow().mentions_error(type_arg)
            {
                continue;
            }
            // A trait's bound reads `Self` as the type the reference is to.
            let resolve = |e: &mut Self| {
                e.with_declared_params_bound(params, &site, implementing, |e| {
                    e.resolve_type(&ast::Type::Function(Box::new(sig.clone())))
                })
            };
            let bound = match implementing {
                Some(binding) => self.with_self_binding(binding, resolve),
                None => resolve(self),
            };
            self.check_fn_bound(type_arg, bound, span);
        }
    }

    /// The single enforcement of trait bounds and `affine` marks on a generic
    /// decl's type args, shared by every generic-call kind and trait
    /// reference so the rule cannot drift. Only an arg
    /// that is one type in the frame is enforced: a rigid parameter meets a
    /// bound from the bounds in force on it (spec-traits.md §Eligibility).
    /// `self_binding` is what a bound's `Self::Assoc` projects off where the
    /// call binds one, and `impl_args` what the receiver binds the enclosing
    /// impl's parameters to, which a method's bound may name. `effect_rows` is
    /// what the call binds the declaration's own effect parameters to, which a
    /// bound's function types may name.
    pub(super) fn enforce_type_arg_bounds(
        &mut self,
        params: &[ast::GenericParam],
        type_args: &[TypeId],
        impl_args: &[(ParamRef, TypeId)],
        self_binding: Option<SelfBinding>,
        effect_rows: &EffectRows,
        span: Span,
    ) {
        let at_call = self.tysys.call_site_types(params, type_args, impl_args);
        let frame_binders = self.frame_binder_names();
        let site = ParamRef::space(params, type_args, &self.tysys.resolutions);
        for (i, param) in params.iter().enumerate() {
            let Some(&type_arg) = type_args.get(i) else {
                continue;
            };
            let subjects = self.tysys.bound_subjects(param.is_pack, type_arg);
            let rigid = self
                .tysys
                .solver()
                .is_rigid(&self.tysys, &self.annotate_ctx, type_arg);
            // An element of an enclosing pack is no one type, yet its kind is
            // its pack's: only a hole leaves the kind open, until it settles.
            let settled = rigid || !self.tysys.type_table.borrow().contains_infer_var(type_arg);
            let affine_params = self.annotate_ctx.trait_ctx.affine_params();
            if !param.is_affine && !settled {
                self.infer_holes.require(Obligation::Copyable {
                    ty: type_arg,
                    is_pack: param.is_pack,
                    affine_params,
                    param: param.name.clone(),
                    span,
                });
            } else if !param.is_affine
                && let Some(affine) = self.affine_subject(param.is_pack, type_arg, &affine_params)
            {
                let type_name = self.tysys.type_id_to_string(affine);
                let _ = self.emit(TypeError::AffineArgument {
                    type_name,
                    param_name: param.name.clone(),
                    span,
                });
            }
            for bound in &param.real_bounds() {
                // `Self` where no receiver binds one was rejected where the
                // bound was written, as `reject_self_in_bounds` reports.
                let declared = (self_binding.is_some() || !bound.writes_self())
                    .then(|| self.tysys.bound_written(bound))
                    .flatten()
                    .map(|trait_| {
                        let at_args = self.bound_trait_at_args(
                            trait_,
                            bound,
                            params,
                            type_args,
                            self_binding,
                        );
                        TypeTable::trait_at_rows(&at_args, effect_rows)
                    });
                // A bound on an argument still open waits for its answer, and
                // one reading a slot still open (`T: Source<A>`) waits for
                // that slot's variable, and may settle it. The argument need
                // not be this slot's variable (`List<?T>`, a pack's element),
                // so no variable carries the bound already.
                if let Some(trait_) = &declared
                    && (!rigid || reads_open_slot(trait_, &at_call, &frame_binders))
                {
                    let owed = DeclaredBound {
                        trait_: spelled_at(trait_, &at_call),
                        written: bound.name.clone(),
                        each_element: param.is_pack,
                    };
                    self.defer_declared_bounds(param, type_arg, vec![owed], span);
                    continue;
                }
                if !rigid {
                    continue;
                }
                let written =
                    declared.and_then(|trait_| asked_at(trait_, &at_call, &frame_binders));
                for &subject in &subjects {
                    self.enforce_single_bound_args(
                        subject,
                        &bound.written_name(),
                        written.as_ref(),
                        &param.name,
                        span,
                    );
                    // A constraint may name another of the declaration's
                    // parameters, `N: ReflectNewtype<Base = B>`, which means
                    // what the call binds `B` to.
                    self.with_declared_params_bound(params, &site, self_binding, |e| {
                        e.enforce_assoc_type_bounds(subject, bound, self_binding, span);
                    });
                }
            }
            if !rigid {
                continue;
            }
            // A supertrait failure has the same one cause as the bound that
            // implied it, so it is asked but not reported — asking is what
            // drives the derivation that makes `T: Ord` alone satisfy `Eq`.
            for (InheritedBound { bound, decl, via }, root) in
                self.inherited_bounds_of(&param.bounds)
            {
                if param
                    .bounds
                    .iter()
                    .any(|b| self.trait_decl_of(b) == Some(decl))
                {
                    continue;
                }
                // The clause is written in the trait that declared it, which the
                // chain from the direct bound's own arguments reaches. Those
                // arguments are the declaration's, so they are read with the
                // call's own answers in scope — `U: Uses<P::Inner>` asks what
                // the argument for `P` binds `Inner` to.
                let bounds = ScopedBound::pin_declared(param, self_binding);
                let root_args = self.with_declared_params_bound(params, &site, self_binding, |e| {
                    e.trait_args_of_bound(&bounds, root)
                });
                let pick = vec![true; bound.type_args.len()];
                for &subject in &subjects {
                    // `Self` in the clause, or in a default the chain fills, is
                    // the subject: `Make<Self::Base>` asks the subject's own
                    // `Base`, as its impl answers it.
                    let space = self.inherited_space(root, &root_args, &via, subject);
                    let binding =
                        self.tysys
                            .clause_self_binding(subject, clause_writer(root, &via), &space);
                    self.with_type_params_bound(&space, |e| {
                        let inherited = e.tysys.bound_written(&bound).map(|trait_| {
                            e.with_self_binding(binding, |e| {
                                e.trait_named_with_resolved_args(trait_, &bound, &pick)
                            })
                        });
                        if let Some(trait_) =
                            inherited.and_then(|trait_| asked_at(trait_, &at_call, &frame_binders))
                        {
                            // Asking records an on-demand derivation request.
                            e.tysys
                                .type_implements_trait(&e.annotate_ctx, subject, &trait_);
                        }
                        e.enforce_assoc_type_bounds(subject, &bound, self_binding, span);
                    });
                }
            }
        }
    }

    /// What the bound on `bounds` naming `root` writes for `root`'s own
    /// parameters, resolved here. Empty where none of them names it.
    fn trait_args_of_bound(&mut self, bounds: &[ScopedBound], root: DefId) -> Vec<TypeId> {
        let Some(found) = bounds
            .iter()
            .find(|bound| self.trait_decl_of(bound) == Some(root))
            .cloned()
        else {
            return Vec::new();
        };
        self.bound_args_where_written(&found, &ParamSpace::new())
    }

    /// [`Self::enforce_single_bound_args`] for each of `refs`, bounds already
    /// instantiated as types, owed by `param_name`.
    pub(super) fn enforce_trait_refs(
        &mut self,
        type_arg: TypeId,
        refs: &[TraitRef],
        param_name: &str,
        span: Span,
    ) {
        self.owe_bounds(OwedBounds {
            span,
            owed: Owed::TraitRefs {
                type_arg,
                refs: refs.to_vec(),
                param_name: param_name.to_string(),
            },
        });
    }

    /// Ask `bounds` where the frame can answer them: now, once the frame
    /// holding them is complete, or once the solver is built.
    fn owe_bounds(&mut self, bounds: OwedBounds) {
        // Any module's impl may answer a bound, so a decl pass leaves its
        // checks to `check_deferred_decl_arg_bounds`, with the frame placing
        // the parameters they name.
        let deferred = match &mut self.annotate_ctx.held_bounds {
            Some(held) => Some(held),
            None if !self.tysys.solver_built => Some(&mut self.sem.decls.pending_bounds),
            None => None,
        };
        if let Some(deferred) = deferred {
            deferred.push(PendingBounds {
                bounds,
                frame: self.annotate_ctx.trait_ctx.clone(),
            });
            return;
        }
        let OwedBounds { span, owed } = bounds;
        match owed {
            Owed::DeclArgs { def, type_args } => {
                let Some(params) = self
                    .type_lookup()
                    .declared_generic_params(def)
                    .map(<[ast::GenericParam]>::to_vec)
                else {
                    return;
                };
                self.enforce_fn_bounds(&params, &type_args, None, span);
                self.enforce_type_arg_bounds(
                    &params,
                    &type_args,
                    &[],
                    None,
                    &EffectRows::default(),
                    span,
                );
            }
            Owed::TraitArgs {
                trait_,
                type_args,
                written,
                subject,
            } => {
                let params = self.trait_ref_params(trait_, written);
                let implementing = SelfBinding::of_static(subject, Some(trait_));
                self.enforce_fn_bounds(&params, &type_args, Some(implementing), span);
                self.enforce_type_arg_bounds(
                    &params,
                    &type_args,
                    &[],
                    Some(implementing),
                    &EffectRows::default(),
                    span,
                );
            }
            Owed::BoundArgs { bound, subject } => {
                let trait_ = self
                    .trait_decl_of(&bound)
                    .expect("only a bound naming a trait is owed");
                let written = self.bound_args_where_written(&bound, &ParamSpace::new());
                self.check_trait_ref_arg_bounds(trait_, &written, subject, span);
            }
            Owed::TraitRefs {
                type_arg,
                refs,
                param_name,
            } => self.answer_trait_refs(type_arg, &refs, &param_name, span),
        }
    }

    /// Run `body` holding the bounds it owes, each with the frame it was owed
    /// in, until what answers them is in place.
    pub(super) fn holding_bounds<R>(
        &mut self,
        body: impl FnOnce(&mut Self) -> R,
    ) -> (R, Vec<PendingBounds>) {
        let (result, held) = util::replaced(
            self,
            |e| &mut e.annotate_ctx.held_bounds,
            Some(Vec::new()),
            body,
        );
        (result, held.expect("the hold is the one `body` ran under"))
    }

    /// Ask each of `held` in the frame it was owed in.
    pub(super) fn release_bounds(&mut self, held: Vec<PendingBounds>) {
        for pending in held {
            util::replaced(
                self,
                |e| &mut e.annotate_ctx.trait_ctx,
                pending.frame,
                |this| this.owe_bounds(pending.bounds),
            );
        }
    }

    /// Ask each of `held` in the frame now in force: one whose parameters'
    /// bounds were added after the types naming them were resolved.
    pub(super) fn release_bounds_here(&mut self, held: Vec<PendingBounds>) {
        for pending in held {
            self.owe_bounds(pending.bounds);
        }
    }

    fn answer_trait_refs(&self, type_arg: TypeId, refs: &[TraitRef], param_name: &str, span: Span) {
        for trait_ref in refs {
            let (trait_name, trait_) = {
                let table = self.tysys.type_table.borrow();
                (
                    table.decl_name(trait_ref.decl).to_string(),
                    table.trait_ref_name(trait_ref),
                )
            };
            self.enforce_single_bound_args(type_arg, &trait_name, Some(&trait_), param_name, span);
        }
    }

    /// Whether one concrete type argument meets one trait bound — the primitive
    /// every enforcement path funnels through. Raises `TraitBoundNotSatisfied`
    /// on failure.
    pub(super) fn enforce_single_bound_args(
        &self,
        type_arg: TypeId,
        trait_name: &str,
        trait_: Option<&FqTraitName>,
        param_name: &str,
        span: Span,
    ) -> bool {
        // A bound whose site names no declaration cannot be enforced against an
        // identity; the unresolved name is diagnosed where it was written.
        let Some(trait_) = trait_ else {
            return true;
        };
        // A closure literal's row and a call's are solved where they are
        // written, so the bound reads them, and they stay what it read.
        let (type_arg, trait_) = {
            let mut table = self.tysys.type_table.borrow_mut();
            let type_arg = table.read_effect_rows_in(type_arg);
            let trait_ = trait_.map_rows(&|row| table.read_effect_row(row));
            (type_arg, trait_)
        };
        let trait_ = &trait_;
        let implements = self
            .tysys
            .type_implements_trait(&self.annotate_ctx, type_arg, trait_);
        // Impls the order cannot tell apart answer no bound, and the tie is
        // what to report rather than an impl missing.
        let tied = self.tysys.built_solver().map_or_else(Vec::new, |bridge| {
            bridge.tied_through_bound(&self.tysys, &self.annotate_ctx, type_arg, trait_)
        });
        if implements || !tied.is_empty() {
            self.report_tied_impls(&tied, trait_, type_arg, span);
            return true;
        }
        let type_name = self.tysys.type_id_to_string(type_arg);
        let reason = trait_
            .canonical()
            .map(|decl| {
                self.tysys.trait_unimpl_reason_chain(
                    &self.annotate_ctx,
                    &self.type_lookup(),
                    type_arg,
                    decl,
                    trait_name,
                )
            })
            .unwrap_or_default();
        let _ = self.emit(TypeError::TraitBoundNotSatisfied {
            type_name,
            trait_name: bound_as_written(trait_name, trait_),
            param_name: param_name.to_string(),
            reason,
            span,
            unmet: BoundUnmet(()),
        });
        false
    }

    /// Report that type parameter `param` carries no bound supplying the
    /// operator trait `item`, which is how an operator reaches one.
    pub(super) fn report_operator_bound_missing(
        &self,
        param: &str,
        item: CompilerItem,
        span: Span,
    ) {
        let trait_name = self
            .tysys
            .type_table
            .borrow()
            .compiler_trait_name(item)
            .to_string();
        let _ = self.emit(TypeError::TraitBoundNotSatisfied {
            type_name: param.to_string(),
            trait_name,
            param_name: param.to_string(),
            reason: Vec::new(),
            span,
            unmet: BoundUnmet(()),
        });
    }

    /// What a bound binds `decl`'s slots to: slot 0 is `Self`, and the trait's
    /// own parameters what it writes (`T: Add<String>`), else their defaults.
    /// On the trait's own `Self` they are its own parameters.
    pub(super) fn bound_slots(
        &mut self,
        bound: &ast::TraitBound,
        decl: DefId,
        self_type_id: TypeId,
        written_self: BoundSelf,
    ) -> TypeArgMap {
        let mut slots = TypeArgMap::from_iter([(TypeParamId::trait_self(decl), self_type_id)]);
        let Some(trait_params) = self.tysys.trait_decl_type_params_of(&decl) else {
            return slots;
        };
        if self.is_own_self(self_type_id, decl, bound) {
            for (index, param) in self.trait_positions(decl) {
                if let Some(ty) = param {
                    slots.insert(TypeParamId { owner: decl, index }, ty);
                }
            }
            return slots;
        }
        // Slot 0 is the trait's `Self`. An argument the bound wrote means
        // whatever wrote it; a defaulted one (`Add<Rhs = Self>`) is written in
        // the trait's space and means the bounded type.
        let written: Vec<(u32, ast::Type, BoundSelf)> =
            trait_params_from_impl(&trait_params, &bound.type_args)
                .into_iter()
                .filter_map(|supplied| match supplied.written() {
                    Some(ty) => Some((supplied.slot, ty.into_owned(), written_self)),
                    None => supplied.param.default.as_ref().map(|ty| {
                        (
                            supplied.slot,
                            ty.clone(),
                            BoundSelf::Bounded { writer: decl },
                        )
                    }),
                })
                .collect();
        for (slot, ty, scope) in written {
            let resolved = self.under_self_binding(scope.at(self_type_id), |s| s.resolve_type(&ty));
            slots.insert(
                TypeParamId {
                    owner: decl,
                    index: slot,
                },
                resolved,
            );
        }
        slots
    }

    /// The arguments `slots` give `decl`, by argument position as a trait
    /// reference writes them, each read off the slot its parameter takes.
    /// They stop at the first parameter `slots` leaves open.
    fn trait_args_at_slots(&self, decl: DefId, slots: &TypeArgMap) -> Vec<TypeId> {
        let Some(trait_params) = self.tysys.trait_decl_type_params_of(&decl) else {
            return Vec::new();
        };
        let table = self.tysys.type_table.borrow();
        let mut args = Vec::new();
        for supplied in trait_params_from_impl::<ast::Type>(&trait_params, &[]) {
            let index = supplied.slot;
            let Some(&arg) = slots.get(&TypeParamId { owner: decl, index }) else {
                break;
            };
            // Written flat, a pack's run spread in place.
            match table.get(arg) {
                ResolvedType::Tuple(run) if supplied.param.is_pack => args.extend(run),
                _ => args.push(arg),
            }
        }
        args
    }

    /// Each of `decl`'s parameters by argument position: the slot it takes,
    /// and what the trait's own frame binds it to.
    fn trait_positions(&mut self, decl: DefId) -> Vec<(u32, Option<TypeId>)> {
        let Some(trait_params) = self.tysys.trait_decl_type_params_of(&decl) else {
            return Vec::new();
        };
        let frame = (self.trait_frame(decl)).expect("a declared trait has a frame");
        let declared = trait_params_from_impl::<ast::Type>(&trait_params, &[]);
        assert_eq!(declared.len(), frame.params.len());
        (declared.iter().zip(&frame.params))
            .map(|(supplied, &param)| (supplied.slot, param))
            .collect()
    }

    /// Check a bound's associated-type constraints (`T: Collect<Item = i32>`)
    /// against the type argument. Runs after [`Self::enforce_single_bound_args`],
    /// which is what registers the argument's bindings.
    fn enforce_assoc_type_bounds(
        &mut self,
        type_arg: TypeId,
        bound: &ast::TraitBound,
        self_binding: Option<SelfBinding>,
        span: Span,
    ) {
        if bound.assoc_types.is_empty() {
            return;
        }
        let Some(trait_) = self.tysys.resolutions.bound_decl(bound) else {
            return;
        };
        // The bound's own arguments pick its impl: `Mix<String, Out = B>` is
        // checked against `impl Mix<String>`, not whichever the trait's impls
        // agree on, which is nothing when they differ.
        let trait_args = self.bound_args_on(bound, trait_, type_arg, self_binding);
        for constraint in &bound.assoc_types {
            let registered = self.tysys.type_table.borrow_mut().answer_projection(
                type_arg,
                &trait_,
                trait_args.as_deref(),
                &constraint.name,
                &[],
            );
            let Some(expected) = self.equality_requirement(&constraint.ty, self_binding) else {
                continue;
            };
            let undecided = self.tysys.type_table.borrow().contains_undecided(expected);
            let instance = registered
                .or_else(|| self.concrete_reflect_assoc_type(type_arg, trait_, &constraint.name));
            let actual = match instance {
                // A variable the requirement spells settles later, and the
                // requirement is held to the answer then.
                Some(_) if undecided => {
                    let written = (!bound.type_args.is_empty()).then(|| {
                        self.under_self_binding(self_binding, |e| e.written_bound_args(bound))
                    });
                    self.infer_holes
                        .require(Obligation::Projection(ProjectionLink {
                            owner: type_arg,
                            each_element: false,
                            target: expected,
                            trait_,
                            written,
                            assoc: constraint.clone(),
                            trait_name: bound.written_name(),
                            span,
                        }));
                    continue;
                }
                // A reference is not its referent: `from_iter` pushes the
                // items it is handed.
                Some(actual) if expected == actual || !self.decides_equality(expected, actual) => {
                    continue;
                }
                Some(actual) => self.tysys.type_table.borrow().name(actual),
                None if undecided => continue,
                // No instance answers: a parameter's member is what the bounds
                // in force say, and no other type where they say none.
                None => match self.assoc_in_force(type_arg, bound, &constraint.name, expected) {
                    Some(actual) => actual,
                    None => continue,
                },
            };
            let tt = self.tysys.type_table.borrow();
            let (type_name, expected_name) = (tt.name(type_arg), tt.name(expected));
            drop(tt);
            let _ = self.emit(TypeError::AssocTypeBoundNotSatisfied {
                type_name,
                trait_name: bound.written_name(),
                assoc_name: constraint.name.clone(),
                expected: expected_name,
                actual,
                span,
            });
        }
    }

    /// The member `type_arg`'s `bound` binds `assoc` to as the solver reads
    /// the bounds in force, named, where that is not `expected`: the
    /// projection itself where they bind none.
    fn assoc_in_force(
        &self,
        type_arg: TypeId,
        bound: &ast::TraitBound,
        assoc: &str,
        expected: TypeId,
    ) -> Option<String> {
        let asked = self.tysys.bound_written(bound)?;
        let solver = self.tysys.built_solver()?;
        let met = solver.assoc_is(
            &self.tysys,
            &self.annotate_ctx,
            type_arg,
            &asked,
            assoc,
            expected,
        )?;
        let actual = met.err()?;
        let tt = self.tysys.type_table.borrow();
        Some(actual.map_or_else(
            || format!("{}::{assoc}", tt.name(type_arg)),
            |actual| tt.name(actual),
        ))
    }

    /// The type an associated-type equality `ty` requires, in this frame.
    /// `Self` means the receiver the call names — how
    /// `collect<C: FromIterator<Elem = Self::Item>>` says what `C` collects —
    /// and a projection off the caller's parameter reads as the caller's bounds
    /// say it is. `None` where `ty` spells a `Self` with no receiver to bind
    /// it, which `enforce_impl_assoc_type_bounds` owns, or a `Self::Assoc` the
    /// receiver does not project: the resolver reports what it cannot resolve,
    /// so a bound nothing answers goes unchecked rather than reported.
    pub(super) fn equality_requirement(
        &mut self,
        ty: &ast::Type,
        self_binding: Option<SelfBinding>,
    ) -> Option<TypeId> {
        let required = if ty.mentions("Self") {
            let binding = self_binding?;
            if !self.projects_off_self(ty, binding) {
                return None;
            }
            self.with_self_binding(binding, |e| e.resolve_type(ty))
        } else {
            self.resolve_type(ty)
        };
        Some(self.answer_frame_projections(required))
    }

    /// Whether two types differ exactly when their ids do: each names only
    /// this frame's own parameters, which are rigid here, no projection, which
    /// may still be answered as either side, and nothing undecided.
    pub(super) fn decides_equality(&self, a: TypeId, b: TypeId) -> bool {
        let scope = self.scope_type_param_ids();
        let tt = self.tysys.type_table.borrow();
        [a, b].iter().all(|&t| {
            tt.type_params_all_in(t, scope.ids())
                && !tt.contains_assoc_type_projection(t)
                && !tt.contains_undecided(t)
        })
    }

    /// The arguments `bound` reaches `trait_` on `type_arg` at, resolved in
    /// this frame, defaults filled. `None` where it writes none, where one
    /// reads a `Self` no receiver binds, or where one names no type.
    fn bound_args_on(
        &mut self,
        bound: &ast::TraitBound,
        trait_: DefId,
        type_arg: TypeId,
        self_binding: Option<SelfBinding>,
    ) -> Option<Vec<TypeId>> {
        if bound.type_args.is_empty()
            || (self_binding.is_none() && bound.type_args.iter().any(|ty| ty.mentions("Self")))
        {
            return None;
        }
        let written = self.under_self_binding(self_binding, |e| e.written_bound_args(bound));
        self.trait_args_at(trait_, type_arg, &written)
    }

    /// Whether every `Self::Assoc` written anywhere in `ty` projects off
    /// `binding`. A `Self` head with arguments never does: nothing spells one.
    fn projects_off_self(&mut self, ty: &ast::Type, binding: SelfBinding) -> bool {
        match ty {
            ast::Type::NamespacedGeneric(ns) => {
                (ns.namespace != "Self" || self.self_declares(binding, &ns.name))
                    && self.all_project_off_self(&ns.args, binding)
            }
            ast::Type::Generic(generic) => {
                generic.name != "Self" && self.all_project_off_self(&generic.args, binding)
            }
            ast::Type::Reference(inner) | ast::Type::MutReference(inner) => {
                self.projects_off_self(inner, binding)
            }
            ast::Type::Tuple(elements) => self.all_project_off_self(elements, binding),
            _ => true,
        }
    }

    fn all_project_off_self(&mut self, types: &[ast::Type], binding: SelfBinding) -> bool {
        types.iter().all(|ty| self.projects_off_self(ty, binding))
    }

    /// Whether `Self::assoc` names something where `Self` is `binding`'s
    /// receiver. The trait that wrote the constraint qualifies the lookup, and
    /// the unqualified rule answers where it declared the name but a
    /// supertrait's impl binds it. A receiver that is this frame's parameter
    /// declares it through its bounds.
    fn self_declares(&self, binding: SelfBinding, assoc: &str) -> bool {
        // The frame is the impl the binding stands on, which binds it itself.
        let trait_ctx = &self.annotate_ctx.trait_ctx;
        if trait_ctx.self_type == Some(binding.type_id)
            && trait_ctx.self_trait == binding.declaring_trait
            && trait_ctx.assoc_type_bindings.binds(assoc)
        {
            return true;
        }
        let mut table = self.tysys.type_table.borrow_mut();
        let trait_args = binding.trait_args_in(&table);
        let answered = binding.declaring_trait.is_some_and(|trait_| {
            table
                .answer_projection(binding.type_id, &trait_, trait_args.as_deref(), assoc, &[])
                .is_some()
        }) || table.member_by_name(binding.type_id, assoc).is_some();
        drop(table);
        answered
            || self
                .bound_declaring_assoc_type(BoundsOf::Type(binding.type_id), assoc)
                .is_some()
    }

<<<<<<< HEAD
    /// Whether the right operand is a value of the receiver's own type, and no
    /// impl written for the receiver answers `trait_` at its defaults, so that
    /// only a derived impl can answer the pair.
    fn only_derived_answers_at_self(
        &self,
        rhs: Option<&ArgClass>,
        receiver: TypeId,
        trait_: DefId,
    ) -> bool {
        let Some(&ArgClass::Exact(rhs)) = rhs else {
            return false;
        };
        if rhs != receiver {
            return false;
        }
        let receiver_key = self.tysys.type_table.borrow().impl_receiver_key(receiver);
        self.tysys
            .trait_env
            .methodful_default_impls_by_receiver(&receiver_key, trait_)
            .next()
            .is_none()
||||||| 62b02cfa246
    /// Whether `type_arg` satisfies `trait_name`, registering its associated
    /// types when it does. Asking is what records an on-demand derivation
    /// request, so callers that do not report the answer still ask.
    pub(super) fn check_and_register_bound(
        &mut self,
        type_arg: TypeId,
        trait_: &FqTraitName,
    ) -> bool {
        if !self
            .tysys
            .type_implements_trait(&self.annotate_ctx, type_arg, trait_)
        {
            return false;
        }
        let Some(decl) = trait_.canonical() else {
            return true;
        };
        self.register_assoc_types_for_concrete_type_and_trait(type_arg, decl);
        true
    }

    /// Register associated type resolutions for a concrete type instantiating a trait.
    /// For example, when `List<u8>` implements `IntoIterator`, registers:
    /// - (List<u8>, "Item") → u8
    /// - (List<u8>, "Iter") → `ListIter`<u8>
    ///
    /// This enables the monomorphizer to resolve `I::Iter` → `ListIter<u8>` when `I = List<u8>`.
    pub(super) fn register_assoc_types_for_concrete_type_and_trait(
        &mut self,
        concrete_type_id: TypeId,
        trait_: DefId,
    ) {
        // A reference is keyed by its referent's head, under its own kind.
        let reference = {
            let tt = self.tysys.type_table.borrow();
            tt.ref_kind(concrete_type_id)
                .zip(tt.ref_pointee(concrete_type_id))
        };
        let referent = reference.map(|(_, referent)| referent);
        // A newtype inherits its immediate base's impls, so the chain answers a
        // link at a time and the nearest link carrying one wins. Registration
        // (below) still uses concrete_type_id so the monomorphizer can resolve
        // e.g. `MyBytes::Iter` when `MyBytes` is a newtype over `List<u8>`.
        let links: Vec<(FqTypeName, Vec<TypeId>)> = {
            let tt = self.tysys.type_table.borrow();
            let list_name = tt.compiler_struct_fq_name(CompilerItem::List);
            std::iter::successors(Some(referent.unwrap_or(concrete_type_id)), |&link| {
                tt.link_below(link)
            })
            .filter_map(|link| {
                if let Some((_, type_args)) = tt.instance_parts(link) {
                    return Some((tt.fq_type_name(link).head_only(), type_args.to_vec()));
                }
                match tt.get(link) {
                    // Primitives (`i32`, `f64`, `bool`, ...) can implement traits
                    // with associated types just like structs. Without this arm,
                    // a generic call like `parse_range::<i32>(...)` would skip
                    // the `i32::Err = ParseIntError` registration and leave
                    // `T::Err` unresolved at the caller's binding site.
                    ResolvedType::Struct { .. } | ResolvedType::Primitive(_) => {
                        Some((tt.fq_type_name(link), vec![]))
                    }
                    ResolvedType::Newtype { .. } => Some((
                        tt.fq_type_name(link).head_only(),
                        tt.declared_type_args(link).unwrap_or_default(),
                    )),
                    ResolvedType::BuiltinArray(elem) => Some((list_name.clone(), vec![*elem])),
                    _ => None,
                }
            })
            .collect()
        };

        // Collect matching impl block info (avoids borrow conflicts during resolution)
        struct ImplInfo {
            def: DefId,
            /// Each declared parameter and its slot, so the instantiation binds
            /// it by what the target puts there. `None` for a parameter that
            /// fills no slot.
            type_params: Vec<(ast::GenericParam, Option<u32>)>,
            assoc_types: Vec<ast::AssociatedTypeBinding>,
            /// The trait this block implements, as its own header names it —
            /// the key the registration must use.
            trait_key: DefId,
            /// The written trait reference and the impl's target, so the
            /// registration can name the instantiation the block implements.
            trait_type: ast::Type,
            target: ast::Type,
        }
        let trait_env = self.tysys.trait_env.clone();
        let mut concrete_type_args = vec![];
        let mut impl_infos: Vec<ImplInfo> = vec![];
        for (type_name, link_args) in links {
            let receiver = match reference {
                Some((kind, _)) => Receiver::RefTo(kind, type_name),
                None => Receiver::Type(type_name),
            };
            concrete_type_args = link_args;
            let mut result = vec![];
            {
                let entries = trait_env.entries_by_receiver_vec(&receiver);
                for entry in entries {
                    let header = &trait_env.impl_headers[&entry];
                    if header.trait_def() == Some(trait_) && !header.associated_types.is_empty() {
                        // The receiver is keyed by head, so every impl on
                        // `List<_>` answers here, including ones implementing
                        // an instantiation this one contradicts.
                        if !self.tysys.impl_reaches(
                            &self.annotate_ctx,
                            entry,
                            Some(&concrete_type_args),
                        ) {
                            continue;
                        }
                        let slots = ImplParamSlots::of(&header.ty, &header.type_params);
                        let type_params: Vec<(ast::GenericParam, Option<u32>)> = header
                            .type_params
                            .iter()
                            .map(|param| (param.clone(), slots.of_name(&param.name)))
                            .collect();
                        let Some(trait_key) = header.trait_def() else {
                            continue;
                        };
                        let Some(trait_type) = header.trait_ty().cloned() else {
                            continue;
                        };
                        result.push(ImplInfo {
                            def: entry,
                            type_params,
                            assoc_types: header.associated_types.clone(),
                            trait_key,
                            trait_type,
                            target: header.ty.clone(),
                        });
                    }
                }
            }
            impl_infos = result;
            if !impl_infos.is_empty() {
                break;
            }
        }
        let answered_by_own_impl = !impl_infos.is_empty();

        for info in impl_infos {
            let mut scope = self.enter_inherited_type_param_scope();

            // `Self` in `type Output = Self;` is the type being registered for,
            // not whatever the enclosing frame was implementing — and the trait
            // it projects `Self::Assoc` off is the one this block implements.
            let implementing = SelfBinding::of_static(concrete_type_id, Some(info.trait_key));
            scope.set_self_binding(implementing);

            // `impl<T> IntoIterator for List<T>` registering for `List<u8>`
            // binds `T` to `u8`, and `impl<T> Tr for Wrap<Option<T>>` for
            // `Wrap<Option<S>>` binds `T` to `S`: the target, matched at any
            // depth, says what each slot holds.
            let slots = scope
                .tysys
                .impl_slots(&scope.annotate_ctx, info.def, &concrete_type_args);
            for (param, slot) in &info.type_params {
                let Some(slot) = *slot else {
                    continue;
                };
                let id = TypeParamId {
                    owner: info.def,
                    index: slot,
                };
                let Some(&arg) = slots.get(&id) else {
                    continue;
                };
                let bounds = ScopedBound::pin_declared(param, Some(implementing));
                let param_ref = ParamRef::declared(param, &scope.tysys.resolutions);
                let binder = BinderInScope::standing_for(slot, arg, &param_ref);
                scope.bind_param(&param.name, binder, bounds);
            }

            let trait_ref = scope.impl_trait_ref(&info.trait_type, &info.target, info.trait_key);
            scope.register_assoc_types(concrete_type_id, &trait_ref, &info.assoc_types);
        }
        // An impl written for a reference answers it alone, as it does in
        // dispatch.
        if referent.is_some() && answered_by_own_impl {
            return;
        }

        // Also check blanket impls: `impl<I: Trait> OtherTrait for I`, which
        // applies to `StrUtf8ByteIter`, and `impl<I: Trait> OtherTrait for &I`,
        // which applies to a reference whose referent keeps the bounds.
        struct BlanketImplInfo {
            blanket_param: ParamRef,
            blanket_param_bounds: Vec<ast::TraitBound>,
            assoc_types: Vec<ast::AssociatedTypeBinding>,
            /// The trait this blanket implements, as its own header names it.
            trait_key: DefId,
            trait_type: ast::Type,
            target: ast::Type,
        }
        let (blanket_receiver, blanket_subject) = match reference {
            Some((kind, referent)) => (
                BlanketReceiver::Ref {
                    is_mut: kind == RefKind::Mut,
                },
                referent,
            ),
            None => (BlanketReceiver::Value, concrete_type_id),
        };
        let blanket_infos: Vec<BlanketImplInfo> = {
            let mut result = vec![];
            for blanket in trait_env.blanket_impls.get(&trait_).into_iter().flatten() {
                let header = &trait_env.impl_headers[&blanket.def];
                if header.associated_types.is_empty() || blanket.receiver != blanket_receiver {
                    continue;
                }
                // A value blanket with no bound reaches every type, and is
                // answered where its parameter is bound.
                let Some(blanket_param) = header.type_params.iter().find(|tp| {
                    tp.name == blanket.param && (reference.is_some() || !tp.bounds.is_empty())
                }) else {
                    continue;
                };
                let bounds_ok = blanket_param.bounds.iter().all(|bound| {
                    self.tysys.bound_written(bound).is_some_and(|trait_| {
                        self.tysys.type_implements_trait(
                            &self.annotate_ctx,
                            blanket_subject,
                            &trait_,
                        )
                    })
                });
                if !bounds_ok {
                    continue;
                }
                let (Some(trait_key), Some(trait_type)) = (header.trait_def(), header.trait_ty())
                else {
                    continue;
                };
                result.push(BlanketImplInfo {
                    blanket_param: ParamRef::of(blanket.def, &blanket_param.name),
                    blanket_param_bounds: blanket_param.bounds.clone(),
                    assoc_types: header.associated_types.clone(),
                    trait_key,
                    trait_type: trait_type.clone(),
                    target: header.ty.clone(),
                });
            }
            result
        };
        // A reference no blanket reaches answers through what it points to.
        if let Some(referent) = referent
            && blanket_infos.is_empty()
        {
            return self.register_assoc_types_for_concrete_type_and_trait(referent, trait_);
        }

        for info in blanket_infos {
            let mut scope = self.enter_inherited_type_param_scope();

            // `Self` is the type registered for, and the blanket's parameter
            // the type its bounds were checked on: the same type, or what a
            // reference points to.
            let implementing = SelfBinding::of_static(concrete_type_id, Some(info.trait_key));
            scope.set_self_binding(implementing);
            scope.bind_param(
                &info.blanket_param.name,
                BinderInScope::standing_for(0, blanket_subject, &info.blanket_param),
                ScopedBound::pin_all(&info.blanket_param_bounds, Some(implementing)),
            );

            let trait_ref = scope.impl_trait_ref(&info.trait_type, &info.target, info.trait_key);
            scope.register_assoc_types(concrete_type_id, &trait_ref, &info.assoc_types);
        }
    }

    /// Record each of `bindings` that resolves to a concrete type as `concrete`'s
    /// associated type under `trait_ref`.
    fn register_assoc_types(
        &mut self,
        concrete: TypeId,
        trait_ref: &TraitRef,
        bindings: &[ast::AssociatedTypeBinding],
    ) {
        let impl_site = (
            trait_ref.decl,
            self.family_site(trait_ref.decl, concrete, &trait_ref.args),
        );
        for binding in bindings {
            let resolved_id = self.resolve_assoc_binding(Some(&impl_site), binding);
            let mut table = self.tysys.type_table.borrow_mut();
            if table.binding_is_concrete(resolved_id) {
                table.register_assoc_type_resolution(
                    concrete,
                    trait_ref.clone(),
                    binding.name.clone(),
                    resolved_id,
                );
            }
        }
    }

    /// Whether the right operand is a value of the receiver's own type, and no
    /// impl written for the receiver answers `trait_` at its defaults, so that
    /// only a derived impl can answer the pair.
    fn only_derived_answers_at_self(
        &self,
        rhs: Option<&ArgClass>,
        receiver: TypeId,
        trait_: DefId,
    ) -> bool {
        let Some(&ArgClass::Exact(rhs)) = rhs else {
            return false;
        };
        if rhs != receiver {
            return false;
        }
        let receiver_key = self.tysys.type_table.borrow().impl_receiver_key(receiver);
        self.tysys
            .trait_env
            .methodful_default_impls_by_receiver(&receiver_key, trait_)
            .next()
            .is_none()
    }

=======
    /// Whether `type_arg` satisfies `trait_name`, registering its associated
    /// types when it does. Asking is what records an on-demand derivation
    /// request, so callers that do not report the answer still ask.
    pub(super) fn check_and_register_bound(
        &mut self,
        type_arg: TypeId,
        trait_: &FqTraitName,
    ) -> bool {
        if !self
            .tysys
            .type_implements_trait(&self.annotate_ctx, type_arg, trait_)
        {
            return false;
        }
        let Some(decl) = trait_.canonical() else {
            return true;
        };
        self.register_assoc_types_for_concrete_type_and_trait(type_arg, decl);
        true
    }

    /// Register associated type resolutions for a concrete type instantiating a trait.
    /// For example, when `List<u8>` implements `IntoIterator`, registers:
    /// - (List<u8>, "Item") → u8
    /// - (List<u8>, "Iter") → `ListIter`<u8>
    ///
    /// This enables the monomorphizer to resolve `I::Iter` → `ListIter<u8>` when `I = List<u8>`.
    pub(super) fn register_assoc_types_for_concrete_type_and_trait(
        &mut self,
        concrete_type_id: TypeId,
        trait_: DefId,
    ) {
        // A reference is keyed by its referent's head, under its own kind.
        let reference = {
            let tt = self.tysys.type_table.borrow();
            tt.ref_kind(concrete_type_id)
                .zip(tt.ref_pointee(concrete_type_id))
        };
        let referent = reference.map(|(_, referent)| referent);
        // A newtype inherits its immediate base's impls, so the chain answers a
        // link at a time and the nearest link carrying one wins. Registration
        // (below) still uses concrete_type_id so the monomorphizer can resolve
        // e.g. `MyBytes::Iter` when `MyBytes` is a newtype over `List<u8>`.
        let links: Vec<(FqTypeName, Vec<TypeId>)> = {
            let tt = self.tysys.type_table.borrow();
            let list_name = tt.compiler_struct_fq_name(CompilerItem::List);
            std::iter::successors(Some(referent.unwrap_or(concrete_type_id)), |&link| {
                tt.link_below(link)
            })
            .filter_map(|link| {
                if let Some((_, type_args)) = tt.instance_parts(link) {
                    return Some((tt.fq_type_name(link).head_only(), type_args.to_vec()));
                }
                match tt.get(link) {
                    // Primitives (`i32`, `f64`, `bool`, ...) can implement traits
                    // with associated types just like structs. Without this arm,
                    // a generic call like `parse_range::<i32>(...)` would skip
                    // the `i32::Err = ParseIntError` registration and leave
                    // `T::Err` unresolved at the caller's binding site.
                    ResolvedType::Struct { .. } | ResolvedType::Primitive(_) => {
                        Some((tt.fq_type_name(link), vec![]))
                    }
                    ResolvedType::Newtype { .. } => Some((
                        tt.fq_type_name(link).head_only(),
                        tt.declared_type_args(link).unwrap_or_default(),
                    )),
                    ResolvedType::BuiltinArray(elem) => Some((list_name.clone(), vec![*elem])),
                    _ => None,
                }
            })
            .collect()
        };

        // Collect matching impl block info (avoids borrow conflicts during resolution)
        struct ImplInfo {
            def: DefId,
            /// Each declared parameter and its slot, so the instantiation binds
            /// it by what the target puts there. `None` for a parameter that
            /// fills no slot.
            type_params: Vec<(ast::GenericParam, Option<u32>)>,
            assoc_types: Vec<ast::AssociatedTypeBinding>,
            /// The trait this block implements, as its own header names it —
            /// the key the registration must use.
            trait_key: DefId,
            /// The written trait reference and the impl's target, so the
            /// registration can name the instantiation the block implements.
            trait_type: ast::Type,
            target: ast::Type,
        }
        let trait_env = self.tysys.trait_env.clone();
        let mut concrete_type_args = vec![];
        let mut impl_infos: Vec<ImplInfo> = vec![];
        for (type_name, link_args) in links {
            let receiver = match reference {
                Some((kind, _)) => Receiver::RefTo(kind, type_name),
                None => Receiver::Type(type_name),
            };
            concrete_type_args = link_args;
            let mut result = vec![];
            {
                let entries = trait_env.entries_by_receiver_vec(&receiver);
                for entry in entries {
                    let header = &trait_env.impl_headers[&entry];
                    if header.trait_def() == Some(trait_) && !header.associated_types.is_empty() {
                        // The receiver is keyed by head, so every impl on
                        // `List<_>` answers here, including ones implementing
                        // an instantiation this one contradicts.
                        if !self.tysys.impl_reaches(
                            &self.annotate_ctx,
                            entry,
                            Some(&concrete_type_args),
                        ) {
                            continue;
                        }
                        let slots = ImplParamSlots::of(&header.ty, &header.type_params);
                        let type_params: Vec<(ast::GenericParam, Option<u32>)> = header
                            .type_params
                            .iter()
                            .map(|param| (param.clone(), slots.of_name(&param.name)))
                            .collect();
                        let Some(trait_key) = header.trait_def() else {
                            continue;
                        };
                        let Some(trait_type) = header.trait_ty().cloned() else {
                            continue;
                        };
                        result.push(ImplInfo {
                            def: entry,
                            type_params,
                            assoc_types: header.associated_types.clone(),
                            trait_key,
                            trait_type,
                            target: header.ty.clone(),
                        });
                    }
                }
            }
            impl_infos = result;
            if !impl_infos.is_empty() {
                break;
            }
        }
        let answered_by_own_impl = !impl_infos.is_empty();

        for info in impl_infos {
            let mut scope = self.enter_inherited_type_param_scope();

            // `Self` in `type Output = Self;` is the type being registered for,
            // not whatever the enclosing frame was implementing — and the trait
            // it projects `Self::Assoc` off is the one this block implements.
            let implementing = SelfBinding::of_static(concrete_type_id, Some(info.trait_key));
            scope.set_self_binding(implementing);

            // `impl<T> IntoIterator for List<T>` registering for `List<u8>`
            // binds `T` to `u8`, and `impl<T> Tr for Wrap<Option<T>>` for
            // `Wrap<Option<S>>` binds `T` to `S`: the target, matched at any
            // depth, says what each slot holds.
            let slots = scope
                .tysys
                .impl_slots(&scope.annotate_ctx, info.def, &concrete_type_args);
            for (param, slot) in &info.type_params {
                let Some(slot) = *slot else {
                    continue;
                };
                let id = TypeParamId {
                    owner: info.def,
                    index: slot,
                };
                let Some(&arg) = slots.get(&id) else {
                    continue;
                };
                let bounds = ScopedBound::pin_declared(param, Some(implementing));
                let param_ref = ParamRef::declared(param, &scope.tysys.resolutions);
                let binder = BinderInScope::standing_for(slot, arg, &param_ref);
                scope.bind_param(&param.name, binder, bounds);
            }

            let trait_ref = scope.impl_trait_ref(&info.trait_type, &info.target, info.trait_key);
            scope.register_assoc_types(concrete_type_id, &trait_ref, &info.assoc_types);
        }
        // An impl written for a reference answers it alone, as it does in
        // dispatch.
        if referent.is_some() && answered_by_own_impl {
            return;
        }

        // Also check blanket impls: `impl<I: Trait> OtherTrait for I`, which
        // applies to `StrUtf8ByteIter`, and `impl<I: Trait> OtherTrait for &I`,
        // which applies to a reference whose referent keeps the bounds.
        struct BlanketImplInfo {
            blanket_param: ParamRef,
            blanket_param_bounds: Vec<ast::TraitBound>,
            assoc_types: Vec<ast::AssociatedTypeBinding>,
            /// The trait this blanket implements, as its own header names it.
            trait_key: DefId,
            trait_type: ast::Type,
            target: ast::Type,
        }
        let (blanket_receiver, blanket_subject) = match reference {
            Some((kind, referent)) => (
                BlanketReceiver::Ref {
                    is_mut: kind == RefKind::Mut,
                },
                referent,
            ),
            None => (BlanketReceiver::Value, concrete_type_id),
        };
        let blanket_infos: Vec<BlanketImplInfo> = {
            let mut result = vec![];
            for blanket in trait_env.blanket_impls.get(&trait_).into_iter().flatten() {
                let header = &trait_env.impl_headers[&blanket.def];
                if header.associated_types.is_empty() || blanket.receiver != blanket_receiver {
                    continue;
                }
                // A value blanket with no bound reaches every type, and is
                // answered where its parameter is bound.
                let Some(blanket_param) = header.type_params.iter().find(|tp| {
                    tp.name == blanket.param && (reference.is_some() || !tp.bounds.is_empty())
                }) else {
                    continue;
                };
                let bounds_ok = blanket_param.bounds.iter().all(|bound| {
                    self.tysys.bound_written(bound).is_some_and(|trait_| {
                        self.tysys.type_implements_trait(
                            &self.annotate_ctx,
                            blanket_subject,
                            &trait_,
                        )
                    })
                });
                if !bounds_ok {
                    continue;
                }
                let (Some(trait_key), Some(trait_type)) = (header.trait_def(), header.trait_ty())
                else {
                    continue;
                };
                result.push(BlanketImplInfo {
                    blanket_param: ParamRef::of(blanket.def, &blanket_param.name),
                    blanket_param_bounds: blanket_param.bounds.clone(),
                    assoc_types: header.associated_types.clone(),
                    trait_key,
                    trait_type: trait_type.clone(),
                    target: header.ty.clone(),
                });
            }
            result
        };
        // A reference no blanket reaches answers through what it points to.
        if let Some(referent) = referent
            && blanket_infos.is_empty()
        {
            return self.register_assoc_types_for_concrete_type_and_trait(referent, trait_);
        }

        for info in blanket_infos {
            let mut scope = self.enter_inherited_type_param_scope();

            // `Self` is the type registered for, and the blanket's parameter
            // the type its bounds were checked on: the same type, or what a
            // reference points to.
            let implementing = SelfBinding::of_static(concrete_type_id, Some(info.trait_key));
            scope.set_self_binding(implementing);
            scope.bind_param(
                &info.blanket_param.name,
                BinderInScope::standing_for(0, blanket_subject, &info.blanket_param),
                ScopedBound::pin_all(&info.blanket_param_bounds, Some(implementing)),
            );

            let trait_ref = scope.impl_trait_ref(&info.trait_type, &info.target, info.trait_key);
            scope.register_assoc_types(concrete_type_id, &trait_ref, &info.assoc_types);
        }
    }

    /// Record each of `bindings` that resolves to a concrete type as `concrete`'s
    /// associated type under `trait_ref`.
    fn register_assoc_types(
        &mut self,
        concrete: TypeId,
        trait_ref: &TraitRef,
        bindings: &[ast::AssociatedTypeBinding],
    ) {
        let impl_site = (
            trait_ref.decl,
            self.family_site(trait_ref.decl, concrete, &trait_ref.args),
        );
        for binding in bindings {
            let resolved_id = self.resolve_assoc_binding(Some(&impl_site), binding);
            let mut table = self.tysys.type_table.borrow_mut();
            if table.binding_is_concrete(resolved_id) {
                table.register_assoc_type_resolution(
                    concrete,
                    trait_ref.clone(),
                    binding.name.clone(),
                    resolved_id,
                );
            }
        }
>>>>>>> origin/main
    }

    /// Single entry point for resolving a trait method a binary operator
    /// dispatches to (Eq / Ord / Add / … / Shr), returning a fully-populated
    /// [`ResolvedTraitMethod`] with `rhs_type` already substituted so no caller
    /// can forget to wire it through. `struct_name` / `lookup_type_id` are the
    /// impl-lookup key — for a newtype, possibly the ultimate base.
    pub(super) fn resolve_trait_method_for_op(
        &mut self,
        struct_name: &str,
        lookup_type_id: TypeId,
        trait_: DefId,
        method_name: &str,
        rhs: Option<&ArgClass>,
    ) -> Option<ResolvedTraitMethod> {
        // `Eq` and `Ord` fix their return types whatever a user impl writes, and
        // `find_arithmetic_trait_impl` would default `output_type` to the
        // receiver type absent a `type Output`.
        //
        // Retrying unselected is what leaves a lone impl to type-check the
        // operand and report a mismatch as one.
        let auto_derive = self.tysys.auto_derive_by_trait(trait_);
        let written = rhs
            .and_then(|rhs| {
                self.find_arithmetic_trait_impl(lookup_type_id, trait_, method_name, Some(rhs))
            })
            .or_else(|| self.find_arithmetic_trait_impl(lookup_type_id, trait_, method_name, None));
        if let Some(info) = written {
            let found = OperatorImpl {
                info,
                impl_name: struct_name.to_string(),
                impl_type_id: lookup_type_id,
            };
            let mut resolved =
                ResolvedTraitMethod::of_operator_impl(&self.tysys, found, method_name);
            if let Some((_, return_type)) = auto_derive {
                resolved.return_type = return_type;
            }
            return Some(resolved);
        }
        let (item, return_type) = auto_derive?;
        let derived = self.tysys.compiler_trait(item)?;
        if !self
            .tysys
            .type_implements_trait(&self.annotate_ctx, lookup_type_id, &derived)
        {
            return None;
        }
        let ref_self_ty = self
            .tysys
            .type_table
            .borrow_mut()
            .intern(ResolvedType::Ref(lookup_type_id));
        // The `eq` a written `cmp` gives is dispatched as its block's own
        // method; any other derived impl names no block.
        let paired = eq_from_written_cmp(
            &self.tysys.trait_env,
            trait_,
            lookup_type_id,
            &self.tysys.type_table.borrow(),
        );
        let (method_def, impl_def, receiver) = match paired {
            Some(PairedEq { eq, block }) => {
                let header = &self.tysys.trait_env.impl_headers[&block];
                (
                    Some(eq),
                    Some(block),
                    self.impl_receiver(header, lookup_type_id),
                )
            }
            None => (None, None, self.tysys.fq_receiver_head(lookup_type_id)),
        };
        Some(ResolvedTraitMethod {
            method_def,
            trait_name: self.tysys.type_table.borrow().compiler_trait_fq(item),
            method_name: method_name.to_string(),
            impl_def,
            impl_name: struct_name.to_string(),
            impl_type_id: Some(lookup_type_id),
            receiver,
            self_kind: ast::SelfKind::Ref,
            return_type,
            param_types: vec![ref_self_ty],
            is_type_param_receiver: false,
            bound_trait_args: Vec::new(),
        })
    }

    /// Fallback for [`Self::find_trait_method_for_type`]: with no user-written
    /// impl of `trait_name::method_name` on an auto-derive-eligible type,
    /// synthesize a [`TraitMethodMatch`] with the receiver substituted into
    /// `Self`. Primitives are excluded, comparing via Wasm instructions. The
    /// method ↔ trait table is [`TypeSystem::auto_derive_by_method`].
    pub(super) fn try_auto_derived_method_match(
        &self,
        method_name: &str,
        receiver_type_id: TypeId,
        at: DerivedAt,
    ) -> Option<TraitMethodMatch> {
        let (item, _, return_type) = self.tysys.auto_derive_by_method(method_name)?;
        let base_type_id = self.tysys.get_base_type(receiver_type_id);
        // The auto-derived trait is a compiler item, so it is named by the
        // declaration the registry holds, not by a spelling resolved here.
        let trait_fq = self.tysys.type_table.borrow().compiler_trait_fq(item);
        let trait_decl = self
            .tysys
            .compiler_trait_def(item)
            .expect("a compiler trait item names a declaration");
        // As in `resolve_trait_method_for_op`, on the link of the chain
        // writing the `cmp`.
        let paired = self
            .tysys
            .impl_link(base_type_id, trait_decl)
            .and_then(|link| {
                let tt = self.tysys.type_table.borrow();
                Some((
                    link,
                    eq_from_written_cmp(&self.tysys.trait_env, trait_decl, link, &tt)?,
                ))
            });
        let (
            owner_link,
            method_def,
            impl_block,
            from_concrete_impl,
            impl_module_source,
            impl_struct_fq,
        ) = if let Some((link, PairedEq { eq, block })) = paired {
            let header = &self.tysys.trait_env.impl_headers[&block];
            (
                link,
                Some(eq),
                Some(block),
                self.tysys
                    .impl_is_concrete_instantiation(&header.ty, &header.type_params),
                header.module.clone(),
                self.impl_receiver(header, link),
            )
        } else {
            // A newtype has no derivation of its own: the one the declaration
            // it inherits from carries answers, a `flags` type's included.
            let derive_id = self
                .tysys
                .type_table
                .borrow()
                .reflect_structure_head(base_type_id);
            if !self.tysys.auto_derive_eligible_kind(derive_id) {
                return None;
            }
            let trait_ = self.tysys.compiler_trait(item)?;
            if at == DerivedAt::Instance
                && !self
                    .tysys
                    .type_implements_trait(&self.annotate_ctx, derive_id, &trait_)
            {
                return None;
            }
            let home = self
                .tysys
                .type_table
                .borrow()
                .nominal_head(derive_id)
                .expect("an auto-derive-eligible type names a head")
                .1;
            (
                derive_id,
                None,
                None,
                false,
                home,
                self.tysys.fq_receiver_head(derive_id),
            )
        };
        let ref_self_ty = self
            .tysys
            .type_table
            .borrow_mut()
            .intern(ResolvedType::Ref(owner_link));
        // An impl on a link below the receiver is inherited the way a written
        // impl on the base is, so the signature re-types back to the receiver.
        let owner = if owner_link == base_type_id {
            MethodOwner::Receiver
        } else {
            MethodOwner::InheritedFrom(owner_link)
        };
        let method_info = MethodInfo {
            method_def,
            impl_block,
            from_concrete_impl,
            param_types: vec![ref_self_ty],
            param_is_mut: vec![false],
            param_defaults: vec![None],
            param_names: vec!["other".to_string()],
            owner,
            ..MethodInfo::undeclared(return_type)
        };
        Some(TraitMethodMatch {
            // Auto-derived `Eq` / `Ord` take no type arguments.
            trait_name: trait_fq,
            trait_decl,
            trait_args: vec![],
            method_info,
            impl_module_source,
            blanket_binder: None,
            impl_struct_fq,
            is_blanket_ref_impl: false,
            tie_behind_referent: Vec::new(),
            ref_impl_target: None,
        })
    }
}

impl TypeSystem {
    /// Each parameter with the type a call writes for it, then each impl
    /// parameter with the type the receiver settles, as [`asked_at`] reads them.
    /// A parameter the call leaves parametric contributes nothing, so a bound keeps its binder.
    pub(super) fn call_site_types(
        &self,
        params: &[ast::GenericParam],
        type_args: &[TypeId],
        impl_args: &[(ParamRef, TypeId)],
    ) -> Vec<(FqTypeName, FqTypeName)> {
        let tt = self.type_table.borrow();
        // A pack spells no one type; its binder stays, and the bound with it.
        ParamRef::space(params, type_args, &self.resolutions)
            .iter()
            .chain(impl_args)
            .filter(|(_, arg)| !tt.any_type_pack(*arg, &|_| true))
            .map(|(param, arg)| (param.binder(&self.resolutions), tt.fq_type_name(*arg)))
            .collect()
    }

    /// `fq` with each argument that names no type taken from the slot the bound fills:
    /// `Make<X::Item>` at `T: Constrained<Feed>` names what `Feed` binds `Item` to.
    fn trait_named_from_slots(
        &self,
        fq: FqTraitName,
        bound: &ast::TraitBound,
        decl: DefId,
        slots: &TypeArgMap,
    ) -> FqTraitName {
        if !bound.type_args.iter().any(names_no_type) {
            return fq;
        }
        let table = self.type_table.borrow();
        trait_named_by_position(fq, &table, |i| {
            bound
                .type_args
                .get(i)
                .filter(|ty| names_no_type(ty))
                .and_then(|_| {
                    let slot = TypeParamId {
                        owner: decl,
                        index: 1 + i as u32,
                    };
                    slots.get(&slot).copied()
                })
        })
    }
}

/// A bound a call may dispatch through, with the trait it names and the space
/// its written types are read in.
#[derive(Clone)]
struct BoundCandidate {
    bound: ast::TraitBound,
    space: ParamSpace,
    decl: DefId,
    /// Whose `Self` the bound's written arguments mean.
    written_self: BoundSelf,
}

/// Whether a bound's argument names no type by its spelling, being written
/// against `Self`.
fn names_no_type(ty: &ast::Type) -> bool {
    ty.mentions("Self")
}

/// Which of `bound`'s arguments the reading frame resolves rather than reads as
/// the spelling it was written with: every one that names a type.
///
/// An argument written against `Self` names none, and `Self` at a reader is the
/// receiver rather than the declaring trait's own, so it stays for
/// [`Elaborator::trait_named_from_slots`].
fn args_to_resolve(bound: &ast::TraitBound) -> Vec<bool> {
    bound
        .type_args
        .iter()
        .map(|ty| !names_no_type(ty))
        .collect()
}

/// `fq` with the argument at each position `named` answers for replaced by the
/// type it names, the rest left as written.
fn trait_named_by_position(
    fq: FqTraitName,
    table: &TypeTable,
    named: impl Fn(usize) -> Option<TypeId>,
) -> FqTraitName {
    let args: Vec<FqTypeName> = fq
        .args()
        .iter()
        .enumerate()
        .map(|(i, written)| match named(i) {
            Some(id) => table.fq_type_name(id),
            None => written.clone(),
        })
        .collect();
    fq.with_args(args)
}

/// The bound as the source writes it, so a failure over an argument names the
/// argument: `Add<i32>` and not the `Add` the type does implement.
fn bound_as_written(name: &str, trait_: &FqTraitName) -> String {
    let args: Vec<String> = trait_.args().iter().map(FqTypeName::to_display).collect();
    display_generic_name(name, &args)
}

/// Whether the compiler supplies `trait_name`'s operator for the primitive
/// spelled `prim_name`. `v128` is excluded with the non-numeric ones: its
/// arithmetic is lane-wise, and only the lane type's own impl knows the width.
pub(super) fn primitive_has_operator(prim_name: &str, op: CompilerItem) -> bool {
    let is_signed = prim_name.starts_with('i');
    let is_int = is_signed || prim_name.starts_with('u');
    let is_float = matches!(prim_name, "f32" | "f64");
    match op {
        CompilerItem::Add | CompilerItem::Sub | CompilerItem::Mul | CompilerItem::Div => {
            is_int || is_float
        }
        // As in Rust: an unsigned value negates through `wrapping_neg`.
        CompilerItem::Neg => is_signed || is_float,
        // `%` has no float lowering.
        CompilerItem::Rem => is_int,
        // Bit patterns. `bool` holds one bit, so `b & c` and `~b` are both
        // Wado expressions; a shift by a bit width it does not have is not.
        CompilerItem::BitAnd
        | CompilerItem::BitOr
        | CompilerItem::BitXor
        | CompilerItem::BitNot => is_int || prim_name == "bool",
        CompilerItem::Shl | CompilerItem::Shr => is_int,
        _ => false,
    }
}
