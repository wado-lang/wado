//! Multi-module resolution orchestration, in two phases.
//! [`Elaborator::annotate_modules`] collects decl-level type information, interns
//! every declaration in the shared [`TypeTable`], and produces the
//! [`AnnotateState`] both the LSP and reify consume;
//! [`Elaborator::build_tir_from_state`] reads it back for one [`TirModule`] each.

use std::borrow::Cow;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use crate::hashmap::{IndexMap, IndexSet};

use crate::ast::{
    self, AstId, AstVisitor, Block, Expr, GenericParam, HandleClasses, Item, Module, Pattern, Stmt,
    Type, declared_handle_classes, declares_extern_handle, walk_expr, walk_stmt, walk_type,
    world_import_of,
};
use crate::bail_with;
use crate::builtin_registry::BuiltinRegistry;
use crate::compiler_host::{Code, CompilerHost, DiagnosticSpan};
use crate::compiler_item::CompilerItem;
use crate::component_model::CmInterfaceRegistry;
use crate::coverage::{CoverageMap, CoverageScope};
use crate::effect_check::OwnedEffectData;
use crate::logger::{Bail, Logger, ModuleDiag};
use crate::module_source::{ModuleSource, ModuleSourceInterner};
use crate::pgo::{Applied, MarkMap};
use crate::symbol::SymbolTable;
use crate::tir::{TirModule, TypeId};
use crate::type_table::TypeTable;
use crate::world_registry::WorldRegistry;

use super::declaration_attrs::internal_tag_faults;
use super::default_check::mismatched_defaults;
use super::method_lookup::ImplParamSlots;
use super::sem::decls::ModuleDecls;
use super::type_resolution::{DeclParams, slot_type_ids};
use super::types::{
    DataDecls, EnumInfo, FlagsInfo, GenericNewtypeInfo, ParamList, ParamSlot, RealTypeParams,
    ResourceInfo, StructFieldInfo, TypeError, TypeLookup, VariantCaseData, VariantInfo,
};
use super::tysys::TypeSystem;
use super::{AbstractSelectionCache, BodyFaults, Elaborator};
use crate::ast::UseItem;
use crate::compiler_item::{CompilerItemKind, Resolved};
use crate::component_model::SourceInterfaceBatch;
use crate::defs::{DefId, DefKind, DefTable};
use crate::dependency_snapshot;
use crate::elaborator::infer_hole::InferHoleTable;
use crate::elaborator::item::{
    register_enum_compiler_items, register_trait_compiler_item, register_tuple_compiler_item,
    register_type_compiler_item, register_variant_compiler_items,
};
use crate::elaborator::liveness::{CompilerNamed, Liveness, LivenessScope, References};
use crate::elaborator::reify::Reify;
use crate::elaborator::sem::{BodyKey, ModuleSemantics};
use crate::elaborator::solver_bridge::SolverBridge;
use crate::elaborator::trait_env::{
    ImplHeader, ImplTargetKey, TraitEnv, inherent_impl_overlaps, is_user_local,
    namespace_imports_of, written_arg_nodes, written_type_source,
};
use crate::elaborator::unchecked::{BodyFault, misplaced_unchecked};
use crate::elaborator::{
    build_func_index, collect_unavailable, liveness, scope, sig, transposition,
};
use crate::hashmap;
use crate::kiln::InvocationIndex;
use crate::module_path::resolve_import_with_invocations;
use crate::name::{
    FqTypeName, NEVER_TYPE_NAME, RefKind, SHARED_TYPE_NAME, UNIT_TYPE_NAME, contract_holder_name,
    namespace_member_alias, split_namespace_member,
};
use crate::primitive::PrimitiveType;
use crate::resolve::{Resolution, Resolutions, head_site};
use crate::semantics::Semantics;
use crate::signature_reach;
use crate::stdlib_snapshot::{
    Rehydrate, is_building, is_snapshot_kind, kept_by, rehydrate_tir_module, snapshot_sources,
};
use crate::symbol::SymbolKind;
use crate::tir::{StructDef, TirFunction, TraitRef};
use crate::token::Span;
use crate::unparse::unparse_type_into;
use crate::wit_consume::{
    exported_interfaces, imported_interfaces, module_demanded_imports, module_host_leaf_imports,
};

/// What every trait bound a module writes, wherever it stands, gets wrong: a
/// type argument past its trait's parameters, or an associated type its trait
/// does not declare or that takes parameters, which a family is until a
/// projection gives it some.
struct BoundBindingsChecked<'a> {
    resolutions: &'a Resolutions,
    trait_env: &'a TraitEnv,
    errors: Vec<TypeError>,
}

impl AstVisitor<'_> for BoundBindingsChecked<'_> {
    fn visit_trait_bounds(&mut self, bounds: &[ast::TraitBound]) {
        for bound in bounds {
            let Some(trait_) = self.resolutions.bound_decl(bound) else {
                continue;
            };
            if let Some(surplus) = self
                .trait_env
                .decl_header_of(&trait_)
                .and_then(|header| header.surplus_type_args(bound.type_args.len(), bound.span))
            {
                self.errors.push(surplus);
            }
            for binding in &bound.assoc_types {
                let declared = self
                    .trait_env
                    .trait_declaring_assoc_type(&trait_, &binding.name)
                    .and_then(|owner| self.trait_env.assoc_type_decl(&owner, &binding.name));
                match declared {
                    None => self.errors.push(TypeError::AssocTypeNotInTrait {
                        trait_name: bound.written_name(),
                        assoc_name: binding.name.clone(),
                        span: binding.span,
                    }),
                    Some(decl) if !decl.type_params.is_empty() => {
                        self.errors.push(TypeError::BoundBindsAssocFamily {
                            assoc_name: binding.name.clone(),
                            span: binding.span,
                        });
                    }
                    Some(_) => {}
                }
            }
        }
        ast::walk_trait_bounds(self, bounds);
    }
}

/// One `resource Child extends Parent` clause, held until every resource has
/// been collected: a parent may be declared after its child, or elsewhere.
struct PendingExtends {
    child: DefId,
    child_name: String,
    parent: Type,
    module: ModuleSource,
    span: Span,
}

/// An instance method a resource declares.
struct ResourceMethodName {
    name: String,
    span: Span,
    /// `#[unavailable]`: it takes the name back from the chain rather than
    /// giving it a second declaration.
    unavailable: bool,
}

/// Every resource's declared instance methods, by declaration.
type ResourceMethodNames = IndexMap<DefId, Vec<ResourceMethodName>>;

/// Resolve every `extends` clause and record the ones that hold.
/// See `docs/wep-2026-04-28-resource-inheritance.md`.
fn resolve_resource_extends<H: CompilerHost>(
    pending: &[PendingExtends],
    method_names: &ResourceMethodNames,
    resource_types: &IndexMap<DefId, ResourceInfo>,
    resolutions: &Resolutions,
    type_table: &RefCell<TypeTable>,
    logger: &Logger<'_, H>,
) {
    let reject = |clause: &PendingExtends, message: String| {
        let _ = logger.error_in(
            &clause.module,
            TypeError::ResourceExtends {
                message,
                span: clause.span,
            },
        );
    };

    let is_generic = |def: DefId| {
        resource_types
            .get(&def)
            .is_some_and(|info| !info.type_params.is_empty())
    };
    let mut links: IndexMap<DefId, DefId> = IndexMap::default();
    for clause in pending {
        let Some(site) = head_site(&clause.parent) else {
            reject(
                clause,
                format!(
                    "`{}` extends a shape that names no resource",
                    clause.child_name
                ),
            );
            continue;
        };
        let parent = match resolutions.get(site) {
            Resolution::Def(def) => def,
            Resolution::Binder(_) | Resolution::Projection(_) => {
                reject(
                    clause,
                    format!(
                        "`{}` extends a type parameter or an associated type; a parent must be a resource declaration",
                        clause.child_name
                    ),
                );
                continue;
            }
            Resolution::Unresolved => {
                let mut spelled = String::new();
                unparse_type_into(&clause.parent, &mut spelled);
                reject(
                    clause,
                    format!(
                        "`{}` extends `{spelled}`, which names nothing",
                        clause.child_name
                    ),
                );
                continue;
            }
        };
        let defs = resolutions.defs();
        // Keyed on the declaration, not the written shape: `Base` and
        // `Base<i32>` name one resource, and only it knows its arity.
        let child_is_generic = is_generic(clause.child);
        if child_is_generic || is_generic(parent) {
            let generic = if child_is_generic {
                clause.child_name.clone()
            } else {
                defs.name(parent).to_string()
            };
            reject(
                clause,
                format!("`{generic}` is generic; `extends` does not support generic resources yet"),
            );
            continue;
        }
        // The head is what names the parent, and `head_site` reaches it
        // through a reference and through a generic application — so the
        // shape around it has to be rejected here or it is silently dropped.
        if !matches!(clause.parent, Type::Named(_)) {
            reject(
                clause,
                format!(
                    "`{}` extends a shape that is not a plain resource name",
                    clause.child_name
                ),
            );
            continue;
        }
        if defs.kind(parent) != DefKind::Resource {
            reject(
                clause,
                format!(
                    "`{}` extends `{}`, which is not a resource",
                    clause.child_name,
                    defs.name(parent)
                ),
            );
            continue;
        }
        let tt = type_table.borrow();
        let child_is_unrestricted = tt.is_unrestricted_resource(clause.child);
        let parent_is_unrestricted = tt.is_unrestricted_resource(parent);
        drop(tt);
        if !child_is_unrestricted || !parent_is_unrestricted {
            let lacking = if child_is_unrestricted {
                defs.name(parent).to_string()
            } else {
                clause.child_name.clone()
            };
            reject(
                clause,
                format!(
                    "`extends` requires `#[cm(..., repr = \"externref\")]` on both resources; `{lacking}` does not declare it"
                ),
            );
            continue;
        }
        // Absent: the collect pass skipped a snapshot-served module, so with no
        // method names or arity the checks below would pass by default.
        if !method_names.contains_key(&parent) {
            reject(
                clause,
                format!(
                    "`{}` extends `{}`, which a prebuilt module declares; `extends` across that boundary is not supported yet",
                    clause.child_name,
                    defs.name(parent)
                ),
            );
            continue;
        }
        links.insert(clause.child, parent);
    }

    let mut committed: IndexMap<DefId, DefId> = IndexMap::default();
    for clause in pending {
        let Some(&parent) = links.get(&clause.child) else {
            continue;
        };
        if reaches(&links, parent, clause.child) {
            reject(
                clause,
                format!("`{}` extends itself through a cycle", clause.child_name),
            );
            continue;
        }
        type_table
            .borrow_mut()
            .set_resource_parent(clause.child, parent);
        committed.insert(clause.child, parent);
    }

    // Against the committed relation, not `links`: a link a cycle rejected is
    // still in there, and an ancestor reached only through one is inherited
    // from nowhere.
    for clause in pending {
        if let Some(&parent) = committed.get(&clause.child) {
            reject_overrides(
                clause,
                parent,
                method_names,
                resolutions,
                &committed,
                logger,
            );
        }
    }
    reject_misnumbered_classes(
        pending,
        &committed,
        resolutions,
        &type_table.borrow(),
        logger,
    );
}

/// A narrowing tests a handle's class against a range, so a child's range lies
/// inside its parent's, above the parent's own class, and apart from its siblings'.
fn reject_misnumbered_classes<H: CompilerHost>(
    pending: &[PendingExtends],
    committed: &IndexMap<DefId, DefId>,
    resolutions: &Resolutions,
    type_table: &TypeTable,
    logger: &Logger<'_, H>,
) {
    let defs = resolutions.defs();
    let mut numbered_children: IndexMap<DefId, Vec<(DefId, HandleClasses)>> = IndexMap::default();
    for clause in pending {
        let Some(&parent) = committed.get(&clause.child) else {
            continue;
        };
        let (child_name, parent_name) = (&clause.child_name, defs.name(parent));
        let message = match (
            type_table.handle_classes(clause.child),
            type_table.handle_classes(parent),
        ) {
            (None, None) => continue,
            (None, Some(_)) => format!(
                "`{child_name}` declares no `classes`, but `{parent_name}`, which it extends, does"
            ),
            (Some(_), None) => format!(
                "`{child_name}` declares `classes`, but `{parent_name}`, which it extends, does not"
            ),
            (Some(own), Some(outer)) if !outer.encloses(own) => format!(
                "`{child_name}` numbers classes {own}, which do not lie past `{parent_name}`'s own class {} inside its {outer}",
                outer.lo
            ),
            (Some(own), Some(_)) => {
                let siblings = numbered_children.entry(parent).or_default();
                let overlapped = siblings
                    .iter()
                    .find(|(_, theirs)| theirs.overlaps(own))
                    .copied();
                siblings.push((clause.child, own));
                let Some((sibling, theirs)) = overlapped else {
                    continue;
                };
                format!(
                    "`{child_name}` numbers classes {own}, which overlap `{}`'s {theirs} under `{parent_name}`",
                    defs.name(sibling)
                )
            }
        };
        let _ = logger.error_in(
            &clause.module,
            TypeError::ResourceClasses {
                message,
                span: clause.span,
            },
        );
    }
}

/// The newtypes of `newtypes` whose base names them again, directly or
/// through other newtypes of it. A newtype is erased to its base, so one its
/// own base names anywhere, as `Option<N>` does for `N`, erases to a type
/// without end. Every member of a cycle is in `members`, and each cycle is in
/// `errors` once, at its first-declared member.
#[derive(Default)]
pub(super) struct CircularNewtypes {
    pub(super) members: IndexSet<DefId>,
    pub(super) errors: Vec<(DefId, TypeError)>,
}

impl CircularNewtypes {
    /// Judged among the newtypes of `items`. A base names what an application
    /// in it leaves to its declaration's defaults too: `B<i32>` under
    /// `type B<T, U = A>` is `B<i32, A>`.
    pub(super) fn of<'i>(
        items: impl IntoIterator<Item = &'i Item>,
        resolutions: &Resolutions,
    ) -> Self {
        let items: Vec<&Item> = items.into_iter().collect();
        let newtypes: IndexMap<DefId, &ast::Newtype> = items
            .iter()
            .filter_map(|item| match item {
                Item::Newtype(decl) => Some((resolutions.defs().def_at(decl.id), decl)),
                _ => None,
            })
            .collect();
        let type_params: IndexMap<DefId, Vec<&GenericParam>> = items
            .iter()
            .filter_map(|item| {
                let params: &[GenericParam] = match item {
                    Item::Resource(decl) => &decl.type_params,
                    _ => item.type_decl()?.type_params,
                };
                let real = RealTypeParams::borrowed(params);
                Some((resolutions.defs().def_at(item.id()), real))
            })
            .collect();
        struct Named<'r, 'i> {
            resolutions: &'r Resolutions,
            type_params: &'r IndexMap<DefId, Vec<&'i GenericParam>>,
            /// The applications whose omitted defaults this walk has entered,
            /// by declaration and the count of arguments written.
            expanded: IndexSet<(DefId, usize)>,
            found: Vec<DefId>,
        }
        impl<'i> AstVisitor<'i> for Named<'_, 'i> {
            fn visit_id(&mut self, id: AstId, _span: Span) {
                self.found.extend(self.resolutions.declared(id));
            }

            fn visit_type(&mut self, ty: &'i Type) {
                walk_type(self, ty);
                let (site, given) = match ty {
                    Type::Named(named) => (named.id, 0),
                    Type::Generic(generic) => (generic.id, generic.args.len()),
                    Type::NamespacedGeneric(generic) => (generic.id, generic.args.len()),
                    _ => return,
                };
                let Some(target) = self.resolutions.declared(site) else {
                    return;
                };
                let type_params = self.type_params;
                let Some(params) = type_params.get(&target) else {
                    return;
                };
                if !self.expanded.insert((target, given)) {
                    return;
                }
                for default in params.iter().skip(given).filter_map(|p| p.default.as_ref()) {
                    self.visit_type(default);
                }
            }
        }
        let named: IndexMap<DefId, Vec<DefId>> = newtypes
            .iter()
            .map(|(def, decl)| {
                let mut walk = Named {
                    resolutions,
                    type_params: &type_params,
                    expanded: IndexSet::default(),
                    found: Vec::new(),
                };
                walk.visit_type(&decl.ty);
                walk.found.retain(|named| newtypes.contains_key(named));
                (*def, walk.found)
            })
            .collect();
        let mut circular = Self::default();
        for (index, (start, decl)) in newtypes.iter().enumerate() {
            let Some(path) = cycle_through(&named, *start) else {
                continue;
            };
            circular.members.insert(*start);
            let first_on_it = path
                .iter()
                .all(|def| newtypes.get_index_of(def).is_some_and(|i| i >= index));
            if first_on_it {
                let chain = path
                    .iter()
                    .chain([start])
                    .map(|def| newtypes[def].name.clone())
                    .collect();
                circular.errors.push((
                    *start,
                    TypeError::CircularNewtype {
                        name: decl.name.clone(),
                        chain,
                        span: decl.name_span,
                    },
                ));
            }
        }
        circular
    }
}

/// The struct and variant declarations of `items` that `expanding` holds, as
/// [`super::tysys::TypeSystem::expanding_decls`] answers, each with the error
/// refusing it.
pub(super) fn refused_expanding<'i>(
    items: impl IntoIterator<Item = &'i Item>,
    expanding: &IndexSet<DefId>,
    def_at: impl Fn(AstId) -> DefId,
) -> Vec<(DefId, TypeError)> {
    items
        .into_iter()
        .filter_map(|item| match item {
            Item::Struct(decl) => Some((decl.id, &decl.name, decl.span)),
            Item::Variant(decl) => Some((decl.id, &decl.name, decl.span)),
            _ => None,
        })
        .map(|(id, name, span)| (def_at(id), name, span))
        .filter(|(def, _, _)| expanding.contains(def))
        .map(|(def, name, span)| {
            let error = TypeError::ExpandingRecursion {
                name: name.clone(),
                span,
            };
            (def, error)
        })
        .collect()
}

/// The shortest path from `start` through what each newtype names back to
/// `start`, from `start` to the last newtype before it returns.
fn cycle_through(named: &IndexMap<DefId, Vec<DefId>>, start: DefId) -> Option<Vec<DefId>> {
    let mut reached_from: IndexMap<DefId, DefId> = IndexMap::default();
    let mut queue = std::collections::VecDeque::from([start]);
    while let Some(at) = queue.pop_front() {
        for &next in &named[&at] {
            if next == start {
                let mut path = vec![at];
                while let Some(&from) = reached_from.get(path.last().expect("seeded")) {
                    path.push(from);
                }
                path.reverse();
                return Some(path);
            }
            if !reached_from.contains_key(&next) {
                reached_from.insert(next, at);
                queue.push_back(next);
            }
        }
    }
    None
}

/// A child may not redeclare a method an ancestor declares: one name must
/// reach one declaration. An `#[unavailable]` one declares none.
fn reject_overrides<H: CompilerHost>(
    clause: &PendingExtends,
    parent: DefId,
    method_names: &ResourceMethodNames,
    resolutions: &Resolutions,
    committed: &IndexMap<DefId, DefId>,
    logger: &Logger<'_, H>,
) {
    let own = method_names
        .get(&clause.child)
        .map_or(&[][..], Vec::as_slice);
    let mut ancestor = Some(parent);
    while let Some(current) = ancestor {
        let inherited = method_names.get(&current).map_or(&[][..], Vec::as_slice);
        for ResourceMethodName { name, span, .. } in own.iter().filter(|m| !m.unavailable) {
            if inherited.iter().any(|other| other.name == *name) {
                let _ = logger.error_in(
                    &clause.module,
                    TypeError::ResourceExtends {
                        message: format!(
                            "`{}` redeclares `{name}`, which it inherits from `{}`",
                            clause.child_name,
                            resolutions.defs().name(current)
                        ),
                        span: *span,
                    },
                );
            }
        }
        ancestor = committed.get(&current).copied();
    }
}

/// A child may not declare a constant under a name an ancestor declares one
/// under, for the reason [`reject_overrides`] gives for a method.
fn reject_constant_overrides<H: CompilerHost>(
    signatures: &sig::Signatures,
    tysys: &TypeSystem,
    logger: &Logger<'_, H>,
) {
    let type_table = tysys.type_table.borrow();
    let defs = tysys.resolutions.defs();
    for ((owner, name), constant) in &signatures.associated_constants {
        let ancestors = type_table.resource_chain(*owner).skip(1);
        if let Some((ancestor, _)) = signatures.inherited_constant(ancestors, name) {
            let _ = logger.error_in(
                &constant.module,
                TypeError::ResourceExtends {
                    message: format!(
                        "`{}` redeclares the constant `{name}`, which it inherits from `{}`",
                        defs.name(*owner),
                        defs.name(ancestor)
                    ),
                    span: constant.name_span,
                },
            );
        }
    }
}

/// Whether `target` is `from` or lies on its parent chain.
fn reaches(links: &IndexMap<DefId, DefId>, from: DefId, target: DefId) -> bool {
    let mut seen: Vec<DefId> = Vec::new();
    let mut current = from;
    loop {
        if current == target {
            return true;
        }
        if seen.contains(&current) {
            return false;
        }
        seen.push(current);
        match links.get(&current) {
            Some(&next) => current = next,
            None => return false,
        }
    }
}

/// Analysis state produced by [`Elaborator::annotate_modules`] and consumed by
/// [`Elaborator::build_tir_from_state`]. The [`TypeSystem`] internals are
/// reference-counted so per-module elaborators clone them cheaply, and the
/// [`TypeTable`] stays behind `Rc<RefCell<…>>` because lowering interns into it.
pub(crate) struct AnnotateState {
    /// Pipeline-wide type knowledge: the type arena, decl-interned type
    /// tables, registries, included-files map, and read-only caches
    /// built once at annotate time. See [`TypeSystem`].
    pub(crate) tysys: TypeSystem,
    /// Component-Model world specifications. Built by the same
    /// [`CmInterfaceRegistry::build_from_stdlib`] call that populates
    /// [`TypeSystem::cm_interface_registry`], but lives here rather than on
    /// `TypeSystem`: the elaborator never asks "what does world X
    /// export?" — only post-elaborator stages (link, synthesis, DCE,
    /// world-existence validation in [`crate::lib`]) do. Keeping it on
    /// the driver state respects the `TypeSystem` membership rule
    /// ("would this fit the type system itself?" — see
    /// [`super::tysys`] module docs).
    pub(crate) world_registry: std::sync::Arc<WorldRegistry>,
    /// Topological order of modules; the per-module body walk in
    /// [`Elaborator::build_tir_from_state`] visits sources in this order
    /// so a `TirModule`'s position in the result map matches the
    /// dependency order downstream phases expect.
    pub(crate) sorted_sources: Vec<ModuleSource>,
    /// Per-module semantic facts, one entry per loaded module: a module served
    /// from the snapshot shares the snapshot's, and the rest are filled
    /// by the passes in [`Elaborator::build_tir_from_state`]. A pass takes its
    /// module's entry out and owns it, so its `&mut` access stays disjoint and
    /// needs no shared-mutability plumbing.
    pub(crate) module_semantics: IndexMap<ModuleSource, Rc<ModuleSemantics>>,
    /// Kiln invocation redirects consulted by `resolve_import` call sites
    /// when walking `use` declarations. Populated from [`crate::loader::LoadResult`].
    pub(crate) invocations: Rc<InvocationIndex>,
    /// `ModuleSource` interner shared across phases. `Rc<RefCell<>>` so
    /// `&self` elaborator methods can `borrow_mut()` it when constructing
    /// new module sources during name resolution.
    pub(crate) interner: Rc<RefCell<ModuleSourceInterner>>,
    /// [`Elaborator::abstract_selections`] by default body. A selection is the
    /// body's own, so every module with an impl inheriting it shares one walk.
    pub(crate) abstract_selections: Rc<RefCell<AbstractSelectionCache>>,
    /// [`transposition::transpositions`] of every module, computed before the
    /// body walks. One set, so a default body lowers alike in each module
    /// that walks it.
    pub(super) transpositions: Rc<IndexMap<AstId, transposition::Clean>>,
    /// What the effect check reads of the declarations, built once every
    /// module's declarations resolve, so a body walk can work out what a
    /// closure literal performs. `None` until then.
    pub(super) effect_decls: Option<Rc<OwnedEffectData>>,
    /// Source-level liveness computed between `annotate_bodies` and `reify`
    /// in [`Self::build_tir_from_state`]. Empty until that runs; consumed by
    /// the prune after reify and the unused-diagnostics emitter.
    pub(crate) liveness: Liveness,
    /// The coverage plan reify instruments with, planned in
    /// [`Self::build_tir_from_state`] once the bodies' callees resolve.
    pub(crate) coverage: Option<CoverageMap>,
    /// Where the profile marks code rare, applied alongside the coverage plan.
    pub(crate) marks: Option<MarkMap>,
}

impl AnnotateState {
    /// What the phases after the elaborator read, the rest dropped here: a
    /// partly moved state keeps the per-module annotations to the end of the
    /// compile, through its peak.
    pub(crate) fn into_parts(self) -> (TypeSystem, std::sync::Arc<WorldRegistry>) {
        (self.tysys, self.world_registry)
    }
}

/// The passes of [`Elaborator::annotate_modules`] that collect and check the
/// program's declarations, over what they all read.
struct DeclPasses<'p, 'a, H: CompilerHost> {
    modules: &'p IndexMap<ModuleSource, Module>,
    /// The modules the snapshot serves. A collection pass skips these: their
    /// decl info is already present in the seeded maps.
    served: &'p IndexSet<ModuleSource>,
    type_table: &'p Rc<RefCell<TypeTable>>,
    resolutions: &'p Resolutions,
    trait_env: &'p TraitEnv,
    interner: &'p RefCell<ModuleSourceInterner>,
    entry_module_source: &'p ModuleSource,
    invocations: &'p InvocationIndex,
    logger: &'a Logger<'a, H>,
}

impl<H: CompilerHost> DeclPasses<'_, '_, H> {
    /// Declares every struct, variant, enum and resource by name, its members
    /// still unresolved, so that a member's type may refer forward. Answers
    /// each resource's `extends` clause and instance method names, for
    /// [`resolve_resource_extends`].
    fn declare_nominal_types(
        &self,
        data: &mut DataDecls,
    ) -> (Vec<PendingExtends>, ResourceMethodNames) {
        let Self {
            modules,
            served,
            type_table,
            resolutions,
            logger,
            ..
        } = *self;
        let mut pending_extends: Vec<PendingExtends> = Vec::new();
        let mut resource_method_names: ResourceMethodNames = IndexMap::default();

        for (module_source, module) in modules {
            if served.contains(module_source) {
                // Already covered by the snapshot seed above.
                continue;
            }
            for item in &module.items {
                match item {
                    Item::Struct(struct_decl) => {
                        if struct_decl.is_affine {
                            type_table
                                .borrow_mut()
                                .mark_affine_decl(resolutions.defs().def_at(struct_decl.id));
                        }
                        // Unresolved until the second sub-pass; the name is what is needed now.
                        data.struct_fields.insert(
                            resolutions.defs().def_at(struct_decl.id),
                            StructFieldInfo::of_decl(
                                module_source.clone(),
                                struct_decl,
                                Vec::new(),
                                Vec::new(),
                            ),
                        );
                        register_type_compiler_item(
                            type_table,
                            CompilerItemKind::Struct,
                            &struct_decl.attrs,
                            struct_decl.id,
                            &struct_decl.name,
                            module_source,
                            struct_decl.span,
                            logger,
                        );
                    }
                    Item::Variant(variant_decl) => {
                        if variant_decl.is_affine {
                            type_table
                                .borrow_mut()
                                .mark_affine_decl(resolutions.defs().def_at(variant_decl.id));
                        }
                        // Insert with empty cases first - will be populated in second sub-pass
                        data.variant_cases.insert(
                            resolutions.defs().def_at(variant_decl.id),
                            VariantInfo::of_decl(
                                module_source.clone(),
                                variant_decl,
                                Vec::new(),
                                Vec::new(),
                            ),
                        );
                        register_variant_compiler_items(
                            type_table,
                            variant_decl,
                            module_source,
                            logger,
                        );
                    }
                    Item::Enum(enum_decl) => {
                        data.enum_cases.insert(
                            resolutions.defs().def_at(enum_decl.id),
                            EnumInfo::of_decl(module_source.clone(), enum_decl),
                        );
                        register_enum_compiler_items(type_table, enum_decl, module_source, logger);
                    }
                    Item::Resource(resource_decl) => {
                        let def = resolutions.defs().def_at(resource_decl.id);
                        data.resource_types.insert(
                            def,
                            ResourceInfo {
                                name: resource_decl.name.clone(),
                                defined_at: resource_decl.id,
                                type_params: RealTypeParams::of(&resource_decl.type_params),
                            },
                        );
                        if declares_extern_handle(&resource_decl.attrs) {
                            type_table.borrow_mut().mark_unrestricted_resource(
                                def,
                                declared_handle_classes(&resource_decl.attrs),
                            );
                        } else if !resource_decl.has_host() {
                            type_table
                                .borrow_mut()
                                .mark_hostless_resource(def, resource_decl.droppable());
                        }
                        // A static is not inherited, so it shadows nothing.
                        resource_method_names.insert(
                            def,
                            resource_decl
                                .methods
                                .iter()
                                .filter(|m| {
                                    m.params.iter().any(|p| p.self_kind != ast::SelfKind::None)
                                })
                                .map(|m| ResourceMethodName {
                                    name: m.name.clone(),
                                    span: m.span,
                                    unavailable: m.unavailable_attr().is_some(),
                                })
                                .collect(),
                        );
                        if let Some(parent) = &resource_decl.parent {
                            pending_extends.push(PendingExtends {
                                child: def,
                                child_name: resource_decl.name.clone(),
                                parent: parent.clone(),
                                module: module_source.clone(),
                                span: resource_decl.span,
                            });
                        }
                        register_type_compiler_item(
                            type_table,
                            CompilerItemKind::Resource,
                            &resource_decl.attrs,
                            resource_decl.id,
                            &resource_decl.name,
                            module_source,
                            resource_decl.span,
                            logger,
                        );
                    }
                    Item::Trait(trait_decl) => {
                        register_trait_compiler_item(
                            type_table,
                            &trait_decl.attrs,
                            trait_decl.id,
                            &trait_decl.name,
                            &trait_decl.methods,
                            &trait_decl.associated_types,
                            module_source,
                            trait_decl.span,
                            logger,
                        );
                    }
                    Item::TupleTypeDecl(decl) => {
                        register_tuple_compiler_item(
                            type_table,
                            &decl.attrs,
                            decl.id,
                            module_source,
                            decl.span,
                            logger,
                        );
                    }
                    Item::BuiltinTypeDecl(decl) => {
                        register_type_compiler_item(
                            type_table,
                            CompilerItemKind::BuiltinType,
                            &decl.attrs,
                            decl.id,
                            &decl.name,
                            module_source,
                            decl.span,
                            logger,
                        );
                    }
                    Item::Newtype(decl) => {
                        register_type_compiler_item(
                            type_table,
                            CompilerItemKind::Newtype,
                            &decl.attrs,
                            decl.id,
                            &decl.name,
                            module_source,
                            decl.span,
                            logger,
                        );
                    }
                    _ => {}
                }
            }
        }
        (pending_extends, resource_method_names)
    }

    /// Resolves every newtype's base, before any struct field is resolved.
    /// Unlike structs and variants, newtypes are not declared by
    /// [`Self::declare_nominal_types`], so a field referencing one from a
    /// module processed later would resolve to `unknown`. Newtype bases name
    /// primitives or structs, already declared; a cross-module
    /// newtype→newtype chain resolves by repeating to a fixpoint.
    fn resolve_newtype_bases_to_fixpoint(&self, data: &mut DataDecls) {
        let Self {
            modules,
            served,
            type_table,
            resolutions,
            trait_env,
            interner,
            entry_module_source,
            invocations,
            ..
        } = *self;
        // The collection passes run ahead of any walk, so no walk adds to them.
        let no_walk = ModuleDecls::default();
        loop {
            let mut newly_resolved = false;
            for (module_source, module) in modules {
                if served.contains(module_source) {
                    continue;
                }
                let namespace_imports = namespace_imports_of(
                    &mut interner.borrow_mut(),
                    module,
                    module_source,
                    Some(entry_module_source),
                    invocations,
                );
                for item in &module.items {
                    let Item::Newtype(newtype_decl) = item else {
                        continue;
                    };
                    // One lookup for both branches: each records its progress
                    // under this identity, and `newly_resolved` claims progress
                    // was made. Reading it per branch let the generic arm claim
                    // progress it had not recorded, which is a loop that never
                    // converges rather than a missing entry.
                    let def = resolutions.defs().def_at(newtype_decl.id);
                    let base = data.newtype_base(def, newtype_decl);
                    if newtype_decl.type_params.is_empty() {
                        // Skip if already resolved (fixpoint convergence).
                        if data.newtypes.contains_key(&def) {
                            continue;
                        }
                        let lookup = TypeLookup {
                            resolutions,
                            namespace_imports: &namespace_imports,
                            program: data,
                            walk: &no_walk,
                            decls: trait_env,
                        };
                        let base_type_id = lookup.resolve(&base, &mut type_table.borrow_mut());
                        data.declare_newtype(type_table, def, newtype_decl.id, base_type_id);
                        newly_resolved = true;
                    } else if !data.generic_newtypes.contains_key(&def) {
                        data.generic_newtypes
                            .insert(def, GenericNewtypeInfo::of_decl(newtype_decl, base));
                        newly_resolved = true;
                    }
                }
            }
            if !newly_resolved {
                break;
            }
        }
    }

    /// Resolves the members [`Self::declare_nominal_types`] left open: struct
    /// fields, variant payloads, flags, and the newtypes not yet declared.
    /// Each module's lookup goes directly through the in-progress shared
    /// tables via [`TypeLookup`] — no per-module flat-map cloning.
    fn resolve_declared_members(&self, data: &mut DataDecls) -> Result<(), Bail> {
        let Self {
            modules,
            served,
            type_table,
            resolutions,
            trait_env,
            interner,
            entry_module_source,
            invocations,
            logger,
        } = *self;
        // The collection passes run ahead of any walk, so no walk adds to them.
        let no_walk = ModuleDecls::default();
        for (module_source, module) in modules {
            if served.contains(module_source) {
                // Served fields are already resolved in the seeded maps.
                continue;
            }
            let namespace_imports = namespace_imports_of(
                &mut interner.borrow_mut(),
                module,
                module_source,
                Some(entry_module_source),
                invocations,
            );

            for item in &module.items {
                // Rebuilt per item: the tables it borrows grow between items.
                let lookup = TypeLookup {
                    resolutions,
                    namespace_imports: &namespace_imports,
                    program: data,
                    walk: &no_walk,
                    decls: trait_env,
                };
                match item {
                    Item::Struct(struct_decl) => {
                        let def = resolutions.defs().def_at(struct_decl.id);
                        let struct_slots = ParamSlot::list(&struct_decl.type_params);
                        let frame = DeclParams {
                            owner: def,
                            slots: &struct_slots,
                        };
                        let fields = struct_decl
                            .fields
                            .iter()
                            .map(|field| {
                                let type_id = lookup.resolve_in(
                                    &field.ty,
                                    &mut type_table.borrow_mut(),
                                    Some(frame),
                                );
                                (field.name.clone(), type_id, field.visibility)
                            })
                            .collect();
                        // In declaration order, so `infer_struct_type_args` can fill a
                        // phantom parameter no field mentions (`D` in `DirMap<D, V>`).
                        let type_param_type_ids =
                            slot_type_ids(def, &struct_slots, &mut type_table.borrow_mut());
                        let info = data
                            .struct_fields
                            .get_mut(&def)
                            .expect("the first sub-pass declared every struct");
                        info.fields = fields;
                        info.type_param_type_ids = type_param_type_ids;
                    }
                    // The pre-pass already recorded every generic newtype whole.
                    Item::Newtype(newtype_decl) if newtype_decl.type_params.is_empty() => {
                        let def = resolutions.defs().def_at(newtype_decl.id);
                        let base_type_id = lookup.resolve(
                            &lookup.program.newtype_base(def, newtype_decl),
                            &mut type_table.borrow_mut(),
                        );
                        data.declare_newtype(type_table, def, newtype_decl.id, base_type_id);
                    }
                    Item::Variant(variant_decl) => {
                        let def = resolutions.defs().def_at(variant_decl.id);
                        let variant_slots = ParamSlot::list(&variant_decl.type_params);
                        let frame = DeclParams {
                            owner: def,
                            slots: &variant_slots,
                        };
                        let cases = VariantCaseData::collect(variant_decl, |payload_ty| {
                            lookup.resolve_in(payload_ty, &mut type_table.borrow_mut(), Some(frame))
                        });
                        let type_param_type_ids =
                            slot_type_ids(def, &variant_slots, &mut type_table.borrow_mut());
                        data.variant_cases.insert(
                            def,
                            VariantInfo::of_decl(
                                module_source.clone(),
                                variant_decl,
                                cases,
                                type_param_type_ids,
                            ),
                        );
                    }
                    Item::Flags(flags_decl) => {
                        if flags_decl.flags.len() > FlagsInfo::MAX_MEMBERS {
                            logger.error_in(
                                module_source,
                                TypeError::FlagsTooManyMembers {
                                    name: flags_decl.name.clone(),
                                    count: flags_decl.flags.len(),
                                    span: flags_decl.name_span,
                                },
                            )?;
                        }
                        let def = resolutions.defs().def_at(flags_decl.id);
                        data.declare_flags(type_table, def, module_source.clone(), flags_decl);
                    }
                    _ => {}
                }
            }
        }
        Ok(())
    }

    /// Reports each user impl of a trait only the compiler implements.
    fn report_impls_of_sealed_traits(&self) {
        let Self {
            type_table,
            resolutions,
            trait_env,
            logger,
            ..
        } = *self;
        for sealed_item in CompilerItem::REFLECT_KINDS.into_iter().chain([
            CompilerItem::Member,
            CompilerItem::Ref,
            CompilerItem::RefMut,
            CompilerItem::Resource,
            CompilerItem::AffineResource,
            CompilerItem::ExternHandle,
            CompilerItem::AnyBits,
            CompilerItem::Waitable,
        ]) {
            let Some(sealed) = type_table.borrow().compiler_items().trait_def(sealed_item) else {
                continue;
            };
            let sealed_name = resolutions.defs().name(sealed).to_string();
            for header in trait_env.impl_headers.values() {
                if !is_user_local(&header.module) || header.written_out {
                    continue;
                }
                if header.trait_def() == Some(sealed) {
                    let _ = logger.error_in(
                        &header.module,
                        TypeError::SealedTraitImpl {
                            trait_name: sealed_name.clone(),
                            derived_by_marker: sealed_item == CompilerItem::Waitable,
                            span: header.span,
                        },
                    );
                }
            }
        }
    }

    /// Reports each operator impl written outside the prelude that gives a
    /// reference an operator: one for `&T` or `&mut T`, since the prelude's
    /// blanket impls are the only operators a reference has, and one taking a
    /// reference or a `Shared<T>` as its operand, since a reference or a cell
    /// paired with a value has none. The orphan rule already refuses one for
    /// `Shared<T>`.
    fn report_operator_impls_on_references(&self) {
        let Self {
            type_table,
            resolutions,
            trait_env,
            logger,
            ..
        } = *self;
        let operators: Vec<DefId> = {
            let table = type_table.borrow();
            [CompilerItem::Eq, CompilerItem::Ord]
                .into_iter()
                .chain(CompilerItem::OPERATORS)
                .filter_map(|item| table.compiler_items().trait_def(item))
                .collect()
        };
        let shared = FqTypeName::builtin(SHARED_TYPE_NAME);
        for header in trait_env.impl_headers.values() {
            if header.module.is_prelude() {
                continue;
            }
            let Some(trait_) = header.trait_def().filter(|t| operators.contains(t)) else {
                continue;
            };
            let trait_name = resolutions.defs().name(trait_).to_string();
            let error = if header.target.ref_kind().is_some() {
                TypeError::OperatorImplOnReference {
                    trait_name,
                    target: written_type_source(&header.ty),
                    span: header.span,
                }
            } else if let Some(written) = header.trait_.as_ref().filter(|written| {
                written
                    .arg_ids
                    .iter()
                    .any(|arg| !arg.references().is_empty() || arg.head_only() == shared)
            }) {
                TypeError::OperatorImplWithReferenceOperand {
                    trait_ref: written_type_source(&written.ty),
                    span: header.span,
                }
            } else {
                continue;
            };
            let _ = logger.error_in(&header.module, error);
        }
    }

    /// Reports each bound whose associated-type binding is invalid. A bound
    /// binding one (`I: Iterator<Item = u8>`) names one its trait declares,
    /// and one taking no parameters: a family is no type until a projection
    /// gives it arguments, so nothing could hold it.
    fn report_invalid_assoc_type_bindings(&self) {
        let Self {
            modules,
            resolutions,
            trait_env,
            logger,
            ..
        } = *self;
        for (module_source, module) in modules {
            if !is_user_local(module_source) {
                continue;
            }
            let mut checked = BoundBindingsChecked {
                resolutions,
                trait_env,
                errors: Vec::new(),
            };
            for item in &module.items {
                checked.visit_item(item);
            }
            for error in checked.errors {
                let _ = logger.error_in(module_source, error);
            }
        }
    }

    /// Reports each user impl that disagrees with its trait. Nothing
    /// downstream rejects one: an unbound associated type reaches codegen
    /// unsubstituted, a wrong arity only fails Wasm validation.
    ///
    /// The trait is the one the impl's header resolved to, so a module
    /// implementing its own `Encode` is never checked against another's.
    fn report_impls_disagreeing_with_trait(&self) {
        let Self {
            resolutions,
            trait_env,
            logger,
            ..
        } = *self;
        for header in trait_env.impl_headers.values() {
            if !is_user_local(&header.module) {
                continue;
            }
            let Some(decl_key) = header.trait_def() else {
                continue;
            };
            let defs = resolutions.defs();
            if defs.kind(decl_key).is_effect() {
                let operations = defs.members(decl_key);
                for method in &header.methods {
                    if operations.iter().all(|&op| defs.name(op) != method.name) {
                        let _ = logger.error_in(
                            &header.module,
                            TypeError::HandlerMethodNotAnOperation {
                                effect_name: defs.name(decl_key).to_string(),
                                method_name: method.name.clone(),
                                span: method.name_span,
                            },
                        );
                    }
                }
                continue;
            }
            let Some(decl) = trait_env.decl_header_of(&decl_key) else {
                continue;
            };
            if let Some(trait_ty) = header.trait_ty()
                && let Some(surplus) =
                    decl.surplus_type_args(written_arg_nodes(trait_ty).len(), trait_ty.span())
            {
                let _ = logger.error_in(&header.module, surplus);
            }
            // A derivation request asks for an impl rather than writing one, so
            // it has no members to compare.
            if header.is_synthesize_request {
                debug_assert!(header.associated_types.is_empty() && header.methods.is_empty());
                continue;
            }
            for declared in &decl.assoc_types {
                if header
                    .associated_types
                    .iter()
                    .all(|bound| bound.name != declared.name)
                {
                    let _ = logger.error_in(
                        &header.module,
                        TypeError::ImplMissingAssocType {
                            trait_name: decl.name.clone(),
                            assoc_name: declared.name.clone(),
                            span: header.span,
                        },
                    );
                }
            }
            // A supertrait's associated type belongs to the impl answering
            // `T: Super`, so binding it here would record it where no
            // projection reads it (WEP 2026-07-27).
            for binding in &header.associated_types {
                if !trait_env.declares_assoc_type(&decl_key, &binding.name) {
                    let _ = logger.error_in(
                        &header.module,
                        TypeError::AssocTypeNotInTrait {
                            trait_name: decl.name.clone(),
                            assoc_name: binding.name.clone(),
                            span: binding.span,
                        },
                    );
                }
            }
            for required in decl.methods.iter().filter(|m| m.is_required()) {
                if header.methods.iter().all(|m| m.name != required.name) {
                    let _ = logger.error_in(
                        &header.module,
                        TypeError::ImplMissingMethod {
                            trait_name: decl.name.clone(),
                            method_name: required.name.clone(),
                            span: header.span,
                        },
                    );
                }
            }
            for method in &header.methods {
                // An impl may declare a method the trait does not: a helper its
                // own bodies call on `self` (WEP 2026-09-01).
                let Some(declared) = decl.methods.iter().find(|m| m.name == method.name) else {
                    continue;
                };
                if let Some(span) = method.contract {
                    let holder = contract_holder_name(&method.name);
                    if decl.methods.iter().any(|m| m.name == holder) {
                        let _ = logger.error_in(
                            &header.module,
                            TypeError::ImplContractUnderTraitContract { span },
                        );
                    }
                }
                // `with _` mints a parameter the source never wrote, and the
                // trait head mints its own, so only written ones are compared.
                for (list, expected, found) in [
                    (ParamList::Value, declared.param_count, method.param_count),
                    (
                        ParamList::Type,
                        ast::written_params(&declared.type_params).count(),
                        ast::written_params(&method.type_params).count(),
                    ),
                ] {
                    if expected != found {
                        let _ = logger.error_in(
                            &header.module,
                            TypeError::TraitMethodArityMismatch {
                                trait_name: decl.name.clone(),
                                method_name: method.name.clone(),
                                list,
                                expected,
                                found,
                                span: method.name_span,
                            },
                        );
                    }
                }
                // Parameters pair by position only where the lists agree.
                let arity_agrees = ast::written_params(&declared.type_params).count()
                    == ast::written_params(&method.type_params).count();
                let unmarked = ast::written_params(&declared.type_params)
                    .zip(ast::written_params(&method.type_params))
                    .filter(|(declared, written)| {
                        arity_agrees && declared.is_affine && !written.is_affine
                    });
                for (declared, written) in unmarked {
                    let _ = logger.error_in(
                        &header.module,
                        TypeError::AffineImplParamUnmarked {
                            trait_name: decl.name.clone(),
                            method_name: method.name.clone(),
                            param_name: written.name.clone(),
                            declared_name: declared.name.clone(),
                            span: written.name_span,
                        },
                    );
                }
                // The receiver counts as much as the parameters, since no call
                // site writes one the trait did not declare.
                if declared.has_receiver != method.has_receiver {
                    let _ = logger.error_in(
                        &header.module,
                        TypeError::TraitMethodReceiverMismatch {
                            trait_name: decl.name.clone(),
                            method_name: method.name.clone(),
                            expected: declared.has_receiver,
                            found: method.has_receiver,
                            span: method.name_span,
                        },
                    );
                }
            }
        }
    }
}

impl<'a, H: CompilerHost> Elaborator<'a, H> {
    /// Annotate phase: collect decl-level type information and intern every
    /// declaration in the shared [`TypeTable`]. Produces an [`AnnotateState`]
    /// that downstream phases (reify, LSP queries) consume read-mostly
    /// via `Rc`.
    pub(crate) fn annotate_modules(
        symbols: &'a SymbolTable,
        modules: &'a IndexMap<ModuleSource, Module>,
        entry_module_source: &ModuleSource,
        logger: &'a Logger<'a, H>,
        included_files: Rc<IndexMap<[String; 2], Vec<u8>>>,
        invocations: InvocationIndex,
        interner: Rc<RefCell<ModuleSourceInterner>>,
        cm_source_interfaces: &SourceInterfaceBatch,
        snapshot: Option<&Semantics>,
    ) -> Result<AnnotateState, Bail> {
        let invocations = Rc::new(invocations);
        let served: IndexSet<ModuleSource> = snapshot.map(snapshot_sources).unwrap_or_default();
        // Seed the shared type table from the snapshot when available so
        // served `TypeId`s occupy the same indices as in cached `TirModule`s.
        // The snapshot's solver knows none of this compile's declarations, so
        // the table waits for this compile's own.
        let type_table = Rc::new(RefCell::new(snapshot.map_or_else(TypeTable::new, |s| {
            let mut types = s.types.clone();
            drop(types.take_solver());
            types
        })));
        let snapshot_state =
            snapshot.map(|s| s.state.as_ref().expect("a snapshot is built complete"));

        // Resolve every reference site once, from the module that wrote it,
        // before anything asks what a name means — the collection passes
        // below are the first to ask.
        let resolutions = {
            let _span = logger.span("elaborate/resolutions");
            // Continue the snapshot's table: an `ImplSig` cached there
            // carries `DefId`s, and they only read back as the same
            // declarations if the identities are the same ones.
            let seed = snapshot_state.map(|s| s.tysys.resolutions.defs().as_ref());
            let defs = std::sync::Arc::new(DefTable::build_seeded(seed, modules, symbols));
            // The type table renders a nominal type's head out of the
            // declaration it carries, so it reads the same identities.
            type_table.borrow_mut().attach_defs(defs.clone());
            Rc::new(Resolutions::build(modules, symbols, defs))
        };
        for redeclaration in resolutions.redeclarations() {
            let _ = logger.error_in(&redeclaration.module, redeclaration);
        }

        // Ahead of the collection passes, which resolve `T::Assoc` in a
        // declaration and need the trait declaring it to name the projection.
        let (trait_env, orphan_violations) = {
            let _span = logger.span("elaborate/trait_env");
            TraitEnv::build(
                modules,
                &mut interner.borrow_mut(),
                Some(entry_module_source),
                &invocations,
                &resolutions,
            )
        };

        // Keyed by the declaration, not by a spelling a module has to be
        // standing in to resolve. `TypeLookup` reaches an entry through
        // `Resolutions`, which is the only thing that turns a name into one.
        let mut data: DataDecls = snapshot_state
            .map(|s| (*s.tysys.data).clone())
            .unwrap_or_default();

        let passes = DeclPasses {
            modules,
            served: &served,
            type_table: &type_table,
            resolutions: &resolutions,
            trait_env: &trait_env,
            interner: &interner,
            entry_module_source,
            invocations: &invocations,
            logger,
        };
        let (pending_extends, resource_method_names) = passes.declare_nominal_types(&mut data);
        let circular = CircularNewtypes::of(
            modules.values().flat_map(|module| &module.items),
            &resolutions,
        );
        data.circular_newtypes.extend(circular.members);
        passes.resolve_newtype_bases_to_fixpoint(&mut data);
        passes.resolve_declared_members(&mut data)?;
        for (def, error) in circular.errors {
            logger.error_in(resolutions.defs().module(def), error)?;
        }

        let sorted_sources = Self::sorted_module_sources(modules);

        let (cm_interface_registry, world_registry) = {
            let _span = logger.span("elaborate/cm_interface_registry");
            let (mut cm_interface_registry, world_registry) =
                CmInterfaceRegistry::build_from_stdlib();
            // `build_from_stdlib` hands back a process-wide cached `Arc`, and
            // this compilation answers reference sites into the registry's
            // interior-mutable table. Take a private copy before anything can
            // write, or one compilation's answers become every later one's.
            let _ = Arc::make_mut(&mut cm_interface_registry);
            // Only the WIT importer knows a component reference's precise
            // owning interface, so its answers are carried here rather than
            // re-derived from the binding module's own interface FQ. They must
            // land before the decls are registered: registration resolves a
            // parameter's newtype through the interface its reference names.
            cm_interface_registry.extend_source_interfaces(cm_source_interfaces.clone());
            Arc::make_mut(&mut cm_interface_registry).bind_program_types(modules, &resolutions);
            // Resolve `Interface::method` calls into CM components during
            // annotate — the same role build_from_stdlib plays for WASI.
            fold_component_interfaces(&mut cm_interface_registry, modules)
                .map_err(|msg| bail_with(logger, Code::DuplicateDefinition, msg))?;
            (cm_interface_registry, world_registry)
        };
        let builtin_registry = {
            let _span = logger.span("elaborate/builtin_registry");
            let mut registry = if let Some(snap_state) = snapshot_state {
                // The snapshot's registry is bound to the snapshot's
                // `TypeTable`, whose entries we cloned into `type_table`
                // above — so the registered `TypeId`s remain valid.
                (*snap_state.tysys.builtin_registry).clone()
            } else {
                BuiltinRegistry::build(&modules[&ModuleSource::builtin()], &type_table)
            };
            // Served wasm assets (e.g. `core:libm.wat`) are already in
            // `snapshot.state.tysys.builtin_registry`.
            for (ms, module) in modules {
                if ms.is_wasm_asset() && !served.contains(ms) {
                    registry.register_wasm_module(ms, module, &type_table);
                }
            }
            registry
        };

        for (module_source, violation) in orphan_violations {
            let _ = logger.error_in(&module_source, violation);
        }

        for (module_source, violation) in signature_reach::violations(modules, &resolutions) {
            let _ = logger.error_in(&module_source, violation);
        }

        passes.report_impls_of_sealed_traits();
        passes.report_operator_impls_on_references();
        passes.report_invalid_assoc_type_bindings();
        passes.report_impls_disagreeing_with_trait();

        resolve_resource_extends(
            &pending_extends,
            &resource_method_names,
            &data.resource_types,
            &resolutions,
            &type_table,
            logger,
        );

        let data = Rc::new(data);

        // Every type name the program declares anywhere: the validator below
        // rejects only a name no module declares. Scope is the resolver's.
        let known_type_names: IndexSet<String> = data
            .known_types()
            .map(|def| resolutions.defs().name(def).to_string())
            .chain(data.resource_types.values().map(|info| info.name.clone()))
            .chain(
                PrimitiveType::all_primitive_names()
                    .iter()
                    .map(ToString::to_string),
            )
            .chain(modules.values().flat_map(|module| {
                module.items.iter().filter_map(|item| match item {
                    Item::BuiltinTypeDecl(decl) => Some(decl.name.clone()),
                    _ => None,
                })
            }))
            .collect();

        // Every module's type names are known here, so an unrecognized one is
        // undefined rather than left to become UNKNOWN in pre-resolution.
        let unknown_type_sites =
            Self::validate_type_definitions(modules, &known_type_names, logger, &served)?;

        // Pre-build function name → index maps for all loaded modules (O(1) lookup)
        let loaded_module_func_indices: IndexMap<ModuleSource, IndexMap<String, usize>> = {
            let mut indices: IndexMap<ModuleSource, IndexMap<String, usize>> = snapshot_state
                .map(|s| (*s.tysys.loaded_module_func_indices).clone())
                .unwrap_or_default();
            for (src, module) in modules {
                if served.contains(src) {
                    // Pre-populated from snapshot.
                    continue;
                }
                indices.insert(src.clone(), build_func_index(&module.items));
            }
            indices
        };

        // Every stdlib module is walked too: an absence the prelude declares is
        // one a user module calls.
        let unavailable = collect_unavailable(modules, resolutions.defs());

        // Intern every declaration in the TypeTable so `find_named_type_by_def`
        // (used by `register_symbol_key_type_indices` below) resolves for every
        // symbol, including types that aren't referenced as a field anywhere.
        // Without this, decl-only types (e.g., a standalone `struct Unused {}`)
        // would only appear in the table after TIR lowering — too late for the
        // annotate phase to index them by `AstId`.
        Self::intern_all_decl_types(modules, resolutions.defs(), &type_table, &served);

        // Populate `TypeTable::type_by_symbol` / `symbol_by_type` so LSP queries
        // can resolve a `AstId` to a decl-backed type without running the
        // lower phase.
        Self::register_symbol_key_type_indices(symbols, &type_table);

        // Register generic associated type defs from ALL modules before any
        // module is resolved, so resolving module X can look up an associated
        // type from module Y's impl even when Y is processed later. Keyed by
        // the declaring `AstId`, so it must follow the index above.
        Self::register_all_generic_assoc_type_defs(
            modules,
            &type_table,
            &served,
            &resolutions,
            &trait_env,
        );

        // A module served from the snapshot runs no pass this compile, so it
        // shares the snapshot's facts; every other module starts empty for the
        // walks in `build_tir_from_state` to fill.
        let module_semantics: IndexMap<ModuleSource, Rc<ModuleSemantics>> = modules
            .keys()
            .map(|ms| {
                let sem = match snapshot_state {
                    Some(snap_state) if is_snapshot_hit(snapshot, ms) => {
                        Rc::clone(&snap_state.module_semantics[ms])
                    }
                    _ => Rc::default(),
                };
                (ms.clone(), sem)
            })
            .collect();
        debug_assert!(
            snapshot_state.is_none_or(|snap_state| snap_state
                .module_semantics
                .iter()
                .filter(|(ms, _)| !(modules.contains_key(*ms) && is_snapshot_hit(snapshot, ms)))
                .all(|(_, sem)| sem.fact_sites().next().is_none()
                    && sem.default_method_facts.is_empty())),
            "a snapshot module carrying facts must be served to this compile"
        );

        let tysys = TypeSystem {
            type_table,
            data,
            resolutions,
            trait_env,
            solver_built: false,
            cm_interface_registry,
            builtin_registry: Rc::new(builtin_registry),
            included_files,
            loaded_module_func_indices: Rc::new(loaded_module_func_indices),
            unavailable: Rc::new(unavailable),
            unknown_type_sites: Rc::new(unknown_type_sites),
            // Assembled by `build_tir_from_state` between the decl and body
            // passes, once every module's own declarations are resolved.
            signatures: Rc::new(sig::Signatures::default()),
        };
        Ok(AnnotateState {
            tysys,
            world_registry,
            sorted_sources,
            module_semantics,
            invocations,
            interner,
            abstract_selections: Rc::default(),
            transpositions: Rc::default(),
            effect_decls: None,
            liveness: Liveness::default(),
            coverage: None,
            marks: None,
        })
    }

    /// Hand a module's impl facts to the decl passes after it, whose bound and
    /// supertrait checks ask which impls reach a receiver.
    fn publish_impl_sigs(state: &mut AnnotateState, module_source: &ModuleSource) {
        let sem = &state.module_semantics[module_source];
        let signatures = Rc::make_mut(&mut state.tysys.signatures);
        for (def, sig) in &sem.decls.impl_sigs {
            signatures.impl_sigs.insert(*def, sig.clone());
        }
    }

    /// Replace the program's statically resolved fields and cases with what
    /// each declaring module's decl pass resolved in the declaration's frame,
    /// so every module reads one type for one field. `TypeLookup::resolve_in` builds
    /// a projection without the trait arguments and bindings the frame reads,
    /// and a projection interns by them: `Q::T` read from another module's
    /// `Passed<Q>` would otherwise never be the `B::T` a signature names.
    fn publish_data_decls(state: &mut AnnotateState, sorted_sources: &[ModuleSource]) {
        let data = Rc::make_mut(&mut state.tysys.data);
        for module_source in sorted_sources {
            let Some(sem) = state.module_semantics.get(module_source) else {
                continue;
            };
            let local = &sem.decls.local;
            let defs = local
                .struct_fields
                .keys()
                .chain(local.variant_cases.keys())
                .chain(local.newtypes.keys());
            data.publish(local, defs);
        }
    }

    /// Take a module's facts out of `state` for a pass to own, leaving the
    /// module absent until the pass puts them back.
    fn take_module_semantics(
        state: &mut AnnotateState,
        module_source: &ModuleSource,
    ) -> ModuleSemantics {
        let sem = state
            .module_semantics
            .swap_remove(module_source)
            .expect("module_semantics is pre-populated by annotate_modules");
        Rc::into_inner(sem).expect("a module this compile walks owns its facts")
    }

    /// The facts of `module_source`, a module this compile walks.
    fn owned_semantics<'s>(
        state: &'s mut AnnotateState,
        module_source: &ModuleSource,
    ) -> &'s mut ModuleSemantics {
        let sem = state
            .module_semantics
            .get_mut(module_source)
            .expect("module_semantics is pre-populated by annotate_modules");
        Rc::get_mut(sem).expect("a module this compile walks owns its facts")
    }

    /// Run `pass` on a per-module `Elaborator` owning `module_source`'s facts,
    /// and put them back, even after an error, so the LSP answers from what the
    /// pass reached. Answers whether the pass logged no error, and typed no
    /// expression with the error type, outside the bodies it records as
    /// faulted.
    fn run_module_pass(
        state: &mut AnnotateState,
        module_source: &ModuleSource,
        symbols: &'a SymbolTable,
        logger: &'a Logger<'a, H>,
        entry_module_source: &ModuleSource,
        pass: impl FnOnce(&mut Elaborator<'a, H>),
    ) -> bool {
        let sem = Self::take_module_semantics(state, module_source);
        let mut elaborator =
            Self::module_elaborator(state, sem, symbols, logger, entry_module_source);
        let errors_before = logger.offered_error_count();
        pass(&mut elaborator);
        let BodyFaults {
            bodies,
            errors,
            typed_an_error,
            outside_bodies,
        } = std::mem::take(&mut elaborator.body_faults);
        assert!(!typed_an_error, "a pass ends outside every body");
        let clean = logger.offered_error_count() - errors_before == errors && !outside_bodies;
        elaborator.sem.faulted_bodies.extend(bodies);
        state
            .module_semantics
            .insert(module_source.clone(), Rc::new(elaborator.sem));
        clean
    }

    /// Construct a per-module `Elaborator` over the shared driver state; the
    /// `annotate_module_*` entry points set its module identity.
    fn module_elaborator(
        state: &AnnotateState,
        sem: ModuleSemantics,
        symbols: &'a SymbolTable,
        logger: &'a Logger<'a, H>,
        entry_module_source: &ModuleSource,
    ) -> Elaborator<'a, H> {
        Elaborator {
            tysys: state.tysys.clone(),
            sem,
            symbols,
            logger,
            current_module_source: ModuleSource::entry_point_uninitialized(),
            entry_module_source: entry_module_source.clone(),
            annotate_ctx: scope::Scope::default(),
            invocations: Rc::clone(&state.invocations),
            interner: Rc::clone(&state.interner),
            infer_holes: InferHoleTable::default(),
            checked_type_param_defaults: hashmap::IndexMap::default(),
            abstract_selection_cache: Rc::clone(&state.abstract_selections),
            transpositions: Rc::clone(&state.transpositions),
            effect_decls: state.effect_decls.clone(),
            body_faults: BodyFaults::default(),
            lost_writes: IndexSet::default(),
        }
    }

    /// Run the per-module decl pass, then the body walk that populates each
    /// `ModuleSemantics`, then reify each module to its [`TirModule`] of the
    /// functions the program emits, beside the functions it reified and does
    /// not emit. Errors collect in the logger; [`Bail`] if any module failed,
    /// beside the TIR of whatever reified regardless.
    pub(crate) fn build_tir_from_state(
        state: &mut AnnotateState,
        symbols: &'a SymbolTable,
        modules: &'a IndexMap<ModuleSource, Module>,
        entry_module_source: ModuleSource,
        logger: &'a Logger<'a, H>,
        snapshot: Option<&Semantics>,
        coverage: Option<CoverageScope>,
        profile: Option<Applied<'_>>,
        liveness_scope: &LivenessScope,
        provided_import_fqs: &IndexSet<String>,
    ) -> (
        IndexMap<ModuleSource, TirModule>,
        IndexMap<ModuleSource, Vec<Rc<RefCell<TirFunction>>>>,
        Result<(), Bail>,
    ) {
        let mut result = IndexMap::default();
        let mut unemitted = IndexMap::default();
        // Per-rehydration memo: maps each cached function `Rc`'s pointer
        // identity to its per-compile clone, so that aliasing between
        // `functions` and `generic_functions` within a single served
        // module is preserved.  Lives across the whole loop so aliases
        // between distinct served modules (e.g. a generic helper shared
        // between two `core:prelude/*` modules) are preserved too.
        let mut fn_remap: IndexMap<*const RefCell<TirFunction>, Rc<RefCell<TirFunction>>> =
            IndexMap::default();

        // Per-module resolution: walk modules in the per-compile
        // topological order so a `TirModule`'s position in the result map
        // matches the dependency order downstream phases expect.  For
        // each module either rehydrate from the snapshot cache (served)
        // or run the full body-level resolve pass (user code).  Errors
        // are emitted to the logger; we keep going so one broken module
        // doesn't mask others.
        let _span = logger.span("elaborate/modules");
        // Iterate a snapshot of the source order: we need `&mut state` to
        // swap each module's `ModuleSemantics` in and out, which would
        // otherwise conflict with borrowing `state.sorted_sources`.
        let sorted_sources = state.sorted_sources.clone();
        // User modules whose every fault stands in a body — the set the reify
        // pass emits, each without its faulted bodies.
        let mut reify_eligible: IndexSet<ModuleSource> = IndexSet::default();

        // A signature names an associated type of a concrete type
        // (`Self::Item` in `impl W<K>`), which an impl answers. Impl headers
        // lower from their source alone, so the solver built over them picks
        // that impl while the declarations it does not know yet resolve.
        let headers = SolverBridge::build(&state.tysys, &state.sorted_sources);
        state
            .tysys
            .type_table
            .borrow_mut()
            .set_solver(Arc::new(headers));

        // Phase 1a — `annotate_decls`: every module's declaration facts
        // resolve before any body walk, so bodies see complete decl
        // knowledge regardless of module order.
        for module_source in &sorted_sources {
            if is_snapshot_hit(snapshot, module_source) {
                Self::publish_impl_sigs(state, module_source);
                continue;
            }
            let module = modules.get(module_source).expect("module should exist");

            let namespace_imports = state
                .tysys
                .trait_env
                .namespace_imports(module_source)
                .cloned()
                .unwrap_or_default();
            // Imported function names (namespace type members already in scope).
            let mut imported_functions = IndexSet::default();
            for use_decl in module.use_decls() {
                for use_item in &use_decl.items {
                    match use_item {
                        UseItem::Simple { name, alias, .. } => {
                            // Add both original name and alias (if any)
                            imported_functions.insert(name.clone());
                            if let Some(a) = alias {
                                imported_functions.insert(a.clone());
                            }
                        }
                        UseItem::InterfaceFunctions { functions, .. } => {
                            // Effect functions are imported by their function name
                            for func_item in functions {
                                imported_functions.insert(func_item.name.clone());
                                if let Some(a) = &func_item.alias {
                                    imported_functions.insert(a.clone());
                                }
                            }
                        }
                        UseItem::Namespace { name: ns, .. } => {
                            let source = resolve_import_with_invocations(
                                &mut state.interner.borrow_mut(),
                                module_source,
                                use_decl,
                                Some(&entry_module_source),
                                &state.invocations,
                            );
                            for (name, sym) in symbols.reachable_members(module_source, &source) {
                                if matches!(sym.kind, SymbolKind::Function(_)) {
                                    imported_functions.insert(namespace_member_alias(ns, &name));
                                }
                            }
                        }
                        UseItem::Wildcard => {
                            // Wildcard import: no individual function names to collect
                        }
                    }
                }
            }

            // A declaration that fails faults no body here; a body typing
            // something with its error type faults itself (`as_body`).
            Self::run_module_pass(
                state,
                module_source,
                symbols,
                logger,
                &entry_module_source,
                |elaborator| {
                    elaborator.sem.imports.namespace_imports = namespace_imports;
                    elaborator.sem.decls.imported_functions = imported_functions;
                    elaborator.annotate_module_decls(module, module_source.clone());
                    // What each trait declares of its associated types. The
                    // elaborator builds one on asking, but a projection the
                    // `TypeLookup` builds is read by the trait solver,
                    // which cannot. Built once the module's declarations, and
                    // so its namespace members, resolve.
                    elaborator.register_assoc_type_sigs(module);
                },
            );
            Self::publish_impl_sigs(state, module_source);
        }
        Self::publish_data_decls(state, &sorted_sources);
        let expanding = state.tysys.expanding_decls(|_| true);
        for module_source in &sorted_sources {
            let Some(module) = modules.get(module_source) else {
                continue;
            };
            let refused = refused_expanding(&module.items, &expanding, |id| state.tysys.def_at(id));
            if refused.is_empty() {
                continue;
            }
            for (def, _) in &refused {
                Rc::make_mut(&mut state.tysys.data).refuse_members(*def);
                Self::owned_semantics(state, module_source)
                    .decls
                    .local
                    .refuse_members(*def);
            }
            Self::run_module_pass(
                state,
                module_source,
                symbols,
                logger,
                &entry_module_source,
                |elaborator| {
                    elaborator.current_module_source = module_source.clone();
                    for (_, error) in refused {
                        let _ = elaborator.emit(error);
                    }
                },
            );
        }

        {
            let mut signatures = sig::Signatures {
                data_sections: modules
                    .iter()
                    .filter_map(|(ms, m)| m.data_section().map(|d| (ms.clone(), d.to_owned())))
                    .collect(),
                impl_sigs: std::mem::take(&mut Rc::make_mut(&mut state.tysys.signatures).impl_sigs),
                ..Default::default()
            };
            for module_source in &sorted_sources {
                let Some(sem) = state.module_semantics.get(module_source) else {
                    continue;
                };
                for (key, value) in &sem.decls.associated_constants {
                    signatures
                        .associated_constants
                        .insert(key.clone(), value.clone());
                }
                for (ast_id, sig) in &sem.decls.method_sigs {
                    signatures.method_sigs.insert(*ast_id, sig.clone());
                }
                for (key, method_id) in &sem.decls.resource_method_ids {
                    signatures
                        .resource_method_ids
                        .insert(key.clone(), *method_id);
                }
                for (ast_id, sig) in &sem.decls.trait_sigs {
                    signatures.trait_sigs.insert(*ast_id, sig.clone());
                }
                signatures.function_sigs.extend(
                    sem.decls
                        .function_sigs
                        .iter()
                        .map(|(def, sig)| (*def, Rc::clone(sig))),
                );
                signatures.globals.insert(
                    module_source.clone(),
                    sem.decls.current_module_globals.clone(),
                );
            }
            reject_constant_overrides(&signatures, &state.tysys, logger);
            let tysys = &state.tysys;
            signatures.inherit_trait_param_defaults(tysys.resolutions.defs(), &|block, param| {
                tysys
                    .trait_env
                    .in_impl_frame(block, param, &tysys.resolutions)
            });
            state.tysys.signatures = Rc::new(signatures);
        }
        for (module_source, violation) in inherent_impl_overlaps(
            state.tysys.resolutions.defs(),
            &state.tysys.trait_env.impl_headers,
            &mut state.tysys.type_table.borrow_mut(),
        ) {
            let _ = logger.error_in(&module_source, violation);
        }
        // Every declaration is resolved, so the solver reads them all at once.
        // Selection asks it, so it is built in every profile.
        // It replaces the one over the headers alone.
        let solver = SolverBridge::build(&state.tysys, &state.sorted_sources);
        state
            .tysys
            .type_table
            .borrow_mut()
            .set_solver(Arc::new(solver));
        state.tysys.solver_built = true;
        // Impl headers' bounds: after every decl pass, since any module's impl
        // may answer one. The solver answers them, and an impl of a trait never
        // answers its supertrait there, so the question is not its own answer.
        for module_source in &sorted_sources {
            if is_snapshot_hit(snapshot, module_source) {
                continue;
            }
            let module = modules.get(module_source).expect("module should exist");
            Self::run_module_pass(
                state,
                module_source,
                symbols,
                logger,
                &entry_module_source,
                |elaborator| elaborator.check_impl_headers(module, module_source.clone()),
            );
        }

        // Imported globals: a `use`-brought global's type is the declaring
        // module's declaration fact, so it is filled here — once every decl
        // pass has run — rather than re-resolved from the declaring AST under
        // a borrowed perspective.
        for module_source in &sorted_sources {
            if is_snapshot_hit(snapshot, module_source) {
                continue;
            }
            let module = modules.get(module_source).expect("module should exist");
            let imported = Self::collect_imported_globals(
                state,
                module,
                module_source,
                &entry_module_source,
                symbols,
            );
            Self::owned_semantics(state, module_source)
                .decls
                .imported_globals = imported;
        }

        let walks_bodies_of =
            |module_source: &ModuleSource| !is_snapshot_hit(snapshot, module_source);
        state.transpositions = Rc::new(transposition::transpositions(modules, walks_bodies_of));
        let effect_decls = OwnedEffectData::build(
            modules,
            &state.tysys.type_table.borrow(),
            state,
            provided_import_fqs.clone(),
        );
        state.effect_decls = Some(Rc::new(effect_decls));

        // Phase 1b — `annotate_bodies`: run the body walk over every user
        // module to populate `ModuleSemantics`; reify (Phase 2, below) is the
        // sole TIR source. Liveness runs between the two phases so reify can
        // gate on it.
        let annotate_bodies_span = logger.span("elaborate/annotate_bodies");
        for module_source in &sorted_sources {
            if !walks_bodies_of(module_source) {
                continue;
            }
            let module = modules.get(module_source).expect("module should exist");

            let module_walk_clean = Self::run_module_pass(
                state,
                module_source,
                symbols,
                logger,
                &entry_module_source,
                |elaborator| elaborator.annotate_module_bodies(module, module_source.clone()),
            );

            // Eligible for reify (Phase 2) when its body walk and its parse
            // logged no error outside the bodies they fault, which reify skips:
            // a recovered syntax error leaves `Error` placeholder nodes reify
            // must not walk.
            let parse_faults: Option<Vec<BodyKey>> = (module.syntax_error_spans())
                .map(|span| BodyKey::enclosing(module, span))
                .collect();
            if let Some(parse_faults) = parse_faults
                && module_walk_clean
            {
                (Self::owned_semantics(state, module_source).faulted_bodies).extend(parse_faults);
                reify_eligible.insert(module_source.clone());
            }
        }
        drop(annotate_bodies_span);
        let data = Rc::make_mut(&mut state.tysys.data);
        for sem in state.module_semantics.values() {
            data.publish(&sem.decls.local, &sem.decls.fn_local_defs);
        }

        // `unchecked` reads the callees the body walks settled, so it waits
        // for every module's walk. Only a clean walk settled them all.
        // `#[wire(tag)]` reads its cases' payloads and their `Serialize` impls,
        // so it waits for the same; reify reads neither, so it faults nothing.
        let mut unsettled: Vec<ModuleSource> = Vec::new();
        for module_source in &reify_eligible {
            let module = &modules[module_source];
            for diagnostic in internal_tag_faults(module, &state.tysys, modules) {
                let _ = logger.error_in(module_source, diagnostic);
            }
            let mut faults = misplaced_unchecked(
                module,
                &state.module_semantics[module_source],
                &state.tysys.resolutions,
                modules,
            );
            faults.extend(mismatched_defaults(
                module,
                &state.module_semantics[module_source],
                &state.module_semantics,
                &mut state.tysys.type_table.borrow_mut(),
            ));
            let sem = Self::owned_semantics(state, module_source);
            for BodyFault { body, diagnostic } in faults {
                let _ = logger.error_in(module_source, diagnostic);
                match body {
                    Some(body) => {
                        sem.faulted_bodies.insert(body);
                    }
                    None => unsettled.push(module_source.clone()),
                }
            }
        }
        reify_eligible.retain(|module_source| !unsettled.contains(module_source));
        // Nothing checked the text of a module reify leaves out for the copies
        // reify makes of it in other modules: a default, an associated
        // constant's value, a trait's default body. An impl in any module
        // inherits a trait's default body, so each of its trait bodies is
        // faulted; any other copy leaves the copying module out
        // (`Reify::copying_from`).
        let left_out: IndexSet<ModuleSource> = (sorted_sources.iter())
            .filter(|source| walks_bodies_of(source) && !reify_eligible.contains(*source))
            .cloned()
            .collect();
        for module_source in &left_out {
            Self::owned_semantics(state, module_source)
                .faulted_bodies
                .extend(BodyKey::trait_defaults(&modules[module_source]));
        }

        // Liveness — source-level reachability over every module's recorded
        // references, between `annotate_bodies` and `reify` (WEP 2026-05-26
        // phase order). The flattened view mirrors what `Semantics` builds
        // later; computing it here lets the reified TIR be pruned to the live
        // set and the unused-diagnostics emitter read `dead_items`.
        {
            let (direct, inherited) = spelled_references(state);
            let dispatch = dispatched_callee_edges(state);
            let references = References {
                direct: &direct,
                inherited: &inherited,
                dispatch: &dispatch,
            };
            let export_names: hashmap::IndexSet<String> = state
                .world_registry
                .all_export_names()
                .map(str::to_string)
                .collect();
            state.liveness = liveness::compute(
                modules,
                &references,
                &export_names,
                &compiler_named_entities(&state.tysys),
                &trait_method_impls(&state.tysys),
                liveness_scope,
            );
        }

        // The plan reads which callee names `core:rt`'s `unreachable`, so it
        // waits for the bodies to resolve.
        let unreachable_calls = if coverage.is_some() || profile.is_some() {
            rt_unreachable_calls(state, symbols)
        } else {
            IndexSet::default()
        };
        state.coverage = coverage.map(|scope| {
            CoverageMap::build(
                snapshot.and_then(|s| s.coverage.as_ref()),
                modules.iter().filter(|(source, _)| scope.measures(source)),
                &unreachable_calls,
            )
        });
        state.marks = profile.map(|profile| {
            MarkMap::build(
                snapshot.and_then(|s| s.marks.as_ref()),
                modules
                    .iter()
                    .filter(|(source, _)| !is_snapshot_hit(snapshot, source)),
                profile,
                &unreachable_calls,
            )
        });
        for (span, message) in state.marks.iter().flat_map(MarkMap::remarks) {
            logger.remark(message.clone(), DiagnosticSpan::from_span(span, None));
        }

        // Phase 2 — `reify`: rehydrate served TIR from the snapshot and reify
        // the eligible user modules, then prune both to `emit_live`.
        // Iterating `sorted_sources` keeps `result`'s insertion order identical
        // to the single-pass form downstream phases expect.
        let reify_span = logger.span("elaborate/reify");
        // The snapshot caches every declaration it serves, being built before
        // any program that could narrow the set; this compile's liveness is
        // what narrows it. Building a snapshot itself prunes nothing. A
        // `TirFunction` names its declaration, not the AST node liveness is
        // keyed by, so the set is projected once per compile.
        let live_defs: Option<IndexSet<DefId>> =
            (!is_building() && !dependency_snapshot::is_building()).then(|| {
                state
                    .liveness
                    .emit_live
                    .iter()
                    .filter_map(|id| state.tysys.resolutions.defs().of_ast_id(*id))
                    .collect()
            });
        let prune_to = live_defs.as_ref();
        for module_source in &sorted_sources {
            if is_snapshot_hit(snapshot, module_source) {
                let snap_module = snapshot
                    .and_then(|s| s.tir_modules.get(module_source))
                    .expect("a snapshot hit implies a cached TirModule");
                let rehydrate = match prune_to {
                    Some(live) => Rehydrate::Owned {
                        live,
                        fn_remap: &mut fn_remap,
                    },
                    None => Rehydrate::Shared,
                };
                result.insert(
                    module_source.clone(),
                    rehydrate_tir_module(snap_module, &state.tysys.type_table, rehydrate),
                );
            } else if reify_eligible.contains(module_source) {
                let module = modules.get(module_source).expect("module should exist");
                let sem_ref = state
                    .module_semantics
                    .get(module_source)
                    .expect("populated by Phase 1");
                let mut reify = Reify::new(
                    state.tysys.clone(),
                    sem_ref,
                    &state.module_semantics,
                    symbols,
                    modules,
                    &left_out,
                );
                reify.coverage = state.coverage.as_ref();
                reify.marks = state.marks.as_ref();
                let mut reified = reify.reify_module(module, module_source.clone());
                if reify.copied_left_out {
                    continue;
                }
                // Every clean body reifies, live or not, so the checks over
                // its TIR see a dead function too. The liveness graph traces
                // bodies, global initializers, parameter defaults, and struct
                // field defaults, so every call site reify emits keeps its
                // callee.
                let (kept, dead) = std::mem::take(&mut reified.functions)
                    .into_iter()
                    .partition(|f| kept_by(prune_to, &f.borrow()));
                reified.functions = kept;
                unemitted.insert(module_source.clone(), dead);
                result.insert(module_source.clone(), reified);
            }
        }
        drop(reify_span);

        drop(_span);
        (result, unemitted, logger.ok_or_bail(()))
    }

    /// Intern every struct / enum / variant / resource declaration and register
    /// it under its `AstId`; flags and newtypes are interned by the annotate pass.
    fn intern_all_decl_types(
        modules: &IndexMap<ModuleSource, Module>,
        defs: &DefTable,
        type_table: &Rc<RefCell<TypeTable>>,
        served: &IndexSet<ModuleSource>,
    ) {
        for (module_source, module) in modules {
            if served.contains(module_source) {
                // Served decls were interned when the snapshot was built.
                continue;
            }
            let mut tt = type_table.borrow_mut();
            for item in &module.items {
                match item {
                    Item::Struct(struct_decl) => {
                        let type_id = tt.make_struct(StructDef::Decl(defs.def_at(struct_decl.id)));
                        tt.register_decl_type(struct_decl.id, type_id);
                    }
                    Item::Enum(enum_decl) => {
                        let type_id = tt.make_enum(defs.def_at(enum_decl.id));
                        tt.register_decl_type(enum_decl.id, type_id);
                    }
                    Item::Variant(variant_decl) => {
                        let type_id = tt.make_variant(defs.def_at(variant_decl.id));
                        tt.register_decl_type(variant_decl.id, type_id);
                    }
                    Item::Resource(resource_decl) => {
                        let type_id = tt.make_resource(defs.def_at(resource_decl.id));
                        tt.register_decl_type(resource_decl.id, type_id);
                    }
                    _ => {}
                }
            }
        }
    }

    /// Populate `TypeTable::type_by_symbol` / `symbol_by_type` by walking every
    /// type-declaring symbol and looking up the `TypeId` minted for it. A
    /// post-pass rather than instrumentation at each `make_*` call site: those
    /// are spread across five elaborator modules, and threading an `AstId`
    /// through all of them would churn ~40 sites for a walk that is O(symbols).
    fn register_symbol_key_type_indices(
        symbols: &SymbolTable,
        type_table: &Rc<RefCell<TypeTable>>,
    ) {
        let mut tt = type_table.borrow_mut();
        for symbol in symbols.all_symbols() {
            if !symbol.kind.declares_type() {
                continue;
            }
            let key = symbol.defined_at;
            if let Some(def) = tt.defs().of_ast_id(key)
                && let Some(type_id) = tt.find_named_type_by_def(def)
            {
                tt.register_decl_type(key, type_id);
            }
        }
    }

    /// The globals `module`'s `use` declarations bring into scope, as
    /// `local_name → (declaring module, declared name, type, is_mut)`.
    ///
    /// Every field is a declaration fact of the declaring module, read off
    /// [`super::sig::Signatures`]: only that module's own decl pass may say
    /// what `global RK_PROG: NodeKind` means, and it already has.
    fn collect_imported_globals(
        state: &AnnotateState,
        module: &Module,
        module_source: &ModuleSource,
        entry_module_source: &ModuleSource,
        symbols: &SymbolTable,
    ) -> IndexMap<String, (ModuleSource, String, TypeId, bool)> {
        let mut imported = IndexMap::default();
        for use_decl in module.use_decls() {
            let source = resolve_import_with_invocations(
                &mut state.interner.borrow_mut(),
                module_source,
                use_decl,
                Some(entry_module_source),
                &state.invocations,
            );
            // `Simple` names one global; `Namespace` brings in every reachable
            // one under its `ns$global` alias. Reachability is the symbol
            // table's answer, not a second reading of the declaration's
            // `visibility` — the analyze phase's `import_reachable` asks it the
            // same way.
            let mut to_import: Vec<(String, (ModuleSource, String, TypeId, bool))> = Vec::new();
            for use_item in &use_decl.items {
                match use_item {
                    ast::UseItem::Simple { name, alias, .. } => {
                        if let Some(entry) =
                            Self::global_declared_for(state, symbols, &source, name)
                        {
                            to_import.push((alias.as_ref().unwrap_or(name).clone(), entry));
                        }
                    }
                    ast::UseItem::Namespace { name: ns, .. } => {
                        let declared = state
                            .tysys
                            .signatures
                            .globals
                            .get(&source)
                            .map(|d| d.keys().cloned().collect::<Vec<_>>())
                            .unwrap_or_default();
                        for name in declared.into_iter().chain(symbols.reexport_names(&source)) {
                            let Some(entry) =
                                Self::global_declared_for(state, symbols, &source, &name)
                            else {
                                continue;
                            };
                            if symbols
                                .visibility_barrier(module_source, &source, &name)
                                .is_none()
                            {
                                to_import.push((namespace_member_alias(ns, &name), entry));
                            }
                        }
                    }
                    ast::UseItem::InterfaceFunctions { .. } | ast::UseItem::Wildcard => {}
                }
            }
            for (local_name, entry) in to_import {
                imported.insert(local_name, entry);
            }
        }
        imported
    }

    /// Where the global `name` is declared, as seen from `source`, with its
    /// type and mutability. `signatures.globals` is keyed by the declaring
    /// module, so a re-exported name needs the chain resolved first.
    #[expect(
        clippy::disallowed_methods,
        reason = "a global's signature is keyed by the module that declares the name"
    )]
    fn global_declared_for(
        state: &AnnotateState,
        symbols: &SymbolTable,
        source: &ModuleSource,
        name: &str,
    ) -> Option<(ModuleSource, String, TypeId, bool)> {
        if let Some((ty, mutable)) = state.tysys.signatures.global(source, name) {
            return Some((source.clone(), name.to_string(), ty, mutable));
        }
        let symbol = symbols.lookup_in_module(source, name)?;
        let (ty, mutable) = state
            .tysys
            .signatures
            .global(symbol.module_source(), &symbol.name)?;
        Some((
            symbol.module_source().clone(),
            symbol.name.clone(),
            ty,
            mutable,
        ))
    }

    /// The order every later phase walks the loaded modules in: by source
    /// path, so one compilation of one tree always yields the same package.
    fn sorted_module_sources(modules: &IndexMap<ModuleSource, Module>) -> Vec<ModuleSource> {
        let mut sources: Vec<ModuleSource> = modules.keys().cloned().collect();
        sources.sort_by_cached_key(ToString::to_string);
        sources
    }

    /// Validate that all named types in type definitions and explicit type annotations
    /// refer to known types, answering the sites of those that do not. Runs after the
    /// second sub-pass when all type names from all modules have been collected.
    fn validate_type_definitions(
        modules: &IndexMap<ModuleSource, Module>,
        known_type_names: &IndexSet<String>,
        logger: &Logger<'_, H>,
        served: &IndexSet<ModuleSource>,
    ) -> Result<IndexSet<AstId>, Bail> {
        let mut unknown = IndexSet::default();
        for (module_source, module) in modules {
            if served.contains(module_source) {
                continue;
            }
            // Shadow with a module-bound logger so validator diagnostics
            // attribute to this module.
            let logger = &logger.in_module(module_source);

            // Build per-module known names: global names + import aliases + trait names
            let mut module_known_names = known_type_names.clone();
            for item in &module.items {
                match item {
                    Item::Use(use_decl) => {
                        for use_item in &use_decl.items {
                            if let ast::UseItem::Simple { name, alias, .. } = use_item {
                                module_known_names.insert(alias.as_ref().unwrap_or(name).clone());
                            }
                        }
                    }
                    // A `trait` and an `interface` are in the type namespace
                    // without being types. This validator only knows names, so
                    // it passes them on; `reject_unresolved_annotation` has the
                    // declaration and says what each one is.
                    Item::Trait(trait_decl) => {
                        module_known_names.insert(trait_decl.name.clone());
                    }
                    Item::Interface(interface_decl) => {
                        module_known_names.insert(interface_decl.name.clone());
                    }
                    _ => {}
                }
            }

            for item in &module.items {
                let mut check = TypeNameCheck::new(&module_known_names, logger, &mut unknown);
                match item {
                    Item::Struct(struct_decl) => {
                        check.type_params = param_names(&struct_decl.type_params);
                        check.type_params.push("Self");
                        check.bounds_of(&struct_decl.type_params);
                        for field in &struct_decl.fields {
                            check.visit_type(&field.ty);
                        }
                    }
                    Item::Variant(variant_decl) => {
                        check.type_params = param_names(&variant_decl.type_params);
                        check.type_params.push("Self");
                        check.bounds_of(&variant_decl.type_params);
                        for payload in variant_decl.cases.iter().filter_map(|c| c.payload.as_ref())
                        {
                            check.visit_type(payload);
                        }
                    }
                    Item::Newtype(newtype_decl) => {
                        check.type_params = param_names(&newtype_decl.type_params);
                        check.bounds_of(&newtype_decl.type_params);
                        check.visit_type(&newtype_decl.ty);
                    }
                    Item::Function(func) => {
                        check.type_params = param_names(&func.type_params);
                        check.function(func);
                    }
                    Item::Impl(impl_block) => {
                        let mut type_params = param_names(&impl_block.type_params);
                        type_params.push("Self");
                        // `impl Option<T>` declares `T` without `impl<T>`.
                        if let Type::Generic(g) = &impl_block.ty {
                            type_params.extend(g.args.iter().filter_map(|arg| match arg {
                                Type::Named(n) if !module_known_names.contains(&n.name) => {
                                    Some(n.name.as_str())
                                }
                                _ => None,
                            }));
                        }
                        check.type_params.clone_from(&type_params);
                        check.bounds_of(&impl_block.type_params);
                        // The trait's head names a trait, which resolution judges.
                        if let Some(trait_type) = &impl_block.trait_type {
                            for arg in written_arg_nodes(trait_type) {
                                check.visit_type(arg);
                            }
                        }
                        for method in &impl_block.methods {
                            check.type_params =
                                [&type_params[..], &param_names(&method.type_params)].concat();
                            check.function(method);
                        }
                    }
                    Item::Trait(trait_decl) => {
                        let mut type_params = param_names(&trait_decl.type_params);
                        type_params.push("Self");
                        type_params
                            .extend(trait_decl.associated_types.iter().map(|a| a.name.as_str()));
                        check.type_params.clone_from(&type_params);
                        check.bounds_of(&trait_decl.type_params);
                        check.visit_trait_bounds(&trait_decl.supertraits);
                        for assoc in &trait_decl.associated_types {
                            check.type_params =
                                [&type_params[..], &param_names(&assoc.type_params)].concat();
                            check.bounds_of(&assoc.type_params);
                            check.visit_trait_bounds(&assoc.bounds);
                        }
                        for method in &trait_decl.methods {
                            check.type_params =
                                [&type_params[..], &param_names(&method.type_params)].concat();
                            check.function(method);
                        }
                    }
                    Item::Global(global_decl) => check.visit_type(&global_decl.ty),
                    Item::Test(test_decl) => check.visit_body(&test_decl.body),
                    _ => {}
                }
                check.result?;
            }
        }
        Ok(unknown)
    }

    /// Pre-pass: scan all modules and register `generic_assoc_type_defs` for every
    /// non-concrete trait impl with associated types. This runs before any module is
    /// fully resolved so that `find_trait_method_for_type` can look up associated types
    /// across module boundaries regardless of resolution order.
    fn register_all_generic_assoc_type_defs(
        modules: &IndexMap<ModuleSource, Module>,
        type_table: &Rc<RefCell<TypeTable>>,
        served: &IndexSet<ModuleSource>,
        resolutions: &Resolutions,
        trait_env: &TraitEnv,
    ) {
        for (module_source, module) in modules {
            if served.contains(module_source) {
                // Served generic-assoc defs are baked into the seeded
                // `TypeTable` via the snapshot.
                continue;
            }
            for item in &module.items {
                let Item::Impl(impl_block) = item else {
                    continue;
                };
                if impl_block.trait_type.is_none() || impl_block.associated_types.is_empty() {
                    continue;
                }
                // The header's own reference site says which trait declares
                // these bindings; a block whose trait position names no trait
                // registers nothing.
                let Some(trait_key) = impl_block
                    .trait_type
                    .as_ref()
                    .and_then(|t| resolutions.impl_trait_decl(t))
                else {
                    continue;
                };

                // Skip impls with no type params (concrete impls are handled differently)
                let param_slots = ParamSlot::list(&impl_block.type_params);
                if param_slots.is_empty() {
                    continue;
                }
                let slots = ImplParamSlots::of(&impl_block.ty, &impl_block.type_params);
                let impl_def = resolutions.defs().def_at(impl_block.id);
                let param_at = |name: &str| {
                    let param = param_slots.iter().find(|p| p.name == name)?;
                    Some((slots.of_name(name)?, param))
                };

                // A generic associated type's binding names parameters of its
                // own, which only the frame resolver brings into scope.
                for binding in impl_block
                    .associated_types
                    .iter()
                    .filter(|binding| binding.type_params.is_empty())
                {
                    let type_param_id = match &binding.ty {
                        // Simple case: `type Item = T` — T is a type param
                        Type::Named(named) => {
                            let Some((idx, _)) = param_at(&named.name) else {
                                continue;
                            };
                            type_table.borrow_mut().make_type_param(
                                impl_def,
                                named.name.clone(),
                                idx,
                            )
                        }
                        // Chained case: `type Item = I::InnerName` — I is a type param
                        Type::NamespacedGeneric(ns) if ns.args.is_empty() => {
                            let Some((idx, param)) = param_at(&ns.namespace) else {
                                continue;
                            };
                            let Some(owning_trait) = trait_env.bound_declaring_assoc_type(
                                &param.bounds,
                                &ns.name,
                                resolutions,
                            ) else {
                                continue;
                            };
                            let inner_param_id = type_table.borrow_mut().make_type_param(
                                impl_def,
                                ns.namespace.clone(),
                                idx,
                            );
                            type_table.borrow_mut().make_assoc_type_projection(
                                inner_param_id,
                                owning_trait,
                                None,
                                ns.name.clone(),
                                vec![],
                                vec![],
                            )
                        }
                        _ => continue,
                    };

                    // The target is named at the header's own site, like
                    // `trait_key` above. Rendered back to the declaring node
                    // because the key stays `AstId`-shaped: its readers arrive
                    // through `decl_of_type`, which also answers for
                    // monomorphized instances and `BuiltinArray`.
                    let base_decl = resolutions
                        .head_decl(&impl_block.ty)
                        .map(|def| resolutions.defs().ast_id(def));
                    if let Some(base_decl) = base_decl {
                        type_table.borrow_mut().register_generic_assoc_type_def(
                            base_decl,
                            RefKind::from_ast(&impl_block.ty),
                            TraitRef::bare(trait_key),
                            binding.name.clone(),
                            type_param_id,
                            Some(resolutions.defs().def_at(impl_block.id)),
                        );
                    }
                }
            }
        }
    }
}

/// Whether `ms` is served from the snapshot: its facts and its pre-lowered
/// `TirModule` are the snapshot's, so it runs no pass this compile.
fn is_snapshot_hit(snapshot: Option<&Semantics>, ms: &ModuleSource) -> bool {
    is_snapshot_kind(ms) && snapshot.is_some_and(|s| s.tir_modules.contains_key(ms))
}

/// The use→def edges the source spells: `direct` from each module's own
/// bindings, `inherited` from a trait default body, which is walked — and so
/// files its edges — once per inheriting impl.
fn spelled_references(
    state: &AnnotateState,
) -> (
    IndexMap<ast::AstId, ast::AstId>,
    IndexMap<ast::AstId, IndexSet<ast::AstId>>,
) {
    let mut direct: IndexMap<ast::AstId, ast::AstId> = IndexMap::default();
    for sem in state.module_semantics.values() {
        for (use_id, def_key) in &sem.bindings.references {
            direct.insert(*use_id, *def_key);
        }
    }
    let mut inherited: IndexMap<ast::AstId, IndexSet<ast::AstId>> = IndexMap::default();
    let inherit_sems = state
        .module_semantics
        .values()
        .flat_map(|sem| sem.default_method_facts.values());
    for sem in inherit_sems {
        for (use_id, def_key) in &sem.bindings.references {
            inherited.entry(*use_id).or_default().insert(*def_key);
        }
    }
    (direct, inherited)
}

/// The sites whose name the body walk bound to `core:rt`'s `unreachable`. A
/// local binder taking the name binds its own uses, which the resolver's
/// declaration-only answer cannot tell.
#[expect(
    clippy::disallowed_methods,
    reason = "`core:rt`'s `unreachable` is named by the module that declares it"
)]
pub(crate) fn rt_unreachable_calls(
    state: &AnnotateState,
    symbols: &SymbolTable,
) -> IndexSet<ast::AstId> {
    let Some(rt_unreachable) = symbols.lookup_in_module(&ModuleSource::rt(), "unreachable") else {
        return IndexSet::default();
    };
    let (direct, inherited) = spelled_references(state);
    let inherited = inherited
        .into_iter()
        .flat_map(|(site, defs)| defs.into_iter().map(move |def| (site, def)));
    direct
        .into_iter()
        .chain(inherited)
        .filter(|&(_, def)| def == rt_unreachable.defined_at)
        .map(|(site, _)| site)
        .collect()
}

/// The callees a dispatch fact names, in a module's own walk or in one of its
/// impls' inherited default methods.
fn dispatched_callee_edges(state: &AnnotateState) -> IndexMap<ast::AstId, IndexSet<ast::AstId>> {
    let defs = state.tysys.resolutions.defs();
    let mut edges: IndexMap<ast::AstId, IndexSet<ast::AstId>> = IndexMap::default();
    let walks = state.module_semantics.values().flat_map(|sem| {
        std::iter::once(&sem.types)
            .chain(sem.default_method_facts.values().map(|facts| &facts.types))
    });
    for types in walks {
        for (use_id, def) in types.dispatched_callees() {
            edges.entry(use_id).or_default().insert(defs.ast_id(def));
        }
        // A handler binding installs a whole block: the dispatch wrapper may
        // route any of the effect's operations to it.
        for (use_id, impl_def) in types.handler_impl_blocks() {
            edges
                .entry(use_id)
                .or_default()
                .extend(defs.members(impl_def).iter().map(|&m| defs.ast_id(m)));
        }
    }
    edges
}

/// What no edge can reach because the compiler names it after `liveness`
/// runs: its own inherent methods and free functions, plus the impl blocks a
/// synthesis pass dispatches to. An entity the compiler reaches for and has
/// not registered as a `CompilerItem` is a gap in the registry, not here.
fn compiler_named_entities(tysys: &TypeSystem) -> CompilerNamed {
    let tt = tysys.type_table.borrow();
    let items = tt.compiler_items();
    let mut named = CompilerNamed::default();
    for &item in CompilerItem::ALL {
        match items.get(item) {
            Some(Resolved::Method {
                owner_type, name, ..
            }) => {
                named
                    .methods
                    .entry(owner_type.clone())
                    .or_default()
                    .insert(name.clone());
            }
            Some(Resolved::Function {
                module_source,
                name,
                ..
            }) => {
                named
                    .functions
                    .entry(module_source.clone())
                    .or_default()
                    .insert(name.clone());
            }
            _ => {}
        }
    }
    let defs = tysys.resolutions.defs();
    let synthesis_traits: IndexSet<DefId> = CompilerItem::ALL
        .iter()
        .filter(|item| item.dispatched_by_synthesis())
        .filter_map(|&item| items.trait_def(item))
        .collect();
    for (impl_def, header) in &tysys.trait_env.impl_headers {
        if header
            .trait_def()
            .is_some_and(|trait_| synthesis_traits.contains(&trait_))
        {
            named
                .synthesis_dispatched_impls
                .insert(defs.ast_id(*impl_def));
        }
    }
    named
}

/// Which impl methods one method stands for, where only monomorphization can
/// say which block a call reaches. See the WEP's Liveness section.
fn trait_method_impls(tysys: &TypeSystem) -> IndexMap<ast::AstId, IndexSet<ast::AstId>> {
    let defs = tysys.resolutions.defs();
    let mut stands_for: IndexMap<ast::AstId, IndexSet<ast::AstId>> = IndexMap::default();
    let mut edge = |from: DefId, to: DefId| {
        stands_for
            .entry(defs.ast_id(from))
            .or_default()
            .insert(defs.ast_id(to));
    };
    let mut by_trait: IndexMap<DefId, Vec<&ImplHeader>> = IndexMap::default();
    for header in tysys.trait_env.impl_headers.values() {
        let Some(trait_) = header.trait_def() else {
            continue;
        };
        // A call through a generic bound has its block picked by
        // monomorphization, so the trait's method stands for every impl's.
        for method in &header.methods {
            if let Some(declared) = tysys.declared_method(trait_, &method.name) {
                edge(declared, method.def);
            }
        }
        by_trait.entry(trait_).or_default().push(header);
    }
    // Coherence Rule 1: a generic block and one written for a single
    // instantiation of the same head mangle to one name, and the specific block
    // wins. A blanket over a bare type parameter covers every head, so it yields
    // to every other block of its trait. The source spells only the call through
    // the generic block, so its method must reach the specific one or
    // monomorphization never sees the block it has to yield to.
    for headers in by_trait.values() {
        for generic in headers.iter().filter(|header| !header.is_concrete()) {
            let covers_every_head = matches!(generic.target, ImplTargetKey::TypeParam { .. });
            let specifics = headers.iter().filter(|other| {
                !std::ptr::eq(**other, *generic)
                    && (covers_every_head
                        || (other.is_concrete() && other.target == generic.target))
            });
            for specific in specifics {
                for method in &generic.methods {
                    let Some(yields_to) = specific.methods.iter().find(|m| m.name == method.name)
                    else {
                        continue;
                    };
                    edge(method.def, yields_to.def);
                }
            }
        }
    }
    stands_for
}

/// Fold component-dependency interfaces into `registry` (copy-on-write) so
/// `Interface::method` calls resolve their CM signatures. Component binding
/// modules are loader-synthesized `ModuleSource::Wasm` modules; the `Wasm`-source
/// guard excludes stdlib WASI. Shared by elaboration and the dump pipeline.
pub(crate) fn fold_component_interfaces(
    registry: &mut Arc<CmInterfaceRegistry>,
    modules: &IndexMap<ModuleSource, Module>,
) -> Result<(), String> {
    for (ms, module) in modules {
        if !matches!(ms, ModuleSource::Wasm { .. }) {
            continue;
        }
        let interface_fqs: Vec<String> = exported_interfaces(module)
            .map(|(_, cm)| cm.interface_path())
            .collect();
        let imports_world_function = module.items.iter().any(
            |item| matches!(item, Item::Function(func) if world_import_of(&func.attrs).is_some()),
        );
        if !interface_fqs.is_empty() || imports_world_function {
            let host_leaf_imports = module_host_leaf_imports(module);
            let imported_fqs: Vec<String> = imported_interfaces(module)
                .map(|(_, cm)| cm.interface_path())
                .collect();
            Arc::make_mut(registry).register_component_decls(
                module,
                &interface_fqs,
                &imported_fqs,
                &host_leaf_imports,
                module_demanded_imports(module).as_deref(),
                ms,
            )?;
        }
    }
    Ok(())
}

fn param_names(params: &[GenericParam]) -> Vec<&str> {
    params.iter().map(|p| p.name.as_str()).collect()
}

/// The type names every local item in `body` declares, whatever block it sits in.
fn local_item_names(body: &Block) -> IndexSet<String> {
    struct LocalItems(IndexSet<String>);
    impl AstVisitor<'_> for LocalItems {
        fn visit_item(&mut self, item: &Item) {
            let name = match item {
                Item::Struct(d) => &d.name,
                Item::Enum(d) => &d.name,
                Item::Variant(d) => &d.name,
                Item::Flags(d) => &d.name,
                Item::Newtype(d) => &d.name,
                Item::Trait(d) => &d.name,
                _ => return,
            };
            self.0.insert(name.clone());
        }
    }
    let mut items = LocalItems(IndexSet::default());
    items.visit_block(body);
    items.0
}

/// Reports each named type a declaration writes that neither the module's
/// known names nor the type parameters in scope hold. A generic's head is left
/// to resolution, which knows the builtins.
struct TypeNameCheck<'a, 'l, 'm, H: CompilerHost> {
    known: Cow<'a, IndexSet<String>>,
    type_params: Vec<&'a str>,
    logger: &'a ModuleDiag<'l, 'm, H>,
    allow_infer: bool,
    result: Result<(), Bail>,
    /// The sites it reported.
    unknown: &'a mut IndexSet<AstId>,
}

impl<'a, 'l, 'm, H: CompilerHost> TypeNameCheck<'a, 'l, 'm, H> {
    fn new(
        known: &'a IndexSet<String>,
        logger: &'a ModuleDiag<'l, 'm, H>,
        unknown: &'a mut IndexSet<AstId>,
    ) -> Self {
        Self {
            known: Cow::Borrowed(known),
            type_params: Vec::new(),
            logger,
            allow_infer: false,
            result: Ok(()),
            unknown,
        }
    }

    fn report(&mut self, err: TypeError) {
        if self.result.is_ok() {
            self.result = self.logger.error(err);
        }
    }

    fn function(&mut self, func: &ast::Function) {
        self.bounds_of(&func.type_params);
        for param in &func.params {
            self.visit_type(&param.ty);
        }
        if let Some(return_type) = &func.return_type {
            self.visit_type(return_type);
        }
        if let Some(body) = &func.body {
            self.visit_body(body);
        }
    }

    /// The trait references bounding `params`. A default is left to the
    /// application that fills it, which reports what it names.
    fn bounds_of(&mut self, params: &[GenericParam]) {
        for param in params {
            self.visit_trait_bounds(&param.bounds);
        }
    }

    /// Local items are not among the module's names. The widening ignores
    /// block scoping, which elaboration enforces.
    fn visit_body(&mut self, body: &Block) {
        let locals = local_item_names(body);
        if locals.is_empty() {
            self.visit_block(body);
            return;
        }
        let outer = self.known.clone();
        self.known.to_mut().extend(locals);
        self.visit_block(body);
        self.known = outer;
    }

    /// A type an expression writes: a turbofish argument, on a call or on a
    /// path segment, a `let` annotation or an `as` target, where a `_` at any
    /// depth is a variable.
    fn visit_inferable_type(&mut self, ty: &Type) {
        let outer = std::mem::replace(&mut self.allow_infer, true);
        self.visit_type(ty);
        self.allow_infer = outer;
    }

    fn check_type_name(&mut self, site: AstId, written: &str, span: Span) {
        // A synthesized `ns$member` names the member, as the `ns::member`
        // an author writes does.
        let name = split_namespace_member(written).map_or(written, |(_, member)| member);
        if !matches!(name, UNIT_TYPE_NAME | NEVER_TYPE_NAME)
            && !self.type_params.contains(&name)
            && !self.known.contains(name)
        {
            self.unknown.insert(site);
            self.report(TypeError::UnknownType {
                name: written.to_string(),
                span,
            });
        }
    }
}

impl<H: CompilerHost> AstVisitor<'_> for TypeNameCheck<'_, '_, '_, H> {
    // A local item's own types are checked when elaboration resolves it.
    fn visit_item(&mut self, _item: &Item) {}

    fn visit_pattern(&mut self, _pat: &Pattern) {}

    fn visit_stmt(&mut self, stmt: &Stmt) {
        if let Stmt::Let(let_stmt) = stmt
            && let Some(ty) = &let_stmt.ty
        {
            self.visit_inferable_type(ty);
            if let Some(value) = &let_stmt.value {
                self.visit_expr(value);
            }
            if let Some(else_block) = &let_stmt.else_block {
                self.visit_block(else_block);
            }
            return;
        }
        walk_stmt(self, stmt);
    }

    fn visit_expr(&mut self, expr: &Expr) {
        match expr {
            Expr::Ident(ident) => {
                for ty in &ident.type_args {
                    self.visit_inferable_type(ty);
                }
            }
            Expr::Cast(cast) => {
                self.visit_expr(&cast.expr);
                self.visit_inferable_type(&cast.target_type);
            }
            Expr::Call(call) => {
                for ty in &call.type_args {
                    self.visit_inferable_type(ty);
                }
                self.visit_expr(&call.callee);
                for arg in &call.args {
                    self.visit_expr(arg);
                }
            }
            Expr::MethodCall(mc) => {
                for ty in &mc.type_args {
                    self.visit_inferable_type(ty);
                }
                self.visit_expr(&mc.receiver);
                for arg in &mc.args {
                    self.visit_expr(arg);
                }
            }
            Expr::StaticMethodCall(smc) => {
                // The target heads a turbofish (`Result::<_, MyErr>`).
                match &smc.target_type {
                    Type::Generic(_) | Type::NamespacedGeneric(_) => {
                        for arg in written_arg_nodes(&smc.target_type) {
                            self.visit_inferable_type(arg);
                        }
                    }
                    other => self.visit_type(other),
                }
                if let Some(self_type) = &smc.self_type {
                    self.visit_type(self_type);
                }
                for ty in &smc.type_args {
                    self.visit_inferable_type(ty);
                }
                for arg in &smc.args {
                    self.visit_expr(arg);
                }
            }
            Expr::StructLiteral(sl) => {
                for ty in &sl.type_args {
                    self.visit_inferable_type(ty);
                }
                for field in &sl.fields {
                    self.visit_expr(&field.value);
                }
                for spread in &sl.spreads {
                    self.visit_expr(&spread.expr);
                }
            }
            // `E` in `with E => h` is an effect, which `resolve_with_handler` checks.
            Expr::WithHandler(with_handler) => {
                for binding in &with_handler.handlers {
                    self.visit_expr(&binding.handler);
                }
                self.visit_block(&with_handler.body);
            }
            _ => walk_expr(self, expr),
        }
    }

    fn visit_type(&mut self, ty: &Type) {
        match ty {
            Type::Named(named) => self.check_type_name(named.id, &named.name, named.span),
            Type::Generic(generic) => {
                self.check_type_name(generic.id, &generic.name, generic.span);
                walk_type(self, ty);
            }
            // A spread names a pack, or the element type it repeats.
            Type::TypePackSpread(spread) => {
                self.check_type_name(spread.id, &spread.name, spread.span);
            }
            Type::Infer(span) if !self.allow_infer => {
                self.report(TypeError::InferPlaceholderNotAllowed { span: *span });
            }
            _ => walk_type(self, ty),
        }
    }
}
