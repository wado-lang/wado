//! Type resolution for Wado. The body walk answers with types and records the
//! facts reify then builds the TIR from — so a walker returning only a
//! `TypeId` is the rule, and the resolutions it drops on the floor ran to
//! record those facts.
//!
//! A method takes `&mut self` only where it writes through it. `&self` does
//! not say the call records nothing: the type table, the inference holes and
//! the diagnostics sit behind a `RefCell`, and a `&self` method may fill them.

#![warn(clippy::needless_pass_by_ref_mut)]

pub(crate) mod assert;
mod call;
mod callee;
mod closure;
pub(crate) mod coercion;
mod control_flow;
mod declaration_attrs;
mod default_check;
mod exhaustiveness;
mod expr;
pub(crate) mod float_literal;
mod handlers;
mod held_mut_ref;
mod infer;
mod infer_hole;
mod instantiate;
mod item;
pub(crate) mod liveness;
mod matches;
mod method_call;
mod method_lookup;
mod module;
mod operators;
pub(crate) mod orchestration;
mod pending_selection;
mod probe;
mod reflect;
pub(crate) mod reify;
mod scope;
pub(crate) mod sem;
pub(crate) mod sig;
mod solver_bridge;
mod static_args;
mod static_blanket;
mod static_call;
mod static_dispatch;
mod stmt;
mod synth;
mod tagged_template;
mod template;
pub(crate) mod trait_env;
mod trait_query;
mod transposition;
mod type_resolution;
mod typecheck;
pub(crate) mod types;
mod tysys;
mod unchecked;
pub(crate) mod util;
mod written;

use std::cell::RefCell;
use std::rc::Rc;
use tysys::TypeSystem;

pub(crate) use tysys::ExpandingSteps;

pub(crate) use solver_bridge::{
    ImplAsk, ImplReach, InstanceBody, InstanceImpl, InstanceOrder, SolverBridge,
};

use crate::hashmap::IndexMap;

use crate::ast::{
    self, AstId, AstVisitor, Block, Expr, IdentExpr, ImplBlock, Item, Module, Visibility,
};
use crate::compiler_host::{CompilerHost, Diagnostic};
use crate::defs::{DefId, DefKind, DefTable};
use crate::divergence;
use crate::effect_check::OwnedEffectData;
use crate::elaborator::item::OperationOwner;
pub(crate) use crate::elaborator::method_lookup::ImplParamSlots;
use crate::elaborator::reify::default_impl_methods;
use crate::elaborator::sem::imports::canonical_ns_ref;
use crate::elaborator::sem::{BodyKey, DefaultMethodFacts, ModuleSemantics};
use crate::elaborator::trait_query::{OnBoundTrait, SelfBinding};
use crate::elaborator::types::FunctionContext;
use crate::hashmap;
use crate::kiln::InvocationIndex;
use crate::logger::{Bail, Logger};
use crate::module_path::resolve_import_with_invocations;
use crate::module_source::{ModuleSource, ModuleSourceInterner};
use crate::name::{self as name, Receiver, RefKind};
use crate::name::{FqTraitName, FqTypeName, global_name, namespace_member_alias};
use crate::resolve::{Resolution, head_site};
use crate::symbol::{Symbol, SymbolKind, SymbolTable, VariableSymbol};
use crate::tir::{self as tir, TypeId};
use crate::tir::{ResolvedType, StructDef};
use crate::token::Span;
use crate::type_table::TypeTable;

/// Build a function-name → item-index map for a module's items. Used
/// once per loaded module during annotate
/// ([`orchestration::Elaborator::annotate_modules`]) to populate
/// [`tysys::TypeSystem::loaded_module_func_indices`]; the per-module
/// body walk then consults that pre-built index instead of rebuilding
/// here.
pub(crate) fn build_func_index(items: &[Item]) -> IndexMap<String, usize> {
    let mut index = IndexMap::default();
    for (i, item) in items.iter().enumerate() {
        if let Item::Function(func) = item {
            index.insert(func.name.clone(), i);
        }
    }
    index
}

/// Reports a default naming a later parameter, in every generic-parameter
/// list an item declares. A body's local items are checked where it is walked.
struct ForwardDefaults<'e, 'a, H: CompilerHost>(&'e mut Elaborator<'a, H>);

impl<H: CompilerHost> AstVisitor<'_> for ForwardDefaults<'_, '_, H> {
    fn visit_generic_params(&mut self, params: &[ast::GenericParam]) {
        self.0.report_forward_type_param_defaults(params);
        ast::walk_generic_params(self, params);
    }

    fn visit_block(&mut self, _: &ast::Block) {}
}

/// Records the use→def edge of every type, bound and effect an item writes,
/// as the resolver answered its site.
struct TypeReferences<'e, 'a, H: CompilerHost>(&'e mut Elaborator<'a, H>);

impl<H: CompilerHost> AstVisitor<'_> for TypeReferences<'_, '_, H> {
    fn visit_type(&mut self, ty: &ast::Type) {
        let site = match ty {
            ast::Type::Named(t) => Some(t.id),
            ast::Type::Generic(t) => Some(t.id),
            ast::Type::NamespacedGeneric(t) => Some(t.id),
            ast::Type::Function(_)
            | ast::Type::Tuple(_)
            | ast::Type::Reference(_)
            | ast::Type::MutReference(_)
            | ast::Type::TypePackSpread(..)
            | ast::Type::Infer(_)
            | ast::Type::Error(_) => None,
        };
        if let Some(site) = site {
            self.0.record_type_name_reference(site);
        }
        ast::walk_type(self, ty);
    }

    fn visit_trait_bounds(&mut self, bounds: &[ast::TraitBound]) {
        for bound in bounds {
            self.0.record_type_name_reference(bound.id);
        }
        ast::walk_trait_bounds(self, bounds);
    }

    fn visit_effect_name(&mut self, effect: &ast::EffectName) {
        self.0.record_type_name_reference(effect.id);
    }
}

/// The sentence every `#[unavailable]` declaration in the program reports,
/// keyed by the declaration. Only its `impl` or `trait` can qualify the name.
pub(crate) fn collect_unavailable(
    modules: &IndexMap<ModuleSource, Module>,
    defs: &DefTable,
) -> IndexMap<DefId, String> {
    let mut out = IndexMap::default();
    for module in modules.values() {
        ast::for_each_function(module, |site, func| {
            if !site.allows_unavailable() {
                return;
            }
            let Some(reason) = func.unavailable() else {
                return;
            };
            let def = defs.def_at(func.id);
            let name = match site.owner() {
                Some(owner) => format!("{owner}::{}", func.name),
                None => func.name.clone(),
            };
            out.insert(def, format!("`{name}` is unavailable: {reason}"));
        });
    }
    out
}

pub use types::TypeError;
use types::{
    EnumInfo, FlagsInfo, GenericNewtypeInfo, ResourceInfo, StructFieldInfo, TypeLookup, VariantInfo,
};

/// A written type application's head: the site that wrote it, and the spelling
/// a declaration lookup asks by — `ns::Name` by its `ns$Name` alias.
pub(super) struct WrittenHead<'a> {
    pub(super) site: ast::AstId,
    pub(super) name: String,
    pub(super) args: &'a [ast::Type],
}

pub struct Elaborator<'a, H: CompilerHost> {
    /// Pipeline-wide type knowledge: type arena, decl-interned type
    /// tables, registries, included-files map, and the read-only caches
    /// built once during `annotate_modules`. See [`tysys::TypeSystem`].
    pub(crate) tysys: TypeSystem,
    /// Per-module semantic facts (imports, decls, bindings, type
    /// annotations). The elaborator takes ownership of one
    /// [`sem::ModuleSemantics`] at the start of each per-module pass
    /// ([`Self::annotate_module_decls`], [`Self::annotate_module_bodies`])
    /// and the driver re-installs it into
    /// [`orchestration::AnnotateState::module_semantics`] afterwards. See
    /// the [`sem`] module-level documentation for the membership rules.
    pub(crate) sem: sem::ModuleSemantics,
    /// Symbol table from analyzer
    symbols: &'a SymbolTable,
    /// Logger for emitting diagnostics
    logger: &'a Logger<'a, H>,
    /// Current module source being resolved (for struct type `module_source`).
    /// Identifies the active `ModuleSemantics`, which the driver swaps by
    /// this key.
    current_module_source: ModuleSource,
    /// Entry module source (for cross-module import dedup)
    entry_module_source: ModuleSource,
    /// Transient walk state, mutated only through the RAII guards in
    /// [`scope`]; see [`scope::Scope`].
    annotate_ctx: scope::Scope,
    /// Kiln invocation redirects consulted by `use` resolution sites. Shared
    /// by `Rc` so per-module Elaborator instances can read the single
    /// compilation-unit-wide redirect map cheaply.
    pub(super) invocations: Rc<InvocationIndex>,
    /// `ModuleSource` interner shared with the loader and downstream
    /// phases. Wrapped in `Rc<RefCell<>>` so per-module elaborator
    /// instances can `borrow_mut()` it from `&self` contexts (e.g.
    /// `record_use_specifier_references`).
    pub(super) interner: Rc<RefCell<ModuleSourceInterner>>,
    /// The inference context of the body being walked, settled where
    /// [`Self::as_body`] ends it. See [`infer_hole`].
    pub(super) infer_holes: infer_hole::InferHoleTable,
    /// Whether each declaration's `= Default`s can be expanded at all, asked
    /// once: the declaration is ill-formed, not the application reaching it.
    pub(super) checked_type_param_defaults: hashmap::IndexMap<DefId, bool>,
    /// [`Self::abstract_selections`] by default body, shared by every module
    /// (`AnnotateState::abstract_selections`).
    pub(super) abstract_selection_cache: Rc<RefCell<AbstractSelectionCache>>,
    /// `AnnotateState::transpositions`.
    transpositions: Rc<hashmap::IndexMap<ast::AstId, transposition::Clean>>,
    /// `AnnotateState::effect_decls`.
    effect_decls: Option<Rc<OwnedEffectData>>,
    /// What [`Self::as_body`] attributed to one body. Kept here rather than on
    /// `sem`, which a default method's walk borrows a stand-in for.
    pub(super) body_faults: BodyFaults,
    /// The subscripts whose dispatch hands out a copy nothing stores back, so
    /// a write that lands in one is lost. See [`Self::settle_store_back`].
    pub(super) lost_writes: hashmap::IndexSet<ast::AstId>,
}

/// The errors the walk logged inside bodies, and the bodies it faulted.
#[derive(Default)]
pub(super) struct BodyFaults {
    pub(super) bodies: hashmap::IndexSet<BodyKey>,
    pub(super) errors: usize,
    /// Whether the body being walked typed an expression with the error type.
    /// Its error was reported where that type failed, which may be outside
    /// the body, and the walk recorded none of its facts.
    pub(super) typed_an_error: bool,
    /// Whether a declaration's own expression was typed with the error type,
    /// which faults the module as an error logged outside every body does.
    pub(super) outside_bodies: bool,
}

/// What a default body's author selected at one call through a bound.
#[derive(Clone)]
pub(crate) struct AbstractSelection {
    /// The trait the bound names.
    pub(crate) trait_decl: DefId,
    /// The arguments the bound names for that trait, in the frame of the trait
    /// declaring the body: `Self` and its parameters stand for what each impl
    /// writes. `None` for that trait's own bound on its `Self`, whose
    /// arguments are the trait's parameters themselves.
    pub(crate) trait_args: Option<Vec<TypeId>>,
    /// The receiver was a reference to the bound's subject, so an impl for
    /// the reference answers no call the author wrote.
    pub(crate) through_ref: bool,
}

/// Each call's [`AbstractSelection`] in one default body, by the call's node.
pub(crate) type AbstractSelections = hashmap::IndexMap<ast::AstId, AbstractSelection>;

/// [`AbstractSelections`] keyed by the body.
pub(crate) type AbstractSelectionCache = hashmap::IndexMap<ast::AstId, Rc<AbstractSelections>>;

impl<H: CompilerHost> scope::TypeParamScope<'_, '_, H> {
    /// Bind an `impl` block's type parameters to the slots its methods resolve
    /// against. The decl pass and the body walk share it, so both see one
    /// numbering.
    pub(super) fn register_impl_block_params(&mut self, impl_block: &ast::ImplBlock) {
        let slots = ImplParamSlots::of(&impl_block.ty, &impl_block.type_params);
        let owner = self.tysys.resolutions.defs().def_at(impl_block.id);
        // What each of the block's parameters binds, by position; `None` for
        // one taking no slot.
        let mut bound_to = vec![None; impl_block.type_params.len()];
        for (at, param) in impl_block.type_params.iter().enumerate() {
            let Some(slot) = slots.of_name(&param.name) else {
                continue;
            };
            let type_id = self.tysys.type_table.borrow_mut().make_declared_param(
                owner,
                param.name.clone(),
                slot,
                param.is_pack,
            );
            self.bind_param(
                &param.name,
                scope::BinderInScope::declared(slot, type_id, param),
                Vec::new(),
            );
            bound_to[at] = Some(type_id);
        }
        // A bound writing no `Self` is in force before the target is resolved.
        let (early, late): (Vec<_>, Vec<_>) = impl_block
            .type_params
            .iter()
            .enumerate()
            .filter(|(_, param)| param.is_real_type_param())
            .partition(|(_, param)| !param.bounds.iter().any(ast::TraitBound::writes_self));
        let mut owed = Vec::new();
        let owe = |owed: &mut Vec<_>, bound_to: Option<TypeId>, bounds: &[scope::ScopedBound]| {
            if let Some(type_id) = bound_to {
                owed.extend(bounds.iter().map(|bound| (bound.clone(), type_id)));
            }
        };
        for (at, param) in early {
            let bounds = self.scoped_bounds(param);
            owe(&mut owed, bound_to[at], &bounds);
            self.annotate_ctx.trait_ctx.add_bounds(&param.name, bounds);
        }
        // Between the names and the rest of their bounds: the target is
        // resolved from the names, and a bound's `Self::Assoc` projects off the
        // target. What the target owes is asked once the bounds are in force.
        let (implementing, held) = self.holding_bounds(|this| {
            this.impl_self_binding(&impl_block.ty, impl_block.trait_type.as_ref())
        });
        self.set_self_binding(implementing);
        for (at, param) in late {
            let bounds = self.scoped_bounds(param);
            owe(&mut owed, bound_to[at], &bounds);
            self.annotate_ctx.trait_ctx.add_bounds(&param.name, bounds);
        }
        // Once every bound is in force, which a closure bound may project
        // off: `F: fn mut(I::Item) -> U`.
        self.record_fn_bounds(&impl_block.type_params);
        self.release_bounds_here(held);
        self.check_bound_trait_args(owed);
    }
}
impl<'a, H: CompilerHost> Elaborator<'a, H> {
    /// The channel for every diagnostic raised during item/body resolution.
    /// A located one names the file its span indexes; `current_module_source`
    /// answers only for a span no parse produced.
    pub(super) fn emit(&self, err: impl Into<Diagnostic>) -> Result<(), Bail> {
        let diagnostic: Diagnostic = err.into();
        if let Some(span) = &diagnostic.span
            && !self.logger.is_quiet()
        {
            self.infer_holes.note_report(span.clone());
        }
        self.logger
            .error_in(&self.current_module_source, diagnostic)
    }

    /// The symbol `name` reaches from `module`, for a caller whose reference site
    /// is not at hand — a mangled name, a synthesis target.
    #[expect(clippy::disallowed_methods, reason = "the scope's own entry")]
    pub(crate) fn symbol_named(&self, module: &ModuleSource, name: &str) -> Option<&'a Symbol> {
        let def = self.tysys.resolutions.resolve_in(module, name)?;
        self.symbols.get(&self.tysys.resolutions.defs().ast_id(def))
    }

    /// The module that wrote the AST under resolution. A travelled walk reads
    /// names, aliases and traits in scope as its author did.
    pub(super) fn frame_module(&self) -> &ModuleSource {
        self.annotate_ctx
            .resolving_home
            .as_ref()
            .unwrap_or(&self.current_module_source)
    }

    /// A [`TypeLookup`] standing in the frame the AST under resolution was written in.
    pub(crate) fn type_lookup(&self) -> TypeLookup<'_> {
        let frame = self.frame_module();
        let namespace_imports = self
            .namespace_imports_in(frame)
            .expect("a module the walk resolves in is one `TraitEnv` indexed");
        self.tysys.type_lookup(namespace_imports, &self.sem.decls)
    }

    /// Canonicalize a `<ns>::<member>` reference — one `::`, the prefix a
    /// namespace import alias — to bare `<member>`. `None` for any other shape,
    /// multi-segment `<ns>::<Type>::<case>` included. The AST keeps what the user
    /// wrote so LSP cursors land on it, while name lookups see the canonical
    /// form their registries were populated with.
    pub(super) fn strip_ns_prefix<'s>(&self, name: &'s str) -> Option<&'s str> {
        self.sem.imports.strip_ns_prefix(name)
    }

    /// The cases of the variant a written qualifier names — see
    /// [`super::types::TypeLookup::variant_cases_at`].
    pub(super) fn lookup_variant_cases_at(&self, site: Option<AstId>) -> Option<&VariantInfo> {
        self.type_lookup().variant_cases_at(site)
    }

    pub(super) fn lookup_flags_members_at(&self, site: Option<AstId>) -> Option<&FlagsInfo> {
        self.type_lookup().flags_members_at(site)
    }

    /// [`Self::lookup_flags_members_at`] through a newtype: the base's members
    /// paired with the type the qualifier named, so `M::none()` on
    /// `type M = Perm` reads Perm's members and yields an `M`. The second slot
    /// is `None` when the qualifier owns the members itself.
    pub(super) fn flags_members_through_newtype(
        &self,
        def: DefId,
    ) -> Option<(FlagsInfo, Option<TypeId>)> {
        let lookup = self.type_lookup();
        if let Some((base, named)) = types::newtype_member_owner(&lookup, &self.tysys, def) {
            return Some((lookup.flags_members_of(base)?.clone(), Some(named)));
        }
        Some((lookup.flags_members_of(def)?.clone(), None))
    }

    pub(super) fn lookup_variant_case_of_decl(&self, def: DefId) -> Option<&VariantInfo> {
        self.type_lookup().variant_cases_of(def)
    }

    pub(super) fn lookup_enum_case_of_decl(&self, def: DefId) -> Option<&EnumInfo> {
        self.type_lookup().enum_cases_of(def)
    }

    pub(super) fn lookup_resource_type_of_decl(&self, def: DefId) -> Option<&ResourceInfo> {
        self.type_lookup().resource_type_of(def)
    }

    pub(super) fn lookup_generic_newtype_of_decl(&self, def: DefId) -> Option<&GenericNewtypeInfo> {
        self.type_lookup().generic_newtype_of(def)
    }

    pub(super) fn lookup_newtype_of_decl(&self, def: DefId) -> Option<TypeId> {
        self.type_lookup().newtype_of(def)
    }

    /// The module `node` was written in, which is the module it resolves in
    /// however far its AST has travelled. A synthesized node, carrying no space
    /// of its own, answers with the current module.
    pub(super) fn home_module(&self, node: ast::AstId) -> ModuleSource {
        self.tysys
            .trait_env
            .parse_modules()
            .module_of_space(node.space())
            .cloned()
            .unwrap_or_else(|| self.current_module_source.clone())
    }

    /// The namespace aliases `module` declares. The walk's own are on `sem`,
    /// being built; every other module's are pre-computed on `TraitEnv`.
    pub(super) fn namespace_imports_in<'s>(
        &'s self,
        module: &ModuleSource,
    ) -> Option<&'s trait_env::NamespaceImports> {
        if *module == self.current_module_source {
            return Some(&self.sem.imports.namespace_imports);
        }
        self.tysys.trait_env.namespace_imports(module)
    }

    /// The namespace aliases in scope for `node`: the ones its own module's
    /// author wrote, not the ones in scope where the walk happens to stand.
    pub(super) fn namespace_imports_at(
        &self,
        node: ast::AstId,
    ) -> Option<&trait_env::NamespaceImports> {
        let home = self
            .tysys
            .trait_env
            .parse_modules()
            .module_of_space(node.space())
            .unwrap_or(&self.current_module_source);
        self.namespace_imports_in(home)
    }

    /// Which module the alias `ns` names, as written at `node`.
    pub(super) fn namespace_alias_source(
        &self,
        alias: &str,
        node: ast::AstId,
    ) -> Option<ModuleSource> {
        self.namespace_imports_at(node)?.get(alias).cloned()
    }

    /// `ns::member` written at `node`, as the `ns$member` alias the registries
    /// are keyed by. `None` when `ns` is no namespace alias of `node`'s module.
    pub(super) fn canonical_ns_ref_at(&self, name: &str, node: ast::AstId) -> Option<String> {
        canonical_ns_ref(self.namespace_imports_at(node)?, name)
    }

    /// The head a written type application names. `None` where no declaration
    /// is named: a projection (`Self::Assoc`), or any type that is no application.
    pub(super) fn written_head<'t>(&self, ty: &'t ast::Type) -> Option<WrittenHead<'t>> {
        let (site, name) = match ty {
            ast::Type::Generic(generic) => (generic.id, generic.name.clone()),
            ast::Type::NamespacedGeneric(ns) => {
                self.namespace_alias_source(&ns.namespace, ns.id)?;
                (ns.id, namespace_member_alias(&ns.namespace, &ns.name))
            }
            _ => return None,
        };
        Some(WrittenHead {
            site,
            name,
            args: trait_env::written_arg_nodes(ty),
        })
    }

    /// Run `body` in `module`'s perspective, swapping the current module and its
    /// namespace imports; for callee-scope work only, such as a parameter default.
    pub(super) fn with_module_perspective_for<R>(
        &mut self,
        module: &ModuleSource,
        body: impl FnOnce(&mut Self) -> R,
    ) -> R {
        if self.current_module_source == *module {
            return body(self);
        }
        let namespaces = self
            .tysys
            .trait_env
            .namespace_imports(module)
            .cloned()
            .unwrap_or_default();
        util::replaced(
            self,
            |e| &mut e.current_module_source,
            module.clone(),
            |e| {
                util::replaced(
                    e,
                    |e| &mut e.sem.imports.namespace_imports,
                    namespaces,
                    body,
                )
                .0
            },
        )
        .0
    }

    /// The single sink for every use→def edge, so the
    /// [`scope::Scope::suppress_reference_recording`] gate lives in one place.
    fn insert_reference(&mut self, use_id: AstId, def_id: AstId) {
        if self.annotate_ctx.suppress_reference_recording {
            return;
        }
        self.sem.bindings.references.insert(use_id, def_id);
    }

    /// Record that an identifier resolved to a local binding in the current
    /// module. Both `use_id` and `def_id` live in `current_module_source`.
    pub(super) fn record_reference(&mut self, use_id: AstId, def_id: AstId) {
        self.insert_reference(use_id, def_id);
    }

    /// Record a use→def edge to the definition at `def_id`. The defining
    /// node may live in any module — its `AstId` is globally unique, so the
    /// edge needs no module qualifier; navigation recovers the def's module
    /// from the id via [`crate::semantics::Semantics::module_of_id`].
    pub(super) fn record_reference_to_def(&mut self, use_id: AstId, def_id: AstId) {
        self.insert_reference(use_id, def_id);
    }

    /// The declaration `module` declares under `name`, for the positions no
    /// reference site answers. The module is named by the caller, not searched
    /// for.
    #[expect(
        clippy::disallowed_methods,
        reason = "the table's lookup, read as an identity"
    )]
    pub(super) fn decl_in_module(&self, module: &ModuleSource, name: &str) -> Option<DefId> {
        self.symbols
            .lookup_in_module(module, name)
            .map(|sym| self.tysys.resolutions.defs().def_at(sym.defined_at))
    }

    /// [`Self::decl_in_module`] as a callee identity.
    #[expect(
        clippy::disallowed_methods,
        reason = "`builtin::f`, `ns::f` and a synthesized `panic` name the module they read"
    )]
    fn callee_in_module(&self, module: &ModuleSource, name: &str) -> Option<callee::CalleeRef> {
        Some(self.tysys.callee_of(self.decl_in_module(module, name)?))
    }

    /// Report where `def` is `#[unavailable]`. `true` says the site has its
    /// whole answer: a reserved name carries no signature left to check.
    pub(super) fn report_unavailable(&self, def: DefId, span: Span) -> bool {
        let Some(message) = self.tysys.unavailable.get(&def).cloned() else {
            return false;
        };
        let _ = self.emit(TypeError::Unavailable { message, span });
        true
    }

    /// Record a use→def edge naming `def`, reporting its unavailability so the
    /// shape can stop before checking a signature the declaration does not have.
    pub(super) fn record_reference_to_decl(
        &mut self,
        use_id: AstId,
        def: DefId,
        span: Span,
    ) -> bool {
        let unavailable = self.report_unavailable(def, span);
        let node = self.tysys.resolutions.defs().ast_id(def);
        self.insert_reference(use_id, node);
        unavailable
    }

    /// Record that an identifier resolved to a declared symbol reachable from
    /// the current module under `name` (local item, imported item, imported
    /// namespace member, etc.). Looks up the defining [`AstId`](crate::ast::AstId) through
    /// the symbol table; no-op if the name is not declared.
    #[expect(
        clippy::disallowed_methods,
        reason = "an identifier's use→def edge, where the walk answered no declaration for its site"
    )]
    pub(super) fn record_item_reference_by_name(&mut self, use_id: AstId, name: &str) {
        // The name is spelled at `use_id`, so it means what its own module says
        // it means. A travelled expression otherwise records an edge to a
        // same-named item of whichever module took it.
        let Some(sym) = self.symbol_named(&self.home_module(use_id), name) else {
            return;
        };
        let def_id = sym.defined_at;
        self.insert_reference(use_id, def_id);
    }

    /// Record a case path's `owner` for reify, and its use→def edges; a namespace
    /// path's leading segments are the import's.
    pub(super) fn record_case_path(&mut self, ident: &IdentExpr, owner: DefId, case_ast_id: AstId) {
        self.record_case_owner(ident.id, owner);
        match ident.segments.as_slice() {
            [] => self.record_reference_to_def(ident.id, case_ast_id),
            [_, case] if ident.has_inferred_qualifier() => {
                self.record_reference_to_def(case.id, case_ast_id);
            }
            [prefix, case] => {
                self.record_type_name_reference(prefix.id);
                self.record_reference_to_def(case.id, case_ast_id);
            }
            [.., case] => self.record_reference_to_def(case.id, case_ast_id),
        }
    }

    /// Record a use→def edge from `use_id` to `def_id` (in the current
    /// module) when the defining id is known. Convenience for sites that
    /// receive an `Option<AstId>` from a local variable lookup.
    pub(super) fn record_reference_opt(&mut self, use_id: AstId, def_id: Option<AstId>) {
        if let Some(def_id) = def_id {
            self.record_reference(use_id, def_id);
        }
    }

    /// Record the use→def edge of a type name written at `site`, as the
    /// resolver answered it. `Self` inside an `impl` lands on the declaration
    /// of the type the impl is for; any other binder on its own node.
    pub(in crate::elaborator) fn record_type_name_reference(&mut self, site: AstId) {
        let node = match self.tysys.resolutions.get(site) {
            Resolution::Def(def) => self.tysys.resolutions.defs().ast_id(def),
            Resolution::Binder(binder) => {
                let resolutions = &self.tysys.resolutions;
                let defs = resolutions.defs();
                match defs.of_ast_id(binder) {
                    Some(impl_) if defs.kind(impl_) == DefKind::Impl => {
                        let Some(target) = resolutions.impl_self_decl(binder) else {
                            return;
                        };
                        defs.ast_id(target)
                    }
                    Some(_) | None => binder,
                }
            }
            Resolution::Projection(_) | Resolution::Unresolved => return,
        };
        self.insert_reference(site, node);
    }

    /// Emit `PrivateNamespacedSymbol` when `name` in `target` is out of this
    /// module's reach. A namespace path looks the module up directly, so it
    /// owes the check `use`'s member registration already applies.
    pub(super) fn check_namespaced_visibility(
        &self,
        target: &ModuleSource,
        name: &str,
        span: Span,
    ) {
        let Some(reach) =
            self.symbols
                .visibility_barrier(&self.current_module_source, target, name)
        else {
            return;
        };
        let _ = self.emit(types::TypeError::PrivateNamespacedSymbol {
            name: name.to_string(),
            module_source: target.clone(),
            reach,
            span,
        });
    }

    /// The type the newtype or alias `def` declares, a generic one applied to
    /// its own parameters.
    pub(super) fn newtype_self_type(&mut self, def: DefId) -> Option<tir::TypeId> {
        if let Some(alias) = self.lookup_newtype_of_decl(def) {
            return Some(alias);
        }
        let names: Vec<String> = self
            .lookup_generic_newtype_of_decl(def)?
            .type_params
            .iter()
            .map(|p| p.name.clone())
            .collect();
        let params = names
            .into_iter()
            .zip(0..)
            .map(|(name, index)| {
                self.tysys
                    .type_table
                    .borrow_mut()
                    .make_type_param(def, name, index)
            })
            .collect();
        Some(self.generic_newtype_instance(def, params))
    }

    /// Whether `key` names a newtype's declaration, and not a `flags` one.
    pub(super) fn is_newtype_key(&self, key: &trait_env::ImplTargetKey) -> bool {
        key.decl().is_some_and(|def| {
            self.lookup_generic_newtype_of_decl(def).is_some()
                || self.lookup_newtype_of_decl(def).is_some_and(|ty| {
                    matches!(
                        self.tysys.type_table.borrow().get(ty),
                        tir::ResolvedType::Newtype { .. }
                    )
                })
        })
    }

    /// The type the newtype `key` declares wraps, one link down its chain: the
    /// key its impls answer at, and the type as the declaration writes it.
    /// Keyed on the declaration: a caller reaching the type only through a
    /// namespace (`lib::Q`) has no bare name its frame answers for.
    pub(super) fn newtype_link_target(
        &mut self,
        key: &trait_env::ImplTargetKey,
    ) -> Option<(trait_env::ImplTargetKey, tir::TypeId)> {
        let trait_env::ImplTargetKey::Decl(def) = key else {
            return None;
        };
        let newtype = self.newtype_self_type(*def)?;
        let link = self.tysys.type_table.borrow().get_newtype_base(newtype)?;
        Some((self.receiver_of(link).key().clone(), link))
    }

    /// The declaring node of `receiver::method_name` written qualified.
    ///
    /// The spelling admits both kinds of method: a receiver-less one, which the
    /// static-method index holds, and an instance one whose receiver the call
    /// passes as its first argument (`P::add(&p, 1)`), which it does not. Both
    /// are answered here so that no caller's ladder covers only one kind — a
    /// missed edge lets liveness drop the callee, and reify then emits a call
    /// to a function that was never emitted.
    ///
    /// The receiver is a key the caller resolved from its own reference site.
    /// A second key from another vantage makes the order a silent tiebreak.
    pub(super) fn qualified_method_decl_id(
        &self,
        receiver: &trait_env::ImplTargetKey,
        method_name: &str,
    ) -> Option<DefId> {
        self.qualified_method_decl_ids(receiver, method_name).next()
    }

    /// Every declaration `receiver::method_name` can name, in
    /// [`Self::impl_method_entries`]' order. A caller that must choose reads
    /// them all: one name over several impls is an overload, not a tiebreak.
    pub(super) fn qualified_method_decl_ids(
        &self,
        receiver: &trait_env::ImplTargetKey,
        method_name: &str,
    ) -> impl Iterator<Item = DefId> {
        self.impl_method_entries(receiver, method_name)
            .map(|entry| entry.method_id)
    }

    /// The receiver-less declarations of `method_name` on `receiver`. Several
    /// is an overload that only an argument separates, so a lookup that must
    /// commit to one signature declines rather than deciding it here.
    pub(in crate::elaborator) fn static_method_entries(
        &self,
        receiver: &trait_env::ImplTargetKey,
        method_name: &str,
    ) -> impl Iterator<Item = &trait_env::ImplMethodEntry> {
        self.impl_method_entries(receiver, method_name)
            .filter(|e| !e.has_self)
    }

    /// Every declaration of `method_name` an impl block on `receiver` makes,
    /// receiver-less first. The one walk behind every qualified lookup.
    ///
    /// An inherent declaration shadows a trait impl's of the same kind, as dot
    /// syntax resolves it. The two kinds are not alternatives for one call,
    /// because different argument lists reach them.
    pub(in crate::elaborator) fn impl_method_entries(
        &self,
        receiver: &trait_env::ImplTargetKey,
        method_name: &str,
    ) -> impl Iterator<Item = &trait_env::ImplMethodEntry> {
        let bucket: &[trait_env::ImplMethodEntry] = self
            .tysys
            .trait_env
            .impl_method_index
            .get(receiver)
            .map_or(&[], Vec::as_slice);
        let named = move |entry: &&trait_env::ImplMethodEntry| entry.name == method_name;
        let shadowed = [
            self.tysys.inherent_shadows(receiver, method_name, false),
            self.tysys.inherent_shadows(receiver, method_name, true),
        ];
        let survives = move |entry: &&trait_env::ImplMethodEntry| {
            entry.inherent || !shadowed[usize::from(entry.has_self)]
        };
        let of_kind = move |has_self: bool| {
            bucket
                .iter()
                .filter(named)
                .filter(survives)
                .filter(move |e| e.has_self == has_self)
        };
        of_kind(false).chain(of_kind(true))
    }

    /// Build a [`control_flow::CtrlFlowCtx`] over the currently-active
    /// module's `expression_types` map. Used by the AST-level
    /// missing-return / definite-exit walks, which answer from the recorded
    /// types rather than from a `TirBlock`.
    fn ctrl_flow_ctx(&self) -> control_flow::CtrlFlowCtx<'_> {
        control_flow::CtrlFlowCtx {
            expression_types: &self.sem.types.expression_types,
            type_table: &self.tysys.type_table,
        }
    }

    pub(super) fn ast_return_types_in_block(&self, block: &Block) -> Vec<TypeId> {
        control_flow::return_types_in_block(self.ctrl_flow_ctx(), block)
    }

    pub(super) fn ast_block_always_exits(&self, block: &Block) -> bool {
        divergence::block_always_exits(&self.ctrl_flow_ctx(), block)
    }

    /// Reject an unlabeled `break` / `continue` that no enclosing loop binds.
    /// Called per function, method, and closure body: each is its own label
    /// stack.
    pub(super) fn validate_loop_jumps_ast(&self, body: Option<&Block>) {
        let Some(body) = body else {
            return;
        };
        if let Some((jump, span)) = control_flow::find_unbound_loop_jump(body) {
            let _ = self.emit(types::TypeError::LoopJumpOutsideLoop { jump, span });
        }
    }

    /// Result type of an AST block, read from `expression_types` rather
    /// than from a built `TirBlock`: types `{ … }`, `if` / `match` arms, and
    /// loop and handler bodies with no TIR in hand.
    pub(super) fn ast_block_result_type(&self, block: &Block) -> TypeId {
        control_flow::block_result_type(self.ctrl_flow_ctx(), block)
    }

    /// Recorded type of one AST expression, the single-expression counterpart
    /// of [`Self::ast_block_result_type`]. `None` until the body walk reaches it.
    pub(super) fn ast_expr_type(&self, expr: &Expr) -> Option<TypeId> {
        self.sem.types.expression_types.get(&expr.id()).copied()
    }

    /// Emit when a body cannot produce the result its signature promises. A
    /// sync function returns it; an `export async fn` delivers it with `task
    /// return`. Skipped for a bodyless external and for a body whose every
    /// control path provably exits first.
    ///
    /// The sync analysis is definite-exit, not "contains a `return` somewhere":
    /// accepting one carried by a single `if` branch produced an invalid core
    /// Wasm module. The async one is the opposite — presence, not definite
    /// delivery — because a `task return` under a branch is legitimate, and a
    /// path that misses it is the runtime's to trap on.
    ///
    /// A handler method owes a `resume` on every path whatever it returns:
    /// `return` and `?` are rejected there, so a definite exit is a `resume`
    /// or a divergence.
    pub(super) fn validate_missing_return_ast(
        &self,
        return_type: TypeId,
        func: &ast::Function,
        in_handler_method: bool,
    ) {
        let Some(body) = func.body.as_ref() else {
            return;
        };
        if in_handler_method {
            if !self.ast_block_always_exits(body) {
                let _ = self.emit(types::TypeError::MissingResume {
                    function: func.name.clone(),
                    span: func.span,
                });
            }
            return;
        }
        if func.is_async {
            if !control_flow::block_delivers(body) && !self.ast_block_always_exits(body) {
                let _ = self.emit(types::TypeError::MissingTaskReturn {
                    function: func.name.clone(),
                    span: func.span,
                });
            }
            return;
        }
        self.check_missing_return(return_type, body, func.span);
    }

    /// Emit when `body`, a function's or a closure's, can fall off its end
    /// while it owes a `return_type` value.
    pub(super) fn check_missing_return(&self, return_type: TypeId, body: &Block, span: Span) {
        if return_type == TypeTable::UNIT
            || return_type == TypeTable::NEVER
            || self.ast_block_always_exits(body)
        {
            return;
        }
        let _ = self.emit(types::TypeError::MissingReturn {
            return_type: self.tysys.type_table.borrow().name(return_type),
            span,
        });
    }

    /// Record the resolved [`TypeId`] for the expression at `ast_id` — the
    /// annotation reify reads to set `TirExpr::type_id` without re-inferring.
    /// Skipped for [`TypeTable::ERROR`] and for a type still mentioning
    /// [`TypeTable::UNKNOWN`]: both mark a result the body walk will revisit, and
    /// recording the sentinel would leave an entry reify cannot consume.
    pub(super) fn record_expression_type(&mut self, ast_id: AstId, type_id: TypeId) {
        if type_id == TypeTable::ERROR {
            self.body_faults.typed_an_error |= self.infer_holes.in_body;
            return;
        }
        // An indefinite type IS recorded, because the AST-level
        // block-result-type analysis needs to see an unresolved-null branch to
        // type the block it sits in. Readers that want a *definite*
        // type call `is_indefinite` explicitly: reify's `ann_expression_types`
        // (so a null still falls back to its `expected_type`) and the
        // missing-return walk in `control_flow.rs`.
        self.sem.types.expression_types.insert(ast_id, type_id);
    }

    /// Record a method-dispatch decision, centralised here rather than at the AST
    /// wrapper so every dispatched call leaves one uniform entry. A synthetic
    /// call passes `ast_id == None` and records nothing. Reify feeds the
    /// `function_ref`'s impl and `self_kind` to `adjust_receiver_for_self_kind`
    /// instead of re-running impl lookup.
    pub(super) fn record_method_dispatch(
        &mut self,
        ast_id: Option<AstId>,
        method_def: Option<DefId>,
        function_ref: &tir::FunctionRef,
        self_kind: ast::SelfKind,
        through_referent: bool,
        param_is_mut: Vec<bool>,
        param_defaults: Vec<(String, Option<ast::Expr>)>,
        param_types: Vec<TypeId>,
        return_type: TypeId,
        method_type_args: Vec<TypeId>,
        self_copied_out: Option<sem::types::SelfCopiedOut>,
    ) {
        let Some(ast_id) = ast_id else { return };
        let key = ast_id;
        self.sem.types.method_dispatch.insert(
            key,
            sem::types::MethodDispatch {
                method_def,
                function_ref: function_ref.clone(),
                self_kind,
                through_referent,
                param_is_mut,
                param_defaults,
                param_types,
                return_type,
                method_type_args,
                self_copied_out,
                selection: None,
            },
        );
    }

    /// Record a generic-instantiation decision for the call / struct
    /// literal / variant-ctor at `ast_id`. `type_args`
    /// is the inferred (or explicitly written) concrete type for each
    /// generic parameter in declaration order; `instance_type` is the
    /// `TypeId` of the resulting instance / monomorphic target.
    ///
    /// Skipped when `type_args` is empty (the site is non-generic) so the
    /// map only carries decisions reify needs.
    pub(super) fn record_generic_instantiation(
        &mut self,
        ast_id: AstId,
        type_args: Vec<TypeId>,
        instance_type: TypeId,
    ) {
        self.record_generic_instantiation_with_mangle(ast_id, type_args, instance_type, None);
    }

    /// Variant of [`Self::record_generic_instantiation`] that also stores the
    /// mangled name reify needs to emit on the TIR node. Used by struct
    /// literal / call sites that compute the mangled form anyway; everything
    /// else takes the default `None` through the bare helper above.
    pub(super) fn record_generic_instantiation_with_mangle(
        &mut self,
        ast_id: AstId,
        type_args: Vec<TypeId>,
        instance_type: TypeId,
        mangled_name: Option<String>,
    ) {
        if type_args.is_empty() && mangled_name.is_none() {
            return;
        }
        let key = ast_id;
        self.sem.types.generic_instantiations.insert(
            key,
            sem::types::GenericInstantiation {
                type_args,
                instance_type,
                mangled_name,
                is_union: false,
            },
        );
    }

    /// Record the resolved (type-arg-substituted) parameter types for the
    /// call at `ast_id`, so reify can replay per-argument expected types.
    pub(super) fn record_call_param_types(&mut self, ast_id: AstId, param_types: Vec<TypeId>) {
        let key = ast_id;
        self.sem.types.call_param_types.insert(key, param_types);
    }

    /// Record the capture-analysis result for the closure expression at
    /// `ast_id`. See [`sem::types::ClosureCaptureInfo`].
    pub(super) fn record_closure_captures(
        &mut self,
        ast_id: AstId,
        info: sem::types::ClosureCaptureInfo,
    ) {
        let key = ast_id;
        self.sem.types.closure_captures.insert(key, info);
    }

    /// Record the power-assert capture-slot table for the assert
    /// statement at `ast_id`. See [`sem::types::AssertCaptureInfo`].
    pub(super) fn record_assert_captures(
        &mut self,
        ast_id: AstId,
        info: sem::types::AssertCaptureInfo,
    ) {
        let key = ast_id;
        self.sem.types.assert_captures.insert(key, info);
    }

    /// Record the iterator-path dispatch decision for the for-of
    /// statement at `ast_id`. Tuple / variadic paths
    /// are tagged via [`sem::types::DesugarKind`] alone and leave no
    /// entry here. See [`sem::types::ForOfIteratorInfo`].
    pub(super) fn record_for_of_iterator(
        &mut self,
        ast_id: AstId,
        info: sem::types::ForOfIteratorInfo,
    ) {
        let key = ast_id;
        self.sem.types.for_of_iterator.insert(key, info);
    }

    /// Record the operator-dispatch decision for a binary / index
    /// expression that the elaborator lowered to a trait method call
    /// Absence of a recorded entry signals to reify that the native
    /// [`tir::TirExprKind::Binary`] / [`tir::TirExprKind::Index`] path
    /// was taken instead. See [`sem::types::OperatorDispatch`].
    pub(super) fn record_operator_dispatch(
        &mut self,
        ast_id: AstId,
        info: sem::types::OperatorDispatch,
    ) {
        let key = ast_id;
        self.sem.types.operator_dispatch.insert(key, info);
    }

    /// Record the resolved `IndexAssign` trait dispatch keyed by the
    /// inner `IndexExpr`'s `AstId`. See
    /// [`sem::types::TypeAnnotations::index_assign_dispatch`]. Reify
    /// reads this to emit `receiver.index_assign(idx, value)` for
    /// `arr[i] = v` and `arr[i] OP= v` shapes — separate from the
    /// read-side `operator_dispatch` that carries the `IndexValue` /
    /// `Index` dispatch keyed by the same `AstId`.
    pub(super) fn record_index_assign_dispatch(
        &mut self,
        ast_id: AstId,
        info: sem::types::OperatorDispatch,
    ) {
        let key = ast_id;
        self.sem.types.index_assign_dispatch.insert(key, info);
    }

    /// Record the handler-binding resolution facts keyed by the
    /// [`crate::ast::EffectHandlerBinding`]'s [`AstId`]. Reify
    /// reads this entry to enumerate the `TirHandlerBinding`s
    /// without re-running `collect_effect_impls_for_type` or the
    /// explicit-form `trait_env` validation. See
    /// [`sem::types::HandlerBindingFacts`].
    pub(super) fn record_handler_binding_facts(
        &mut self,
        ast_id: AstId,
        info: sem::types::HandlerBindingFacts,
    ) {
        let key = ast_id;
        self.sem.types.handler_bindings.insert(key, info);
    }

    /// The fq name of a static call's receiver `receiver`, written as `written`.
    ///
    /// An fq name names its subject by the module that declares it, so a
    /// declared type is qualified through the same canonical key the impl
    /// index uses, and a type parameter by the item declaring it.
    pub(super) fn qualified_receiver_name(&self, written: &str, receiver: TypeId) -> FqTypeName {
        let table = self.tysys.type_table.borrow();
        if table.type_param_id(receiver).is_some() {
            return table.fq_type_name(receiver);
        }
        drop(table);
        match self.type_decl_key(receiver) {
            Some(def) => FqTypeName::of_head(self.tysys.resolutions.defs(), def),
            // A type that names no declaration: a shape, or nothing, and the
            // writing module is the only vantage left.
            None => FqTypeName::shape(&self.current_module_source, written),
        }
    }

    /// The name an `impl` block's receiver registers under. One block, one
    /// name: two spellings of it register two templates.
    pub(super) fn impl_receiver_name(&self, impl_block: &ImplBlock) -> FqTypeName {
        self.receiver_name_of_impl(&impl_block.ty, &impl_block.type_params)
    }

    /// [`Self::impl_receiver_name`] from the block's parts. A `&X` block names
    /// `&X`, as an `X` block names `X`: its kind alone is shared with every
    /// other such block.
    pub(super) fn receiver_name_of_impl(
        &self,
        impl_ty: &ast::Type,
        type_params: &[ast::GenericParam],
    ) -> FqTypeName {
        // A function type's name is its whole signature, `mut` and effects
        // included, as `TypeTable::fn_receiver_name` spells a call's receiver.
        if let ast::Type::Function(_) = impl_ty {
            return trait_env::written_type_arg(impl_ty, &self.tysys.resolutions);
        }
        if RefKind::from_ast(impl_ty).is_some() {
            let target = trait_env::written_type_arg(impl_ty, &self.tysys.resolutions);
            if Receiver::ref_to(&target).is_some() {
                return if type_params.is_empty() {
                    target
                } else {
                    target.head_only()
                };
            }
        }
        let resolutions = &self.tysys.resolutions;
        match head_site(impl_ty).map(|site| resolutions.get(site)) {
            Some(Resolution::Def(def)) => FqTypeName::of_head(resolutions.defs(), def),
            Some(Resolution::Binder(binder)) => {
                trait_env::written_binder(binder, &self.get_type_name(impl_ty), resolutions)
            }
            // A builtin shape, or a head that names nothing: the writing
            // module is the only vantage left.
            Some(Resolution::Projection(_) | Resolution::Unresolved) | None => {
                FqTypeName::shape(&self.current_module_source, &self.get_type_name(impl_ty))
            }
        }
    }

    /// The declaration `ns::Name` reaches from the module that wrote it at
    /// `site`. A travelled expression is walked in another module, which may
    /// import another `ns`.
    ///
    /// A namespace import enters its module's declarations under `ns$Name`
    /// aliases, so this is the import tier answering the qualification the
    /// programmer wrote — the same answer the resolve walk gives `ns::Name` in
    /// type position, rather than a second lookup beside it.
    #[expect(clippy::disallowed_methods, reason = "the import tier's own entry")]
    pub(super) fn namespace_member(
        &self,
        site: AstId,
        namespace: &str,
        name: &str,
    ) -> Option<DefId> {
        self.tysys.resolutions.imported_as(
            &self.home_module(site),
            &namespace_member_alias(namespace, name),
        )
    }

    /// The declared name of the trait `trait_name` refers to at `site`, past a
    /// `use … as` or `ns$Trait` alias.
    pub(super) fn declared_trait_name(&self, site: Option<AstId>, trait_name: &str) -> String {
        self.decl_key_at(site).map_or_else(
            || trait_name.to_string(),
            |def| self.tysys.resolutions.defs().name(def).to_string(),
        )
    }

    /// The declaration the walk answered at `site`; `None` for a node it never
    /// reached, which only a spelling names.
    pub(crate) fn decl_key_at(&self, site: Option<AstId>) -> Option<DefId> {
        self.tysys.resolutions.declared_if_walked(site?)
    }

    /// Whether `site` names a type declaration.
    pub(crate) fn names_type_at(&self, site: AstId) -> bool {
        self.decl_key_at(Some(site))
            .is_some_and(|def| self.tysys.resolutions.defs().kind(def).is_type())
    }

    /// The trait a reference site names, with the type arguments it writes; one
    /// naming no declaration keeps its spelling.
    pub(super) fn fq_trait_name(&self, ty: &ast::Type) -> FqTraitName {
        let resolutions = &self.tysys.resolutions;
        let head = resolutions.head_decl(ty).map_or_else(
            || FqTraitName::binder(&self.get_type_name(ty)),
            |def| FqTraitName::declared(resolutions.defs(), def),
        );
        head.with_args(trait_env::written_type_args(ty, resolutions))
    }

    /// Record the impl-block resolution facts keyed by the
    /// [`crate::ast::ImplBlock`]'s [`AstId`]. Reify
    /// reads the entry verbatim — no re-resolution of the impl
    /// target, the trait reference, the type params, or the
    /// associated types happens inside `reify_impl`.
    /// See [`sem::types::ImplFacts`].
    pub(super) fn record_impl_facts(&mut self, ast_id: AstId, info: sem::types::ImplFacts) {
        let key = ast_id;
        self.sem.types.impl_facts.insert(key, info);
    }

    fn record_explicit_derive_request(
        &self,
        trait_type: &ast::Type,
        trait_: DefId,
        on_bound: OnBoundTrait,
        target_type_id: TypeId,
        target_type_name: &str,
        span: Span,
    ) {
        if target_type_id == TypeTable::ERROR {
            return;
        }
        if self.tysys.structurally_derivable_for_explicit_request(
            &self.annotate_ctx,
            &self.type_lookup(),
            target_type_id,
            on_bound,
        ) {
            let module_source = self
                .tysys
                .type_table
                .borrow()
                .nominal_head(target_type_id)
                .map(|(_, m)| m)
                .unwrap_or_else(|| {
                    unreachable!("explicit derive marker validated for a non-nominal type")
                });
            self.tysys
                .type_table
                .borrow_mut()
                .record_bound_driven_synth_request_for(target_type_id, &module_source, &trait_);
            return;
        }
        if self.tysys.has_real_trait_impl_for_type(
            &self.annotate_ctx,
            &self.type_lookup(),
            target_type_id,
            trait_,
        ) {
            return;
        }
        let withheld = if on_bound == OnBoundTrait::Default {
            Some(
                self.tysys
                    .default_withheld_note(&self.type_lookup(), target_type_id),
            )
        } else {
            self.tysys
                .comparison_withheld_note(on_bound, target_type_id)
                .or_else(|| {
                    self.tysys
                        .unsourced_note(&self.type_lookup(), target_type_id, trait_)
                })
        };
        if let Some(why) = withheld {
            let _ = self.emit(types::TypeError::MarkerWithheld {
                trait_name: self.get_type_name_full(trait_type),
                type_name: target_type_name.to_string(),
                why,
                span,
            });
            return;
        }
        let reason = self.tysys.trait_unimpl_reason_chain(
            &self.annotate_ctx,
            &self.type_lookup(),
            target_type_id,
            trait_,
            self.tysys.resolutions.defs().name(trait_),
        );
        let _ = self.emit(types::TypeError::ExplicitDeriveNotEligible {
            trait_name: self.get_type_name_full(trait_type),
            type_name: target_type_name.to_string(),
            reason,
            span,
        });
    }

    fn resolve_synthesize_request_marker(
        &mut self,
        impl_block: &ast::ImplBlock,
        struct_name: &str,
    ) {
        let Some(trait_type) = &impl_block.trait_type else {
            return;
        };
        // A head that names no trait was reported where the impl header
        // resolves (`UnknownTraitImpl`); it is no trait to judge here.
        let Some(trait_) = self.tysys.resolutions.impl_trait_decl(trait_type) else {
            return;
        };
        if let Some(on_bound) = self.tysys.on_bound_of(trait_) {
            let target_type_id = self.resolve_type(&impl_block.ty);
            self.record_explicit_derive_request(
                trait_type,
                trait_,
                on_bound,
                target_type_id,
                struct_name,
                impl_block.span,
            );
        } else {
            let _ = self.emit(types::TypeError::UnsupportedSynthesisTrait {
                trait_name: self.get_type_name_full(trait_type),
                type_name: struct_name.to_string(),
                is_display: self.tysys.is_display_trait_of(trait_),
                span: impl_block.span,
            });
        }
    }

    /// Record a coercion decision for the expression at `ast_id`. Called
    /// from each successful `try_coerce_*` sub-helper so every caller of
    /// those helpers (`try_coerce`, `resolve_cast`, the deferred-coercion
    /// fixup in struct-literal resolution, and `resolve_let`'s
    /// struct-to-map path) records the choice at the decision point — no
    /// branch can bypass it.
    pub(super) fn record_coercion(
        &mut self,
        ast_id: AstId,
        kind: sem::types::CoercionKind,
        target_type: TypeId,
    ) {
        let key = ast_id;
        self.sem
            .types
            .coercions
            .insert(key, sem::types::CoercionChoice { kind, target_type });
    }

    /// Record the assignment-target place classification for the identifier
    /// at `ast_id`. Called from [`Self::resolve_ident`] at each
    /// site that resolves to a place (local / `&mut`-deref-capture / global)
    /// so [`Self::assign_to_target`] can validate l-values and global
    /// mutability from the AST + this fact instead of the now-placeholder
    /// resolved `target.kind`. See [`sem::types::AssignPlace`].
    pub(super) fn record_assign_place(&mut self, ast_id: AstId, place: sem::types::AssignPlace) {
        let key = ast_id;
        self.sem.types.assign_places.insert(key, place);
    }

    /// Record that the case construction at `site` is a case of `owner`.
    pub(super) fn record_case_owner(&mut self, site: AstId, owner: DefId) {
        self.sem.types.case_owners.insert(site, owner);
    }

    /// Look up the recorded assignment-target place classification for the
    /// identifier at `ast_id`. Returns `None` for idents that did not resolve
    /// to a place (functions, variants, enums, flags, constants).
    pub(super) fn assign_place_of(&self, ast_id: AstId) -> Option<&sem::types::AssignPlace> {
        self.sem.types.assign_places.get(&ast_id)
    }

    /// Record a TIR-direct desugar tag for the AST node at `ast_id`.
    /// Called from each `assert` / `matches` / comparison-chain / for-of
    /// / `while` / compound-assignment lowering site so the future
    /// `reify` pass can pick the same expansion path. See
    /// [`sem::types::DesugarKind`].
    pub(super) fn record_desugar(&mut self, ast_id: AstId, kind: sem::types::DesugarKind) {
        let key = ast_id;
        self.sem.types.desugars.insert(key, kind);
    }

    /// Record where the call at `ast_id` reads its callee from, so reify builds
    /// the indirect call from the decision rather than re-deriving it. See
    /// [`sem::types::IndirectCallee`].
    pub(super) fn record_indirect_callee(
        &mut self,
        ast_id: AstId,
        callee: sem::types::IndirectCallee,
    ) {
        self.sem.types.indirect_callees.insert(ast_id, callee);
    }

    /// Bind a name written in source into `ctx`, and record its symbol.
    fn bind_local(
        &mut self,
        ctx: &mut FunctionContext,
        id: AstId,
        name: &str,
        span: Span,
        is_mut: bool,
        type_id: TypeId,
    ) -> u32 {
        let index = ctx.add_local_at(name.to_string(), type_id, is_mut, Some(id), span);
        self.record_local_symbol(id, name, span, is_mut, type_id);
        index
    }

    /// Record a local binding's [`Symbol`] and resolved [`TypeId`] so that
    /// LSP hover on a use site can retrieve the defining name / mutability
    /// and inlay hints can surface the inferred type. Called at each site
    /// where a user-visible local is introduced.
    pub(super) fn record_local_symbol(
        &mut self,
        def_id: AstId,
        name: &str,
        span: Span,
        is_mut: bool,
        type_id: TypeId,
    ) {
        let symbol = Symbol {
            name: name.to_string(),
            kind: SymbolKind::Variable(VariableSymbol { is_mut }),
            defined_at: def_id,
            module: self.current_module_source.clone(),
            visibility: Visibility::Private,
            span: Some(span),
        };
        self.sem.bindings.local_symbols.insert(def_id, symbol);
        self.sem.types.local_types.insert(def_id, type_id);
    }

    /// Field info for the declaration a *written* struct name resolved to.
    ///
    /// `None` where the name reached nothing, or reached something that is no
    /// struct — the caller has already diagnosed it and is carrying on.
    pub(super) fn struct_fields_of_written_decl(
        &self,
        decl: Option<DefId>,
    ) -> Option<&StructFieldInfo> {
        self.lookup_struct_fields_of_decl(decl?)
    }

    /// Field info for the struct `def` declares.
    pub(super) fn lookup_struct_fields_of_decl(&self, def: DefId) -> Option<&StructFieldInfo> {
        self.type_lookup().struct_fields_of(def)
    }

    /// Field info for a struct type's head; see
    /// [`TypeLookup::struct_fields_of_head`].
    pub(super) fn lookup_struct_fields_of(&self, head: StructDef) -> Option<&StructFieldInfo> {
        self.type_lookup().struct_fields_of_head(head)
    }

    /// The struct `type_id` is an instance of; see [`TypeSystem::variant_of_type`].
    /// Read through the head, so an anonymous shape answers too.
    pub(super) fn struct_fields_of_type(&self, type_id: TypeId) -> Option<&StructFieldInfo> {
        let head = {
            let table = self.tysys.type_table.borrow();
            match table.get(table.peel_refs(type_id)) {
                ResolvedType::Struct { def, .. } => Some(*def),
                _ => None,
            }
        };
        match head {
            Some(head) => self.lookup_struct_fields_of(head),
            None => self.lookup_struct_fields_of_decl(self.tysys.type_def(type_id)?),
        }
    }

    /// Impl-target key for a receiver whose `TypeId` is known (refs peeled),
    /// read off the type alone: the head [`TypeTable::impl_receiver_key`]
    /// indexes the method form under, so a static and a method call on one
    /// type meet the same impls.
    pub(crate) fn impl_target_of(&self, type_id: tir::TypeId) -> trait_env::ImplTargetKey {
        if let Some(def) = self.type_decl_key(type_id) {
            return trait_env::ImplTargetKey::of_decl(self.tysys.resolutions.defs(), def);
        }
        let tt = self.tysys.type_table.borrow();
        let peeled = tt.peel_refs(type_id);
        match tt.get(peeled) {
            tir::ResolvedType::TypeParam { id } => trait_env::ImplTargetKey::TypeParam {
                owner: id.owner,
                name: tt.param_name(*id).to_string(),
            },
            tir::ResolvedType::Struct {
                def: tir::StructDef::Anon(id),
                ..
            } => trait_env::ImplTargetKey::Undeclared(
                tt.anon_struct_module(*id).clone(),
                tt.anon_struct_mangle(*id),
            ),
            resolved @ tir::ResolvedType::Function { .. } => {
                let name = tt.fn_receiver_name(resolved);
                trait_env::ImplTargetKey::Function {
                    display: name.to_display(),
                    name,
                }
            }
            // A type no declaration answered for: a builtin shape, or one still
            // unsettled or already reported (`unknown`, an inference variable),
            // which keys a bucket no impl is indexed under.
            tir::ResolvedType::Primitive(_)
            | tir::ResolvedType::Unit
            | tir::ResolvedType::Never
            | tir::ResolvedType::Tuple(_)
            | tir::ResolvedType::BuiltinArray(_)
            | tir::ResolvedType::Shared(_)
            | tir::ResolvedType::Struct { .. }
            | tir::ResolvedType::Enum { .. }
            | tir::ResolvedType::Resource { .. }
            | tir::ResolvedType::Variant { .. }
            | tir::ResolvedType::Newtype { .. }
            | tir::ResolvedType::Flags { .. }
            | tir::ResolvedType::Ref(_)
            | tir::ResolvedType::MutRef(_)
            | tir::ResolvedType::InferVar(_)
            | tir::ResolvedType::PackVar { .. }
            | tir::ResolvedType::TypePack { .. }
            | tir::ResolvedType::PackElement { .. }
            | tir::ResolvedType::AssocParam { .. }
            | tir::ResolvedType::AssocTypeProjection { .. }
            | tir::ResolvedType::Unknown
            | tir::ResolvedType::Error => {
                trait_env::ImplTargetKey::Builtin(tt.base_type_name(peeled))
            }
        }
    }

    /// The declaration behind `type_id` (refs peeled), or `None` for a type
    /// parameter, an associated-type projection, an anonymous struct shape and
    /// the other shapes that name none.
    ///
    /// For a generic instance it is the *base* type's declaration — type
    /// arguments are dropped, so it cannot tell `Foo<A>` from `Foo<B>`.
    #[expect(
        clippy::disallowed_methods,
        reason = "a builtin type's declaration is the prelude's, which has no vantage"
    )]
    pub(crate) fn type_decl_key(&self, type_id: tir::TypeId) -> Option<DefId> {
        // No vantage: an import aliasing a builtin's name never steers the type.
        if let Some(name) = self.tysys.builtin_type_name(type_id) {
            return self.tysys.resolutions.prelude_decl(&name);
        }
        let tt = self.tysys.type_table.borrow();
        tt.nominal_def(tt.peel_refs(type_id))
    }

    /// Decl identity of the link in `type_id`'s newtype chain that `impl_name`
    /// declares — the head when an impl is written on the newtype itself, a
    /// base when the newtype inherited it. `None` when no link carries that
    /// name, leaving the caller to fall back to a by-name lookup.
    pub(crate) fn impl_target_decl_key(
        &self,
        type_id: tir::TypeId,
        impl_name: &str,
    ) -> Option<DefId> {
        let mut current = self.tysys.type_table.borrow().peel_refs(type_id);
        loop {
            // `impl_name` is a receiver name, so it carries its declaring
            // module. Build the same form from the candidate declaration
            // rather than taking `impl_name` apart — a name is assembled,
            // never parsed.
            if let Some(key) = self.type_decl_key(current) {
                let defs = self.tysys.resolutions.defs();
                if self.tysys.decl_mangled_name(key) == impl_name
                    || FqTypeName::declared(defs, key).to_mangled() == impl_name
                {
                    return Some(key);
                }
            }
            current = self.tysys.type_table.borrow().link_below(current)?;
        }
    }

    /// Resolve a `with` clause's effect names to TIR `EffectRef`s.
    pub(crate) fn resolve_effects(&self, effects: &[ast::EffectName]) -> Vec<tir::EffectRef> {
        effects
            .iter()
            .map(|effect| {
                self.effect_named_at(Some(effect.id), effect.span, &effect.name)
                    .unwrap_or_else(|| {
                        tir::EffectRef::unresolved(&effect.name, &self.current_module_source)
                    })
            })
            .collect()
    }

    /// The effect `name` names at `site`; one naming no effect is reported.
    pub(crate) fn effect_named_at(
        &self,
        site: Option<AstId>,
        span: Span,
        name: &str,
    ) -> Option<tir::EffectRef> {
        let effect = site.and_then(|site| {
            if let Resolution::Def(def) = self.tysys.resolutions.get(site) {
                self.report_unavailable(def, span);
            }
            self.tysys.resolutions.effect_at(site, name)
        });
        if effect.is_none() {
            let _ = self.emit(TypeError::UnknownEffect {
                name: name.to_string(),
                span,
            });
        }
        effect
    }

    #[expect(
        clippy::disallowed_methods,
        reason = "a `use` names its member in the module it imports from"
    )]
    fn record_use_reference(&mut self, source: &ModuleSource, site: AstId, name: &str) {
        if let Some(sym) = self.symbols.lookup_in_module(source, name) {
            self.record_reference_to_def(site, sym.defined_at);
        }
    }

    /// Record use→def edges for each imported name in `use { a, b as c } from "..."`
    /// declarations, so the cursor on one jumps to its definition.
    fn record_use_specifier_references(&mut self, module: &Module) {
        for use_decl in module.use_decls() {
            let source = resolve_import_with_invocations(
                &mut self.interner.borrow_mut(),
                &self.current_module_source,
                use_decl,
                Some(&self.entry_module_source),
                &self.invocations,
            );
            for use_item in &use_decl.items {
                match use_item {
                    ast::UseItem::Simple {
                        id, name, spelling, ..
                    } => {
                        if let Some(member) = self.symbols.use_item_member(&source, name, spelling)
                        {
                            self.record_use_reference(&source, *id, &member);
                        }
                    }
                    ast::UseItem::InterfaceFunctions {
                        id,
                        interface_name,
                        functions,
                        ..
                    } => {
                        self.record_use_reference(&source, *id, interface_name);
                        for function in functions {
                            let member = name::mangle_local_method(interface_name, &function.name);
                            self.record_use_reference(&source, function.id, &member);
                        }
                    }
                    ast::UseItem::Wildcard | ast::UseItem::Namespace { .. } => {}
                }
            }
        }
    }

    /// Per-module declaration pass: types, signatures, globals and associated
    /// constants. Runs for every module before any [`Self::annotate_module_bodies`].
    pub fn annotate_module_decls(&mut self, module: &'a Module, module_source: ModuleSource) {
        self.current_module_source = module_source.clone();

        // Record use→def edges for names that appear inside `use { ... }` specifiers.
        // These power LSP jump-to-definition when the cursor is on an imported
        // name in the `use` declaration itself.
        self.record_use_specifier_references(module);

        // First pass: collect type definitions
        {
            let _span = self.logger.span("elaborate/collect_types");
            self.collect_types(module);
        }

        // Second pass: collect function signatures (for call resolution)
        {
            let _span = self.logger.span("elaborate/collect_sigs");
            self.collect_function_signatures(module);
        }

        // This module's own globals. The ones it *imports* are filled in
        // afterwards, by the driver: an imported global's type means what the
        // declaring module wrote (`global RK_PROG: NodeKind` names a newtype
        // the importer never brought into scope), and that is a declaration
        // fact — available once every module's decl pass has run, never by
        // re-resolving the declaring module's AST here.
        self.sem.decls.current_module_globals.clear();
        for item in &module.items {
            if let Item::Global(global_decl) = item {
                let ty = self.resolve_type(&global_decl.ty);
                self.sem
                    .decls
                    .current_module_globals
                    .insert(global_decl.name.clone(), (ty, global_decl.mutable));
            }
        }

        // This module's impl-associated constants, each keyed by canonical
        // identity — the impl target's prefix canonicalized here, in the
        // declaring scope — so the driver-merged view cannot collide across
        // same-named types. Lookups canonicalize the queried prefix the
        // same way ([`TypeSystem::associated_constant_of`] and its path / qualified
        // forms).
        self.sem.decls.associated_constants.clear();
        type AssocConstInput = (AstId, Span, DefId, String, ast::Type, ast::Expr, bool);
        let assoc_const_inputs: Vec<AssocConstInput> = module
            .items
            .iter()
            .filter_map(|item| {
                if let Item::Impl(impl_block) = item {
                    Some(impl_block)
                } else {
                    None
                }
            })
            .filter_map(|impl_block| {
                let owner = self.tysys.resolutions.head_decl(&impl_block.ty)?;
                let is_inherent = impl_block.trait_type.is_none();
                Some(impl_block.constants.iter().map(move |assoc_const| {
                    (
                        assoc_const.id,
                        assoc_const.name_span,
                        owner,
                        assoc_const.name.clone(),
                        assoc_const.ty.clone(),
                        assoc_const.value.clone(),
                        is_inherent,
                    )
                }))
            })
            .flatten()
            .collect();
        for (decl, name_span, owner, const_name, ty, value, inherent) in assoc_const_inputs {
            let type_id = self.resolve_type(&ty);
            self.sem.decls.associated_constants.insert(
                (owner, const_name),
                sig::AssocConstSig {
                    decl,
                    name_span,
                    module: module_source.clone(),
                    ty: type_id,
                    value,
                    inherent,
                },
            );
        }

        // Must stay in the decl pass: `Signatures` is assembled once every
        // module's has run, so a body-pass record is invisible to every query.
        self.sem.decls.trait_sigs.clear();
        let trait_decls: Vec<ast::TraitDecl> = module
            .items
            .iter()
            .filter_map(|item| match item {
                Item::Trait(decl) => Some(decl.clone()),
                _ => None,
            })
            .collect();
        for trait_decl in &trait_decls {
            self.resolve_trait_decl(trait_decl);
        }
        // What the effect index reads before any impl walks a body: every
        // method's signature, which a dispatch through a bound instantiates
        // with no impl to read.
        for sig in self.sem.decls.trait_sigs.values() {
            for method in sig.methods.values() {
                let declaration = self.tysys.resolutions.defs().ast_id(method.sig.def);
                let types = &mut self.sem.types;
                types
                    .fn_param_types
                    .insert(declaration, method.sig.decl.param_types.clone());
                types.fn_return_types.insert(
                    declaration,
                    method.sig.decl.return_type.unwrap_or(TypeTable::UNIT),
                );
            }
        }

        // Resolve each `interface` / `resource` declaration's operations in
        // its own frame, so a generic resource's methods see its type params
        // and `Self`.
        self.sem.decls.resource_method_ids.clear();
        let decl_ops: Vec<(AstId, Vec<ast::GenericParam>, Vec<ast::Function>, bool)> = module
            .items
            .iter()
            .filter_map(|item| match item {
                Item::Interface(decl) => Some((decl.id, Vec::new(), decl.methods.clone(), false)),
                Item::Resource(decl) => Some((
                    decl.id,
                    decl.type_params.clone(),
                    decl.methods.clone(),
                    true,
                )),
                _ => None,
            })
            .collect();
        for (decl_id, type_params, methods, is_resource) in decl_ops {
            let defs = std::sync::Arc::clone(self.tysys.resolutions.defs());
            let owner = defs.def_at(decl_id);
            let ops = self.resolve_effect_ops(
                owner,
                &type_params,
                &methods,
                is_resource.then_some(owner),
            );
            for method in &methods {
                let op = defs.def_at(method.id);
                self.sem
                    .decls
                    .resource_method_ids
                    .insert((owner, method.name.clone()), op);
            }
            self.sem.types.effect_ops.insert(decl_id, ops);
        }

        // Before any body, so a same-module forward reference (`outer<T>`
        // calling `inner<T>` defined later in the file) infers its type
        // arguments from `inner`'s signature at the call site.
        let mut function_sigs: IndexMap<DefId, Rc<sem::decls::FunctionSig>> = IndexMap::default();
        for func in module.functions() {
            let def = self.tysys.def_at(func.id);
            let sig = self.record_function_sig(func);
            let types = &mut self.sem.types;
            types.function_effects.insert(func.id, sig.effects.clone());
            types
                .fn_param_types
                .insert(func.id, sig.decl.param_types.clone());
            types
                .fn_return_types
                .insert(func.id, sig.decl.return_type.unwrap_or(TypeTable::UNIT));
            function_sigs.insert(def, Rc::new(sig));
        }
        for item in &module.items {
            match item {
                Item::Impl(impl_block) => self.record_impl_decls(impl_block),
                Item::Struct(struct_decl) => self.record_struct_field_types(struct_decl),
                _ => {}
            }
        }
        self.sem.decls.function_sigs = function_sigs;
    }

    /// Per-module body walk (`annotate_bodies`): resolves every item body,
    /// recording types / dispatch / signatures / desugar facts and emitting
    /// diagnostics, but builds no TIR — reify (`reify_module`) is the sole
    /// `TirModule` producer, and it reads these facts. Requires
    /// [`Self::annotate_module_decls`] to have populated this module's
    /// `ModuleSemantics` first.
    pub fn annotate_module_bodies(&mut self, module: &'a Module, module_source: ModuleSource) {
        self.current_module_source = module_source;
        let _resolve_funcs_span = self.logger.span("elaborate/resolve_funcs");

        let mut test_count = 0usize;
        for item in &module.items {
            self.as_body(BodyKey::of_item(item), |this| {
                this.annotate_item_decl(item, module, &mut test_count);
            });
            self.annotate_item_bodies(item);
        }
    }

    /// Walk the function bodies `item` holds, each a body of its own.
    fn annotate_item_bodies(&mut self, item: &'a Item) {
        match item {
            Item::Function(func) => self.resolve_function(func),
            Item::Impl(impl_block) => self.resolve_impl_item(impl_block),
            Item::Trait(trait_decl) => self.resolve_trait_bodies(trait_decl),
            // An operation's default body is walked as the function reify
            // will emit it as, so its facts land under the same `AstId` every
            // other function's do.
            Item::Interface(effect_decl) => {
                for method in default_impl_methods(&effect_decl.name, &effect_decl.methods) {
                    self.resolve_function(&method);
                }
            }
            Item::Resource(resource_decl) => {
                let resource = self.tysys.def_at(resource_decl.id);
                let resource_type = self.tysys.type_table.borrow_mut().make_resource(resource);
                for method in default_impl_methods(&resource_decl.name, &resource_decl.methods) {
                    self.resolve_resource_default(&method, resource_type);
                }
            }
            Item::Use(_)
            | Item::Struct(_)
            | Item::Enum(_)
            | Item::Variant(_)
            | Item::Flags(_)
            | Item::Newtype(_)
            | Item::TupleTypeDecl(_)
            | Item::BuiltinTypeDecl(_)
            | Item::World(_)
            | Item::Test(_)
            | Item::Global(_)
            | Item::Error(_) => {}
        }
    }

    /// Walk what `item` declares outside its function bodies: field and
    /// parameter defaults, a global's initializer, a test.
    fn annotate_item_decl(&mut self, item: &'a Item, module: &'a Module, test_count: &mut usize) {
        ForwardDefaults(self).visit_item(item);
        TypeReferences(self).visit_item(item);
        if let Item::Struct(ast::StructDecl { id, .. })
        | Item::Variant(ast::VariantDecl { id, .. })
        | Item::Newtype(ast::Newtype { id, .. }) = item
            && let Some(def) = self.tysys.resolutions.defs().of_ast_id(*id)
        {
            self.type_param_defaults_are_ordered(def);
        }
        match item {
            Item::Struct(struct_decl) => {
                self.resolve_struct(struct_decl);
            }
            Item::Trait(trait_decl) => {
                self.resolve_trait_param_defaults(trait_decl);
            }
            Item::Variant(variant_decl) => {
                self.resolve_variant_decl(variant_decl);
            }
            Item::Test(test_decl) => {
                self.resolve_test_decl(test_decl, *test_count, module.has_todo());
                *test_count += 1;
            }
            Item::Global(global_decl) => {
                self.resolve_global(global_decl);
            }
            Item::Interface(effect_decl) => {
                self.reject_unsupported_operation_clauses(
                    &effect_decl.name,
                    &effect_decl.methods,
                    OperationOwner::Interface,
                );
                self.resolve_operation_param_defaults(
                    self.tysys.def_at(effect_decl.id),
                    &[],
                    &effect_decl.methods,
                    None,
                );
            }
            Item::Resource(resource_decl) => {
                self.record_decl_type_params(resource_decl.id, &resource_decl.type_params);
                self.reject_unsupported_operation_clauses(
                    &resource_decl.name,
                    &resource_decl.methods,
                    OperationOwner::Resource {
                        has_host: resource_decl.has_host(),
                        generic: !resource_decl.type_params.is_empty(),
                    },
                );
                let resource = self.tysys.def_at(resource_decl.id);
                self.resolve_operation_param_defaults(
                    resource,
                    &resource_decl.type_params,
                    &resource_decl.methods,
                    Some(resource),
                );
            }
            // Reify rebuilds an enum, flags or newtype from the AST and the
            // decl tables, so the body walk records nothing for them.
            Item::Use(_)
            | Item::Function(_)
            | Item::Impl(_)
            | Item::Enum(_)
            | Item::Flags(_)
            | Item::Newtype(_)
            | Item::TupleTypeDecl(_)
            | Item::BuiltinTypeDecl(_)
            | Item::World(_)
            | Item::Error(_) => {}
        }
    }

    /// The impl header's trait, named at the target it writes.
    pub(super) fn impl_block_trait_name(&self, impl_block: &ast::ImplBlock) -> Option<FqTraitName> {
        let trait_type = impl_block.trait_type.as_ref()?;
        let fq = self.fq_trait_name(trait_type);
        Some(self.tysys.trait_env.fq_trait_named_by_impl(
            fq,
            &impl_block.ty,
            &self.tysys.resolutions,
        ))
    }

    /// Bind `Self` to the impl's target and the impl's associated types in
    /// this frame, so `Self::Assoc` reads what the block binds.
    pub(super) fn bind_impl_self(
        &mut self,
        impl_block: &ast::ImplBlock,
        trait_name: Option<&FqTraitName>,
    ) {
        let target_type_id = self.resolve_type(&impl_block.ty);
        let declaring_trait = trait_name.and_then(|fq| self.tysys.trait_env.trait_def_of_fq(fq));
<<<<<<< HEAD
        self.set_self_binding(SelfBinding {
            type_id: target_type_id,
            declaring_trait,
        });
        self.bind_impl_assoc_types(impl_block);
||||||| 1df3b9a9f32
        self.set_self_binding(SelfBinding {
            type_id: target_type_id,
            declaring_trait,
        });
        // The header names one instantiation whatever it binds, so the
        // arguments are resolved once rather than per associated type.
        let impl_trait_ref = impl_block
            .trait_type
            .as_ref()
            .zip(trait_name.and_then(FqTraitName::canonical))
            .map(|(written, trait_key)| self.impl_trait_ref(written, &impl_block.ty, trait_key));
        // A slot only the trait reference names (`T` in `impl<T> Tr<T> for
        // Host`) leaves the header generic over a concrete target.
        let is_concrete = {
            let tt = self.tysys.type_table.borrow();
            std::iter::once(target_type_id)
                .chain(impl_trait_ref.iter().flat_map(|r| r.args.iter().copied()))
                .all(|ty| !tt.contains_type_param(ty))
        };
        for (name, type_id) in self.bind_impl_assoc_types(impl_block) {
            let Some(trait_ref) = impl_trait_ref.clone() else {
                continue;
            };
            if is_concrete {
                self.tysys
                    .type_table
                    .borrow_mut()
                    .register_assoc_type_resolution(target_type_id, trait_ref, name, type_id);
            } else {
                // A generic impl registers the definition instead, which the
                // monomorphizer reads to answer an instance.
                let (base_decl, target_ref) = {
                    let tt = self.tysys.type_table.borrow();
                    (tt.decl_of_type(target_type_id), tt.ref_kind(target_type_id))
                };
                let ref_blanket_param = {
                    let tt = self.tysys.type_table.borrow();
                    tt.ref_pointee(target_type_id)
                        .filter(|&referent| tt.type_param_id(referent).is_some())
                };
                let impl_def = self.tysys.def_at(impl_block.id);
                if let (Some(param), Some(kind)) = (ref_blanket_param, target_ref) {
                    self.tysys
                        .type_table
                        .borrow_mut()
                        .register_ref_blanket_assoc_type_def(
                            trait_ref, kind, name, param, type_id, impl_def,
                        );
                } else if let Some(base_decl) = base_decl {
                    self.tysys
                        .type_table
                        .borrow_mut()
                        .register_generic_assoc_type_def(
                            base_decl,
                            target_ref,
                            trait_ref,
                            name,
                            type_id,
                            Some(impl_def),
                        );
                }
            }
        }
=======
        self.set_self_binding(SelfBinding::of_static(target_type_id, declaring_trait));
        // The header names one instantiation whatever it binds, so the
        // arguments are resolved once rather than per associated type.
        let impl_trait_ref = impl_block
            .trait_type
            .as_ref()
            .zip(trait_name.and_then(FqTraitName::canonical))
            .map(|(written, trait_key)| self.impl_trait_ref(written, &impl_block.ty, trait_key));
        // The instance `Self` stands on is this impl's: a clause it owes,
        // read at those arguments, reads its bindings.
        if let Some(trait_ref) = &impl_trait_ref {
            self.stand_at_trait_args(trait_ref);
        }
        // A slot only the trait reference names (`T` in `impl<T> Tr<T> for
        // Host`) leaves the header generic over a concrete target.
        let is_concrete = {
            let tt = self.tysys.type_table.borrow();
            std::iter::once(target_type_id)
                .chain(impl_trait_ref.iter().flat_map(|r| r.args.iter().copied()))
                .all(|ty| !tt.contains_type_param(ty))
        };
        for (name, type_id) in self.bind_impl_assoc_types(impl_block) {
            let Some(trait_ref) = impl_trait_ref.clone() else {
                continue;
            };
            if is_concrete {
                self.tysys
                    .type_table
                    .borrow_mut()
                    .register_assoc_type_resolution(target_type_id, trait_ref, name, type_id);
            } else {
                // A generic impl registers the definition instead, which the
                // monomorphizer reads to answer an instance.
                let (base_decl, target_ref) = {
                    let tt = self.tysys.type_table.borrow();
                    (tt.decl_of_type(target_type_id), tt.ref_kind(target_type_id))
                };
                let ref_blanket_param = {
                    let tt = self.tysys.type_table.borrow();
                    tt.ref_pointee(target_type_id)
                        .filter(|&referent| tt.type_param_id(referent).is_some())
                };
                let impl_def = self.tysys.def_at(impl_block.id);
                if let (Some(param), Some(kind)) = (ref_blanket_param, target_ref) {
                    self.tysys
                        .type_table
                        .borrow_mut()
                        .register_ref_blanket_assoc_type_def(
                            trait_ref, kind, name, param, type_id, impl_def,
                        );
                } else if let Some(base_decl) = base_decl {
                    self.tysys
                        .type_table
                        .borrow_mut()
                        .register_generic_assoc_type_def(
                            base_decl,
                            target_ref,
                            trait_ref,
                            name,
                            type_id,
                            Some(impl_def),
                        );
                }
            }
        }
>>>>>>> origin/main
    }

    /// Resolve an `impl` block item: register its type-param scope, record
    /// the impl facts, resolve its methods, and synthesise trait default
    /// methods. The guard restores the parent context on every exit path,
    /// including the synthesize-request early return.
    fn resolve_impl_item(&mut self, impl_block: &ast::ImplBlock) {
        let struct_name = self.get_type_name(&impl_block.ty);
        let impl_owner = self.tysys.resolutions.defs().def_at(impl_block.id);
        let mut scope = self.enter_impl_scope(impl_block);
        let trait_name = scope.impl_block_trait_name(impl_block);

        if impl_block.is_synthesize_request {
            scope.as_body(None, |scope| {
                scope.resolve_synthesize_request_marker(impl_block, &struct_name);
            });
            return;
        }

        // Reify reads a constant's body facts under this module's
        // perspective, so this module must be the one that records them.
        let mut scope = scope;
        for constant in &impl_block.constants {
            scope.as_body(None, |scope| {
                let declared = scope.resolve_type(&constant.ty);
                let mut ctx = FunctionContext::new(
                    declared,
                    global_name(&scope.current_module_source, &constant.name),
                );
                scope.resolve_expr(&constant.value, &mut ctx, Some(declared));
            });
        }

        // Collect explicitly provided method names
        let provided_method_names: Vec<String> =
            impl_block.methods.iter().map(|m| m.name.clone()).collect();

        let impl_is_concrete = scope
            .tysys
            .impl_is_concrete_instantiation(&impl_block.ty, &impl_block.type_params);
        for method in &impl_block.methods {
            // Records-only: reify emits the method `TirFunction`
            // from the recorded signature facts + the AST.
            let method_def = scope.tysys.def_at(method.id);
            let recorded_sig = scope
                .tysys
                .signatures
                .method_sig(method_def)
                .cloned()
                .expect("the decl pass records every impl-declared method's canonical signature");
            scope.as_body(Some(BodyKey::Own(method.id)), |scope| {
                scope.resolve_method(
                    method,
                    &struct_name,
                    &impl_block.ty,
                    trait_name.as_ref(),
                    impl_block.trait_type.as_ref(),
                    impl_is_concrete,
                    &impl_block.type_params,
                    Some(&recorded_sig),
                    impl_owner,
                );
            });
        }

        // For trait impls, synthesize TIR functions for default methods not
        // explicitly provided in the impl block. `trait_name` carries the
        // mangled form ("Maker<i32>") used for method naming; its canonical
        // head is the declaration whose bodies these are, so a second `Maker`
        // in this frame supplies none of them.
        if let (Some(trait_n), Some(trait_ast)) =
            (trait_name.as_ref(), impl_block.trait_type.as_ref())
        {
            let default_methods: Vec<std::rc::Rc<ast::Function>> = trait_n
                .canonical()
                .and_then(|decl| scope.tysys.trait_sig_of(&decl))
                .map(|trait_sig| {
                    trait_sig
                        .default_methods()
                        .filter(|(name, _)| {
                            !provided_method_names
                                .iter()
                                .any(|provided| provided == name)
                        })
                        .map(|(_, body)| std::rc::Rc::clone(body))
                        .collect()
                })
                .unwrap_or_default();

            // One default body serves every impl taking it, so each impl records its
            // per-node facts apart.
            for default_method in &default_methods {
                let ((), facts) = scope.with_lent_semantics(|scope| {
                    let body = BodyKey::Inherited {
                        block: impl_block.id,
                        method: default_method.id,
                    };
                    scope.as_body(Some(body), |scope| {
                        scope.resolve_method(
                            default_method,
                            &struct_name,
                            &impl_block.ty,
                            Some(trait_n),
                            Some(trait_ast),
                            impl_is_concrete,
                            &impl_block.type_params,
                            None,
                            impl_owner,
                        );
                    });
                });
                scope
                    .sem
                    .default_method_facts
                    .insert((impl_block.id, default_method.id), facts);
            }
        }
    }

    /// Record what `reify_impl` reads back verbatim of an impl block, in the
    /// block's scope.
    pub(super) fn record_impl_block_facts(
        &mut self,
        impl_block: &ast::ImplBlock,
        trait_name: Option<FqTraitName>,
    ) {
        let self_type = self.resolve_type(&impl_block.ty);
        // `reify_impl_default_methods` recomputes a default method's name
        // from `qualified_struct_name`, so it must be what this block's
        // methods are recorded under, or the block writes two templates.
        let qualified_struct_name = self.impl_receiver_name(impl_block);
        let receiver = match RefKind::from_ast(&impl_block.ty) {
            Some(kind) => Receiver::of_ref_impl(kind, &qualified_struct_name),
            None => Receiver::Type(qualified_struct_name.clone()),
        };
        let is_ref_impl = receiver.ref_kind().is_some();
        // Concrete type args of the impl's trait reference
        // (`impl Future<i32>` → `[i32]`), resolved in the impl's type-param
        // scope so generic impls round-trip their `TypeParam` ids. Mirrors
        // `record_impl_sig`.
        let trait_type_args: Vec<tir::TypeId> = match &impl_block.trait_type {
            Some(ast::Type::Generic(generic)) => generic
                .args
                .iter()
                .map(|arg| self.resolve_type(arg))
                .collect(),
            _ => Vec::new(),
        };
        // Concrete-impl owner (`impl List<u8>`, `impl Eq for &Item`): the
        // receiver's qualified mangle, matching call sites (issue #1348).
        let concrete_owner: Option<FqTypeName> = if !qualified_struct_name.references().is_empty()
            && impl_block.type_params.is_empty()
        {
            Some(qualified_struct_name.clone())
        } else if self
            .tysys
            .impl_is_concrete_instantiation(&impl_block.ty, &impl_block.type_params)
        {
            let tt = self.tysys.type_table.borrow();
            let peeled = tt.peel_refs(self_type);
            let is_instantiation = match tt.get(peeled) {
                ResolvedType::Newtype { type_args, .. } => !type_args.is_empty(),
                // The shapes a call site mangles with their arguments.
                _ => tt.nominal_type_args(peeled).is_some(),
            };
            is_instantiation.then(|| tt.fq_type_name(self_type))
        } else {
            None
        };
        self.record_impl_facts(
            impl_block.id,
            sem::types::ImplFacts {
                trait_name,
                trait_type_args,
                is_ref_impl,
                struct_name: qualified_struct_name,
                receiver,
                concrete_owner,
            },
        );
    }

    /// Run `body`, a walk of a trait default body, recording into a fresh
    /// [`ModuleSemantics`], and answer the per-node facts it recorded. The
    /// declarations and imports are this module's own, lent to the walk and
    /// taken back.
    pub(super) fn with_lent_semantics<R>(
        &mut self,
        body: impl FnOnce(&mut Self) -> R,
    ) -> (R, DefaultMethodFacts) {
        let lent = ModuleSemantics {
            imports: std::mem::take(&mut self.sem.imports),
            decls: std::mem::take(&mut self.sem.decls),
            ..ModuleSemantics::default()
        };
        let (result, walked) = util::replaced(self, |e| &mut e.sem, lent, body);
        let ModuleSemantics {
            bindings,
            imports,
            types,
            decls,
            default_method_facts,
            faulted_bodies,
        } = walked;
        assert!(
            default_method_facts.is_empty(),
            "a default method's walk synthesises no default methods of its own"
        );
        assert!(
            faulted_bodies.is_empty(),
            "faults are recorded on the elaborator, not the lent facts"
        );
        self.sem.imports = imports;
        self.sem.decls = decls;
        (result, DefaultMethodFacts { bindings, types })
    }
}

impl TypeSystem {
    /// The impl-associated constant `owner` holds as `name`: its own, or the
    /// one a resource it extends declares. `owner` is the declaration the use
    /// site's qualifier resolved to, never a spelling.
    pub(super) fn associated_constant_of(
        &self,
        owner: DefId,
        name: &str,
    ) -> Option<sig::AssocConstSig> {
        let own = self.signatures.associated_constant(owner, name);
        own.or_else(|| {
            let type_table = self.type_table.borrow();
            let ancestors = type_table.resource_chain(owner).skip(1);
            let (_, constant) = self.signatures.inherited_constant(ancestors, name)?;
            Some(constant)
        })
        .cloned()
    }

    /// [`Self::associated_constant_of`] for a qualified path in expression
    /// position, whose leading segment carries the site that names the owner.
    pub(super) fn associated_constant_of_path(
        &self,
        ident: &ast::IdentExpr,
    ) -> Option<sig::AssocConstSig> {
        let owner = trait_query::assoc_const_owner_of_path(ident, &self.resolutions)?;
        let name = ident.segments.last()?;
        self.associated_constant_of(owner, &name.name)
    }

    /// [`Self::associated_constant_of`] for a pattern's `Type::CONST`
    /// spelling, whose qualifier is a written `ast::Type` with its own site.
    pub(super) fn associated_constant_qualified(
        &self,
        qualifier: Option<&ast::Type>,
        name: &str,
    ) -> Option<sig::AssocConstSig> {
        let owner = trait_query::assoc_const_owner(qualifier, &self.resolutions)?;
        self.associated_constant_of(owner, name)
    }

    /// The canonical signature of the free function the site names.
    pub(super) fn free_function_sig_at(&self, site: AstId) -> Option<&sem::decls::FunctionSig> {
        self.signatures.function_sig(self.free_function_at(site)?)
    }

    /// The free function the reference site `site` names, as the module that
    /// wrote it resolved it (WEP 2026-08-12).
    pub(super) fn free_function_at(&self, site: AstId) -> Option<DefId> {
        let def = self.resolutions.declared_if_walked(site)?;
        (self.resolutions.defs().kind(def) == DefKind::Function).then_some(def)
    }

    /// The declaration `id` declares. See [`crate::defs::DefTable::def_at`].
    pub(super) fn def_at(&self, id: AstId) -> DefId {
        self.resolutions.defs().def_at(id)
    }

    /// The callee identity of the declaration `def`.
    fn callee_of(&self, def: DefId) -> callee::CalleeRef {
        callee::CalleeRef::declared(self.resolutions.defs(), def)
    }

    /// Whether the receiver's own declaration of this name and kind shadows a
    /// trait impl's; every walk reaching both kinds asks here rather than reimplementing it.
    pub(crate) fn inherent_shadows(
        &self,
        receiver: &trait_env::ImplTargetKey,
        method_name: &str,
        has_self: bool,
    ) -> bool {
        self.trait_env
            .impl_method_index
            .get(receiver)
            .is_some_and(|bucket| {
                bucket
                    .iter()
                    .any(|e| e.name == method_name && e.has_self == has_self && e.inherent)
            })
    }

    /// The spelling `def` renders to in a mangled head — its declared name,
    /// with a function-local declaration's disambiguator applied.
    pub(super) fn decl_mangled_name(&self, def: DefId) -> String {
        trait_env::render_decl_name(self.resolutions.defs(), def)
    }

    /// The variant `type_id` is an instance of, or `None` when it is not one. An
    /// instantiated `Option<i32>` answers with the `Option` it was spelled from.
    pub(super) fn variant_of_type(&self, type_id: TypeId) -> Option<&VariantInfo> {
        let def = self.type_def(type_id)?;
        self.data.variant_cases.get(&def)
    }

    /// Each case's payload type of the variant `ty`, typed at this instance.
    pub(super) fn case_payload_types(&self, ty: TypeId) -> Option<Vec<TypeId>> {
        let variant_info = self.variant_of_type(ty)?;
        let mut table = self.type_table.borrow_mut();
        let type_args = table.nominal_type_args(ty).unwrap_or_default();
        let substitution = table.bind_params(&variant_info.type_param_type_ids, &type_args);
        Some(
            variant_info
                .cases
                .iter()
                .map(|c| table.substitute_type_params(c.payload, &substitution))
                .collect(),
        )
    }

    /// The enum `type_id` is, or `None` when it is not one. Asks the type for
    /// its declaration, the way [`Self::variant_of_type`] does.
    pub(super) fn enum_of_type(&self, type_id: TypeId) -> Option<&EnumInfo> {
        let def = self.type_def(type_id)?;
        self.data.enum_cases.get(&def)
    }

    /// The name the prelude declares a primitive, `()`, `!` or the raw
    /// `Array<T>` under.
    fn builtin_type_name(&self, type_id: tir::TypeId) -> Option<String> {
        let tt = self.type_table.borrow();
        match tt.get(tt.peel_refs(type_id)) {
            ResolvedType::Primitive(prim) => Some(prim.as_str().to_string()),
            ResolvedType::Unit => Some(name::UNIT_TYPE_NAME.to_string()),
            ResolvedType::Never => Some(name::NEVER_TYPE_NAME.to_string()),
            ResolvedType::BuiltinArray(_) => Some(name::ARRAY_TYPE_NAME.to_string()),
            ResolvedType::Shared(_) => Some(name::SHARED_TYPE_NAME.to_string()),
            _ => None,
        }
    }
}
