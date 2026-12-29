//! Which types the reached code holds, so that [`super::liveness`] emits an
//! impl only once something may dispatch to it: a call through a bound names
//! the trait, and monomorphization picks the block by the type standing there.
//!
//! A type is held where a reached signature or body records it, and so is every
//! type it is built over: its arguments, its fields and payloads, a newtype's
//! base, and what its impls bind an associated type to once a held type projects
//! that one.

use super::orchestration::AnnotateState;
use super::trait_env::ImplTargetKey;
use crate::ast::AstId;
use crate::defs::DefId;
use crate::hashmap::{IndexMap, IndexSet};
use crate::primitive::PrimitiveType;
use crate::tir::{ResolvedType, StructDef, TypeId};

/// The head of a type an impl is written for.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Head {
    Decl(DefId),
    Primitive(PrimitiveType),
}

impl Head {
    /// The head the impl block at `block` waits for, as [`Self::of_target`].
    pub(super) fn of_impl(state: &AnnotateState, block: AstId) -> Option<Self> {
        let block = state.tysys.resolutions.defs().def_at(block);
        Self::of_target(&state.tysys.trait_env.impl_headers[&block].target)
    }

    /// The head an impl of `target` waits for. `None` for a target any
    /// program may hold a type of: a blanket's parameter, a reference, a
    /// function, a tuple.
    pub(super) fn of_target(target: &ImplTargetKey) -> Option<Self> {
        match target {
            ImplTargetKey::Decl(def) => Some(Self::Decl(*def)),
            ImplTargetKey::Builtin(name) => PrimitiveType::from_name(name).map(Self::Primitive),
            ImplTargetKey::Undeclared(..)
            | ImplTargetKey::Ref(_)
            | ImplTargetKey::TypeParam { .. }
            | ImplTargetKey::Function { .. } => None,
        }
    }
}

/// An impl block of a trait.
struct TraitImpl {
    block: DefId,
    trait_: DefId,
}

/// The types held so far.
pub(crate) struct HeldTypes<'a> {
    state: &'a AnnotateState,
    /// The trait impls written for each head, `None` holding the blocks any type
    /// may take.
    impls: IndexMap<Option<Head>, Vec<TraitImpl>>,
    /// The associated types a held type projects, by the trait declaring each.
    projected: IndexMap<DefId, IndexSet<String>>,
    seen: IndexSet<TypeId>,
    heads: IndexSet<Head>,
    /// The heads [`Self::take_new`] has yet to hand over.
    new: Vec<Head>,
}

impl<'a> HeldTypes<'a> {
    pub(super) fn new(state: &'a AnnotateState) -> Self {
        let mut impls: IndexMap<Option<Head>, Vec<TraitImpl>> = IndexMap::default();
        for (&block, header) in &state.tysys.trait_env.impl_headers {
            if let Some(trait_) = header.trait_def() {
                let head = Head::of_target(&header.target);
                (impls.entry(head).or_default()).push(TraitImpl { block, trait_ });
            }
        }
        Self {
            state,
            impls,
            projected: IndexMap::default(),
            seen: IndexSet::default(),
            heads: IndexSet::default(),
            new: Vec::new(),
        }
    }

    pub(super) fn holds(&self, head: Head) -> bool {
        self.heads.contains(&head)
    }

    /// The heads held since the last call.
    pub(super) fn take_new(&mut self) -> Vec<Head> {
        std::mem::take(&mut self.new)
    }

    /// The node declaring `head`, where one does.
    pub(super) fn declaration(&self, head: Head) -> Option<AstId> {
        match head {
            Head::Decl(def) => Some(self.state.tysys.resolutions.defs().ast_id(def)),
            Head::Primitive(_) => None,
        }
    }

    /// What the impls for `head` bind the associated types projected so far to.
    fn bound_for(&self, head: Head) -> Vec<TypeId> {
        let blocks = self.impls.get(&Some(head)).into_iter().flatten();
        blocks
            .flat_map(|of| {
                let names = self.projected.get(&of.trait_).into_iter().flatten();
                names.filter_map(|name| self.binding(of.block, name))
            })
            .collect()
    }

    /// What every impl of `trait_` a held type takes binds `name` to.
    fn bound_as(&self, trait_: DefId, name: &str) -> Vec<TypeId> {
        (self.impls.iter())
            .filter(|(head, _)| head.is_none_or(|head| self.holds(head)))
            .flat_map(|(_, blocks)| blocks)
            .filter(|of| of.trait_ == trait_)
            .filter_map(|of| self.binding(of.block, name))
            .collect()
    }

    fn binding(&self, block: DefId, name: &str) -> Option<TypeId> {
        let sig = self.state.tysys.signatures.impl_sigs.get(&block)?;
        sig.associated_types.get(name).copied()
    }

    /// Hold `types` and every type each is built over.
    pub(super) fn hold(&mut self, types: &IndexSet<TypeId>) {
        let tysys = &self.state.tysys;
        let mut work: Vec<TypeId> = types.difference(&self.seen).copied().collect();
        let table = tysys.type_table.borrow();
        while let Some(id) = work.pop() {
            if !self.seen.insert(id) {
                continue;
            }
            table.any_constituent(id, &mut |part| {
                work.push(part);
                false
            });
            let head = match table.get(id) {
                ResolvedType::Primitive(primitive) => Head::Primitive(*primitive),
                ResolvedType::Struct {
                    def: StructDef::Anon(shape),
                    ..
                } => {
                    let fields = table.anon_struct_fields(*shape);
                    work.extend(fields.iter().map(|(_, ty)| *ty));
                    continue;
                }
                ResolvedType::AssocTypeProjection {
                    owning_trait,
                    assoc_name,
                    ..
                } => {
                    let names = self.projected.entry(*owning_trait).or_default();
                    if names.insert(assoc_name.clone()) {
                        work.extend(self.bound_as(*owning_trait, assoc_name));
                    }
                    continue;
                }
                ResolvedType::Newtype { def, base_type, .. } => {
                    work.push(*base_type);
                    Head::Decl(*def)
                }
                ResolvedType::Struct {
                    def: StructDef::Decl(def),
                    ..
                }
                | ResolvedType::Variant { def, .. }
                | ResolvedType::Enum { def }
                | ResolvedType::Flags { def }
                | ResolvedType::Resource { def, .. } => Head::Decl(*def),
                ResolvedType::Unit
                | ResolvedType::Never
                | ResolvedType::Ref(_)
                | ResolvedType::MutRef(_)
                | ResolvedType::Function { .. }
                | ResolvedType::TypeParam { .. }
                | ResolvedType::InferVar(_)
                | ResolvedType::TypePack { .. }
                | ResolvedType::PackVar { .. }
                | ResolvedType::PackElement { .. }
                | ResolvedType::AssocParam(_)
                | ResolvedType::Tuple(_)
                | ResolvedType::BuiltinArray(_)
                | ResolvedType::Unknown
                | ResolvedType::Error => continue,
            };
            if !self.heads.insert(head) {
                continue;
            }
            self.new.push(head);
            if let Head::Decl(def) = head {
                if let Some(info) = tysys.data.struct_fields.get(&def) {
                    work.extend(info.fields.iter().map(|(_, ty, _)| *ty));
                }
                if let Some(info) = tysys.data.variant_cases.get(&def) {
                    work.extend(info.cases.iter().map(|case| case.payload));
                }
            }
            work.extend(self.bound_for(head));
        }
    }
}
