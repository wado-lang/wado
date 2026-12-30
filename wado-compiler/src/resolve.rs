//! Reference resolution: one answer per reference site, recorded under the
//! site's own [`AstId`] because which declaration a spelling means is a fact
//! about the module that wrote it. The only place a name becomes a [`DefId`].
//!
//! See `docs/wep-2026-08-12-declaration-identity.md`.

use std::sync::Arc;

use crate::ast::{self, AstId, AstVisitor, GenericParam, Item, Module, Type};
use crate::bind::expr_references_var;
use crate::compiler_host::{Code, Diagnostic, DiagnosticSpan, Severity};
use crate::defs::{DefId, DefKind, DefTable};
use crate::hashmap;
use crate::hashmap::IndexMap;
use crate::layered::LayeredMap;
use crate::lexer::WILDCARD;
use crate::module_source::ModuleSource;
use crate::name::{
    DeclaredHead, NAMESPACE_MEMBER_SEP, namespace_member_alias, repeat_pack_name,
    split_namespace_member,
};
use crate::reach::Reach;
use crate::signature_reach::head_reach;
use crate::stdlib_snapshot::judged_modules;
use crate::symbol::{GlobalSymbol, Symbol, SymbolKind, SymbolTable};
use crate::tir::{EffectParam, EffectRef};
use crate::token::Span;

/// What a reference site refers to. [`Self::Unresolved`] is never read as a
/// binder: that loses the diagnostic a name reaching nothing deserves.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Resolution {
    /// A declaration.
    Def(DefId),
    /// A type parameter of an enclosing item, named by the parameter's own
    /// node. `Self` binds to the `impl` or `trait` that introduces it.
    Binder(AstId),
    /// An associated type read off a type parameter, named by that parameter's
    /// binder. `T::Assoc` reaches a declaration only once `T` is a type.
    Projection(AstId),
    /// Reaches no declaration.
    Unresolved,
}

/// What a name in a type position denotes where it is written.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Denotes {
    Type,
    /// A declaration sharing the type namespace without being a type, worded
    /// by [`crate::defs::DefKind::non_type_wording`].
    NonType(&'static str),
    /// No declaration, or one outside the type namespace, such as a function.
    Nothing,
}

/// A binder that takes a name already reaching something else. Legal, and
/// reported: the two declarations read alike at the use site.
#[derive(Debug)]
pub struct Shadowing {
    /// The module that wrote the binder.
    pub module: ModuleSource,
    pub name: String,
    /// The binder's own identifier.
    pub span: Span,
    /// What the name reached before this binder took it.
    pub shadowed: Shadowed,
}

/// What a shadowing binder took the name from.
#[derive(Debug, Clone, Copy)]
pub enum Shadowed {
    /// A declaration — a type, a function, a case, whatever the table says.
    Decl(DefId),
    /// An enclosing binder: a type parameter, a function parameter, a `let`.
    Binder,
}

/// A declaration taking a name its own scope already holds, without deriving
/// from the binding it would replace, or a name one pattern binds twice.
#[derive(Debug)]
pub struct Redeclaration {
    /// The module that wrote the declaration.
    pub module: ModuleSource,
    pub name: String,
    /// Where the scope bound the name first.
    pub first: Span,
    /// The redeclaring binder's own identifier.
    pub second: Span,
}

impl From<&Redeclaration> for Diagnostic {
    fn from(r: &Redeclaration) -> Self {
        Diagnostic {
            severity: Severity::Error,
            code: Code::DuplicateDefinition,
            message: format!(
                "cannot redeclare '{}' in the same scope (first defined at {}:{})\n  hint: shadowing is allowed when the new value is derived from the old one (e.g., `let {0} = {0} + 1`)",
                r.name, r.first.line, r.first.column
            ),
            span: Some(DiagnosticSpan::from_span(&r.second, None)),
        }
    }
}

/// A member that a declaration already has, or a field that a literal already
/// gives.
#[derive(Debug)]
pub struct DuplicateMember {
    /// The module that wrote it.
    pub module: ModuleSource,
    /// What the member is, as a diagnostic words it.
    kind: &'static str,
    name: String,
    first: Span,
    second: Span,
}

impl From<&DuplicateMember> for Diagnostic {
    fn from(d: &DuplicateMember) -> Self {
        Diagnostic {
            severity: Severity::Error,
            code: Code::DuplicateDefinition,
            message: format!(
                "duplicate {} '{}' (first written at {}:{})",
                d.kind, d.name, d.first.line, d.first.column
            ),
            span: Some(DiagnosticSpan::from_span(&d.second, None)),
        }
    }
}

/// Every reference site's answer, keyed by the site's own [`AstId`].
#[derive(Debug)]
pub struct Resolutions {
    /// Every declaration in the program. Carried here because this pass is what
    /// produces identities, and a consumer reading an answer needs the table to
    /// render it.
    defs: Arc<DefTable>,
    /// The module scopes, layered. Held here rather than recomputed, so the
    /// site walk and a name-only caller run one implementation and cannot
    /// answer differently.
    scopes: Scopes,
    /// What the walks recorded: this compile's own first, then those of the
    /// snapshots it is served from. A site is in one of them.
    walked: Vec<Arc<Walked>>,
}

/// What walking some modules' reference sites recorded. A module resolves
/// alike in every compile that loads the same parse of it, so a snapshot's
/// walk is shared rather than repeated.
#[derive(Debug, Default)]
struct Walked {
    refs: IndexMap<AstId, Resolution>,
    /// Each module's imports that answered one of its reference sites.
    used_imports: IndexMap<ModuleSource, hashmap::IndexSet<String>>,
    /// Each site spelling a name a `use` gives, an alias or a namespace, and
    /// the node writing that name, which is a site of its own. The alias of a
    /// re-export is spelled by every module importing it, its `use` specifier
    /// included.
    given_names: IndexMap<AstId, AstId>,
    /// Every binder the walk found taking a name that already reached
    /// something. Collected rather than emitted: this pass holds no logger.
    shadowings: Vec<Shadowing>,
    /// Every same-scope redeclaration, collected for the same reason.
    redeclarations: Vec<Redeclaration>,
    /// Every member written twice, collected for the same reason.
    duplicate_members: Vec<DuplicateMember>,
    /// The binders declared `effect`, the only ones that stand for an effect,
    /// each with its name.
    effect_binders: IndexMap<AstId, String>,
    /// Each item-level binder's declaring item: a method's `U` and its impl's
    /// `U` are two parameters, told apart by who declares them.
    binder_owners: IndexMap<AstId, DefId>,
    /// The packs each item declares, by the item and the pack's name.
    packs: hashmap::IndexSet<(DefId, String)>,
    /// Each generic associated type's own binder, which its family owns.
    family_binders: IndexMap<AstId, FamilyBinder>,
    /// The spellings each family declares its parameters under, keyed by the
    /// trait and the associated type: an impl may rename them, and the
    /// declaration's spelling is the one a family binder is named by.
    family_params: IndexMap<(DefId, String), Vec<String>>,
    /// Each `impl` block's reference site for the head of the type it is for,
    /// keyed by the block, where that type has a head.
    impl_heads: IndexMap<AstId, AstId>,
    /// Each `..X` site repeating the non-pack `X`, keyed by the site, and the
    /// pack its signature minted for the repetition's length.
    repeat_packs: IndexMap<AstId, AstId>,
    /// How far each `impl` block's members reach, by the block.
    impl_reaches: IndexMap<DefId, ImplReach>,
}

/// An `impl` block's head reach, and whether the block implements a trait,
/// whose members carry no claim of their own.
#[derive(Debug)]
struct ImplReach {
    head: Reach,
    trait_impl: bool,
}

/// Every `impl` block, those in function bodies included.
struct ImplBlocks<'a>(Vec<&'a ast::ImplBlock>);

impl<'a> AstVisitor<'a> for ImplBlocks<'a> {
    fn visit_item(&mut self, item: &'a Item) {
        if let Item::Impl(block) = item {
            self.0.push(block);
        }
        ast::walk_item(self, item);
    }
}

/// A generic associated type's own parameter, by its slot in the family.
#[derive(Debug)]
struct FamilyBinder {
    family: FamilyTrait,
    assoc: String,
    index: usize,
}

/// The trait whose family a binder belongs to.
#[derive(Debug, Clone, Copy)]
enum FamilyTrait {
    /// The trait declaring the family.
    Declared(DefId),
    /// An impl's binding: the site of the head of the trait the impl names,
    /// which resolves to the trait.
    Implemented(AstId),
}

/// What every module can see, by layer.
///
<<<<<<< HEAD
/// The layers are stored rather than flattened per module: the prelude is in
/// scope everywhere, and copying it into each module's map would cost the
/// prelude's size times the module count for no added answer. A module that
/// has nothing in a tier has no entry there.
||||||| 997066bb66b
/// The layers are stored rather than flattened per module: the prelude is in
/// scope everywhere, and copying it into each module's map would cost the
/// prelude's size times the module count for no added answer.
=======
/// The layers are stored rather than flattened per module: nearly every module
/// imports the prelude, and copying it into each module's map would cost the
/// prelude's size times the module count for no added answer.
>>>>>>> origin/main
#[derive(Debug, Default)]
struct Scopes {
    /// Each module's explicit `use` imports, by the local name — an alias, or a
    /// namespace import's `ns$member`.
    imports: LayeredMap<ModuleSource, IndexMap<String, DefId>>,
    /// Each module's own declarations, including what its own `pub use`
    /// re-exports reach.
<<<<<<< HEAD
    own: LayeredMap<ModuleSource, IndexMap<String, DefId>>,
    /// The prelude's public surface — what `core:prelude` declares and
    /// re-exports — plus the builtin types. In scope in every module without a
    /// `use`, which is what makes `i32` and `List` universal. What an
    /// implementation module declares for its siblings is not in it.
    prelude: Arc<IndexMap<String, DefId>>,
||||||| 997066bb66b
    own: IndexMap<ModuleSource, IndexMap<String, DefId>>,
    /// The prelude's public surface — what `core:prelude` declares and
    /// re-exports — plus the builtin types. In scope in every module without a
    /// `use`, which is what makes `i32` and `List` universal. What an
    /// implementation module declares for its siblings is not in it.
    prelude: IndexMap<String, DefId>,
=======
    own: IndexMap<ModuleSource, IndexMap<String, DefId>>,
    /// The builtin types, `i32` among them, which every module reads without a
    /// `use`.
    builtins: IndexMap<String, DefId>,
    /// The prelude's public surface: what `core:prelude` declares and
    /// re-exports. In scope without a `use` in every module but those in
    /// [`Self::no_prelude`]. What an implementation module declares for its
    /// siblings is not in it.
    prelude: IndexMap<String, DefId>,
    /// The modules carrying `#![no_prelude]`.
    no_prelude: hashmap::IndexSet<ModuleSource>,
>>>>>>> origin/main
    /// The cases the types above bring with them — `Some`, `Ok`, an `enum`
    /// case written bare. Their own tier, under every type tier, because a type
    /// always shadows a same-named case: an imported `FieldKind::List` must not
    /// hide the prelude's `List`.
    cases: LayeredMap<ModuleSource, IndexMap<String, DefId>>,
    prelude_cases: Arc<IndexMap<String, DefId>>,
}

impl Scopes {
    /// What `module` reaches in type position, the nearest tier first: its
    /// imports, then its own declarations, then the builtin types, then the
    /// prelude if it imports it.
    ///
    /// The one implementation of the scope order.
    fn tiers(&self, module: &ModuleSource) -> impl Iterator<Item = &IndexMap<String, DefId>> {
        [
            self.imports.get(module),
            self.own.get(module),
<<<<<<< HEAD
            Some(self.prelude.as_ref()),
||||||| 997066bb66b
            Some(&self.prelude),
=======
            Some(&self.builtins),
            self.imports_prelude(module).then_some(&self.prelude),
>>>>>>> origin/main
        ]
        .into_iter()
        .flatten()
    }

    fn imports_prelude(&self, module: &ModuleSource) -> bool {
        !self.no_prelude.contains(module)
    }

    /// Which declaration `name` reaches from `module` in type position,
    /// ignoring type-parameter binders.
    fn resolve(&self, module: &ModuleSource, name: &str) -> Option<DefId> {
        self.tiers(module).find_map(|tier| tier.get(name).copied())
    }

    /// The import tier alone: what `module` imports under the local `name`.
    fn imported(&self, module: &ModuleSource, name: &str) -> Option<DefId> {
        self.imports.get(module)?.get(name).copied()
    }

    /// [`Self::resolve`], then the case tier.
    ///
    /// A name in value or pattern position can mean a case, which no type
    /// position can; the two orders share every tier but this last one, so they
    /// share the implementation rather than layering a second scope beside it.
    fn resolve_value(&self, module: &ModuleSource, name: &str) -> Option<DefId> {
        self.resolve(module, name)
            .or_else(|| self.case(module, name))
    }

    /// The case tier alone, for a position where a case outranks what the
    /// earlier tiers hold.
    fn case(&self, module: &ModuleSource, name: &str) -> Option<DefId> {
        self.cases
            .get(module)
            .and_then(|m| m.get(name))
            .or_else(|| {
                self.imports_prelude(module)
                    .then(|| self.prelude_cases.get(name))?
            })
            .copied()
    }

    /// The cases the declarations in `from` bring into scope with them.
    ///
    /// A namespace import contributes none. `use ns from "m"` enters `m`'s
    /// declarations under `ns$Name` aliases so that `ns::Name` resolves, and
    /// those are reachable *only* through that qualification — letting their
    /// cases into this tier would answer a bare `Name` with a case the module
    /// can only name as `ns::Name`.
    fn collect_cases(defs: &DefTable, from: &IndexMap<String, DefId>) -> IndexMap<String, DefId> {
        let mut out: IndexMap<String, DefId> = IndexMap::default();
        for (name, def) in from {
            if name.contains(NAMESPACE_MEMBER_SEP) {
                continue;
            }
            if !matches!(
                defs.kind(*def),
                DefKind::Variant | DefKind::Enum | DefKind::Flags
            ) {
                continue;
            }
            for member in defs.members(*def) {
                out.entry(defs.name(*member).to_string()).or_insert(*member);
            }
        }
        out
    }

    #[expect(
        clippy::disallowed_methods,
        reason = "the scope building its own tiers"
    )]
    fn build(
        seed: Option<&Self>,
        served: &hashmap::IndexSet<ModuleSource>,
        modules: &IndexMap<ModuleSource, Module>,
        symbols: &SymbolTable,
        defs: &DefTable,
    ) -> Self {
        let mut out = if let Some(beneath) = seed {
            Self {
                imports: LayeredMap::over(&beneath.imports),
                own: LayeredMap::over(&beneath.own),
                cases: LayeredMap::over(&beneath.cases),
                prelude: Arc::clone(&beneath.prelude),
                prelude_cases: Arc::clone(&beneath.prelude_cases),
            }
        } else {
            let prelude = Self::prelude_surface(symbols, defs);
            Self {
                prelude_cases: Arc::new(Self::collect_cases(defs, &prelude)),
                prelude: Arc::new(prelude),
                ..Self::default()
            }
        };
        for (module, _) in judged_modules(modules, served) {
            let imports: IndexMap<String, DefId> = symbols
                .imports_in(module)
                .map(|(name, sym)| (name.to_string(), defs.def_at(sym.defined_at)))
                .collect();
            let mut own: IndexMap<String, DefId> = symbols
                .get_module_symbols(module)
                .into_iter()
                .map(|sym| (sym.name.clone(), defs.def_at(sym.defined_at)))
                .collect();
            for name in symbols.reexport_names(module) {
                if let Some(sym) = symbols.lookup_in_module(module, &name) {
                    own.entry(name).or_insert(defs.def_at(sym.defined_at));
                }
            }
            // Both tiers bring their cases, imports ranking first for the same
            // reason the type tiers do.
            let mut cases = Self::collect_cases(defs, &imports);
            for (name, def) in Self::collect_cases(defs, &own) {
                cases.entry(name).or_insert(def);
            }
            for (tier, names) in [
                (&mut out.imports, imports),
                (&mut out.own, own),
                (&mut out.cases, cases),
            ] {
                if !names.is_empty() {
                    tier.insert(module.clone(), names);
                }
            }
        }
        out
    }

    /// [`Self::prelude`], as `symbols` states it.
    #[expect(
        clippy::disallowed_methods,
        reason = "the scope building its own tiers"
    )]
    fn prelude_surface(symbols: &SymbolTable, defs: &DefTable) -> IndexMap<String, DefId> {
        // A prelude name is read from modules outside `core:`, so a declaration
        // and a re-export alike must reach that far on their own.
        let prelude = ModuleSource::prelude();
        let mut surface: IndexMap<String, DefId> = IndexMap::default();
        for name in symbols.reexport_names(&prelude) {
            let reexport_reaches = symbols.get_reexport(&prelude, &name).is_some_and(|r| {
                matches!(
                    symbols.reaches().reach(r.visibility, &prelude),
                    Reach::Everywhere
                )
            });
            if reexport_reaches && let Some(sym) = symbols.lookup_in_module(&prelude, &name) {
                surface.insert(name, defs.def_at(sym.defined_at));
            }
        }
        for sym in symbols.get_module_symbols(&prelude) {
            if matches!(symbols.reach_of(sym), Reach::Everywhere) {
                surface
                    .entry(sym.name.clone())
                    .or_insert(defs.def_at(sym.defined_at));
            }
        }
<<<<<<< HEAD
        // A builtin type is universal by nature rather than by export: `i32`
        // names the same thing in a module that imports nothing.
        for (name, id) in symbols.prelude_builtin_types() {
            surface.entry(name.to_string()).or_insert(defs.def_at(id));
        }
        surface
||||||| 997066bb66b
        // A builtin type is universal by nature rather than by export: `i32`
        // names the same thing in a module that imports nothing.
        for (name, id) in symbols.prelude_builtin_types() {
            surface.entry(name.to_string()).or_insert(defs.def_at(id));
        }
        out.prelude = surface;
        out.prelude_cases = Self::collect_cases(defs, &out.prelude);

        for module in modules.keys() {
            let imports: IndexMap<String, DefId> = symbols
                .imports_in(module)
                .map(|(name, sym)| (name.to_string(), defs.def_at(sym.defined_at)))
                .collect();
            let mut own: IndexMap<String, DefId> = symbols
                .get_module_symbols(module)
                .into_iter()
                .map(|sym| (sym.name.clone(), defs.def_at(sym.defined_at)))
                .collect();
            for name in symbols.reexport_names(module) {
                if let Some(sym) = symbols.lookup_in_module(module, &name) {
                    own.entry(name).or_insert(defs.def_at(sym.defined_at));
                }
            }
            // Both tiers bring their cases, imports ranking first for the same
            // reason the type tiers do.
            let mut cases = Self::collect_cases(defs, &imports);
            for (name, def) in Self::collect_cases(defs, &own) {
                cases.entry(name).or_insert(def);
            }
            out.imports.insert(module.clone(), imports);
            out.own.insert(module.clone(), own);
            out.cases.insert(module.clone(), cases);
        }
        out
=======
        out.builtins = symbols
            .builtin_types()
            .map(|(name, id)| (name.to_string(), defs.def_at(id)))
            .collect();
        out.prelude = surface;
        out.prelude_cases = Self::collect_cases(defs, &out.prelude);
        out.no_prelude = modules
            .iter()
            .filter(|(_, module)| module.has_no_prelude())
            .map(|(source, _)| source.clone())
            .collect();

        for module in modules.keys() {
            let imports: IndexMap<String, DefId> = symbols
                .imports_in(module)
                .map(|(name, sym)| (name.to_string(), defs.def_at(sym.defined_at)))
                .collect();
            let mut own: IndexMap<String, DefId> = symbols
                .get_module_symbols(module)
                .into_iter()
                .map(|sym| (sym.name.clone(), defs.def_at(sym.defined_at)))
                .collect();
            for name in symbols.reexport_names(module) {
                if let Some(sym) = symbols.lookup_in_module(module, &name) {
                    own.entry(name).or_insert(defs.def_at(sym.defined_at));
                }
            }
            // Both tiers bring their cases, imports ranking first for the same
            // reason the type tiers do.
            let mut cases = Self::collect_cases(defs, &imports);
            for (name, def) in Self::collect_cases(defs, &own) {
                cases.entry(name).or_insert(def);
            }
            out.imports.insert(module.clone(), imports);
            out.own.insert(module.clone(), own);
            out.cases.insert(module.clone(), cases);
        }
        out
>>>>>>> origin/main
    }
}

impl Resolutions {
    /// Resolve every reference site in every loaded module, each from the
    /// module that wrote it.
    pub fn build(
        modules: &IndexMap<ModuleSource, Module>,
        symbols: &SymbolTable,
        defs: Arc<DefTable>,
    ) -> Self {
        Self::build_seeded(None, &hashmap::IndexSet::default(), modules, symbols, defs)
    }

    /// [`Self::build`], over what the seed recorded for the modules in
    /// `served`, each the parse the seed walked. `defs` continues its table.
    pub fn build_seeded(
        seed: Option<&Self>,
        served: &hashmap::IndexSet<ModuleSource>,
        modules: &IndexMap<ModuleSource, Module>,
        symbols: &SymbolTable,
        defs: Arc<DefTable>,
    ) -> Self {
        let scopes = Scopes::build(
            seed.map(|seed| &seed.scopes),
            served,
            modules,
            symbols,
            &defs,
        );
        let shared = seed.map_or(&[][..], |seed| seed.walked.as_slice());
        let mut own = Walked {
            given_names: symbols.own_specifier_aliases().collect(),
            ..Walked::default()
        };
        let unwalked: Vec<_> = judged_modules(modules, served).collect();
        for &(module_source, module) in &unwalked {
            let mut resolver = Resolver {
                module: module_source,
                symbols,
                defs: &defs,
                binders: Vec::new(),
                first_visible_binder: 0,
                locals: Vec::new(),
                bindings: Vec::new(),
                scopes: &scopes,
                walked: &mut own,
                used_imports: hashmap::IndexSet::default(),
                namespaces: namespace_import_names(module).collect(),
                derived_names: Vec::new(),
                pattern_site: PatternSite::Test,
                pattern_names: None,
                reported_in_pattern: hashmap::IndexSet::default(),
                lint_shadowing: !ast::inner_attrs_allow(
                    module.inner_attributes(),
                    ast::lint::SHADOWED_NAME,
                ),
            };
            for item in &module.items {
                resolver.visit_item(item);
            }
            let used_imports = resolver.used_imports;
            own.used_imports.insert(module_source.clone(), used_imports);
        }
        let mut resolutions = Self {
            defs,
            scopes,
            walked: std::iter::once(Arc::new(own))
                .chain(shared.iter().cloned())
                .collect(),
        };
        let mut blocks = ImplBlocks(Vec::new());
        for (_, module) in unwalked {
            for item in &module.items {
                blocks.visit_item(item);
            }
        }
        let impl_reaches = blocks
            .0
            .into_iter()
            .map(|block| {
                let reach = ImplReach {
                    head: head_reach(&resolutions, block),
                    trait_impl: block.trait_type.is_some(),
                };
                (resolutions.defs.def_at(block.id), reach)
            })
            .collect();
        Arc::get_mut(&mut resolutions.walked[0])
            .expect("nothing shares this compile's own walk yet")
            .impl_reaches = impl_reaches;
        resolutions
    }

    /// What the walk of the module holding it recorded, as `read` finds it.
    fn recorded<'a, T>(&'a self, read: impl Fn(&'a Walked) -> Option<T>) -> Option<T> {
        self.walked.iter().find_map(|walked| read(walked))
    }

    /// How far `def` reaches: its own claim, capped by what encloses it. A
    /// field reaches no further than its struct, a resource's or an
    /// interface's method than its owner, and an `impl` block's member than
    /// the block's head. A trait's method and a trait impl's member claim
    /// nothing of their own, and reach as far as what encloses them.
    #[must_use]
    pub fn reach(&self, def: DefId) -> Reach {
        let own = self.defs.reach(def);
        let Some(parent) = self.defs.parent(def) else {
            return own;
        };
        let (cap, claims) = match self.defs.kind(parent) {
            DefKind::Impl => {
                let block = self
                    .recorded(|w| w.impl_reaches.get(&parent))
                    .expect("every impl block's reach is recorded");
                (block.head.clone(), !block.trait_impl)
            }
            DefKind::Trait => (self.reach(parent), false),
            _ => (self.reach(parent), true),
        };
        if claims {
            self.defs.reaches().meet(&own, &cap)
        } else {
            cap
        }
    }

    /// The pack the signature minted for the `..X` written at `site`, where
    /// `X` names no pack and the spread repeats it.
    #[must_use]
    pub fn repeat_pack(&self, site: AstId) -> Option<AstId> {
        self.recorded(|w| w.repeat_packs.get(&site).copied())
    }

    /// The declaration `Self` stands for inside the `impl` block `impl_`: the
    /// one the head of the type it is for names, past any reference.
    #[must_use]
    pub fn impl_self_decl(&self, impl_: AstId) -> Option<DefId> {
        match self.get(*self.recorded(|w| w.impl_heads.get(&impl_))?) {
            Resolution::Def(def) => Some(def),
            Resolution::Binder(_) | Resolution::Projection(_) | Resolution::Unresolved => None,
        }
    }

    /// The item declaring the binder `binder`; `None` for a generic associated
    /// type's own parameter, which its family owns.
    #[must_use]
    pub fn binder_owner(&self, binder: AstId) -> Option<DefId> {
        self.recorded(|w| w.binder_owners.get(&binder).copied())
    }

    /// Whether the item `owner` declares its parameter `name` as a pack.
    #[must_use]
    pub fn declares_pack(&self, owner: DefId, name: &str) -> bool {
        let pack = (owner, name.to_string());
        self.walked.iter().any(|w| w.packs.contains(&pack))
    }

    /// The family declaring the generic associated type parameter `binder`:
    /// the trait, the associated type, and the spelling the trait declares the
    /// parameter under. `None` for an item's binder, and for one an impl binds
    /// for a family its trait reference does not reach.
    #[must_use]
    pub fn binder_family(&self, binder: AstId) -> Option<(DefId, &str, &str)> {
        let family = self.recorded(|w| w.family_binders.get(&binder))?;
        let trait_ = match family.family {
            FamilyTrait::Declared(def) => def,
            FamilyTrait::Implemented(site) => match self.get(site) {
                Resolution::Def(def) => def,
                Resolution::Binder(_) | Resolution::Projection(_) | Resolution::Unresolved => {
                    return None;
                }
            },
        };
        let key = (trait_, family.assoc.clone());
        let declared = self
            .recorded(|w| w.family_params.get(&key))?
            .get(family.index)?;
        Some((trait_, &family.assoc, declared))
    }

    /// The local names of `module`'s imports that answered one of its
    /// reference sites — an alias, or a namespace import's `ns$member`.
    pub fn used_imports_in(&self, module: &ModuleSource) -> impl Iterator<Item = &str> {
        self.recorded(|w| w.used_imports.get(module))
            .into_iter()
            .flatten()
            .map(String::as_str)
    }

    /// The node writing the alias or namespace name `site` spells, where it
    /// spells one rather than a declaration's own name.
    #[must_use]
    pub fn given_name(&self, site: AstId) -> Option<AstId> {
        self.recorded(|w| w.given_names.get(&site).copied())
    }

    /// Every site spelling the alias or namespace name written at `name`,
    /// itself included.
    pub fn sites_of_given_name(&self, name: AstId) -> impl Iterator<Item = AstId> {
        self.walked
            .iter()
            .flat_map(|w| &w.given_names)
            .filter(move |(_, given)| **given == name)
            .map(|(site, _)| *site)
    }

    /// Every binder that took a name already in scope, in the modules this
    /// compile walked: no lint reports in one a snapshot serves.
    #[must_use]
    pub fn shadowings(&self) -> &[Shadowing] {
        &self.walked[0].shadowings
    }

    /// Every same-scope redeclaration in the modules this compile walked: an
    /// error, which code a snapshot serves has none of.
    #[must_use]
    pub fn redeclarations(&self) -> &[Redeclaration] {
        &self.walked[0].redeclarations
    }

    /// Every member written twice in the modules this compile walked, an error
    /// as [`Self::redeclarations`] are.
    #[must_use]
    pub fn duplicate_members(&self) -> &[DuplicateMember] {
        &self.walked[0].duplicate_members
    }

    /// Every declaration in the program.
    #[must_use]
    pub fn defs(&self) -> &Arc<DefTable> {
        &self.defs
    }

    /// Every declaration `module` explicitly `use`d, by the local name it
    /// wrote — an alias where it wrote one, and the `ns$member` name a
    /// namespace import registers.
    pub fn imports_in(&self, module: &ModuleSource) -> impl Iterator<Item = (&str, DefId)> {
        self.scopes
            .imports
            .get(module)
            .into_iter()
            .flatten()
            .map(|(name, def)| (name.as_str(), *def))
    }

    /// The builtin or prelude declaration of `name`, whatever a module imports
    /// or declares under it.
    #[must_use]
    pub fn prelude_decl(&self, name: &str) -> Option<DefId> {
        (self.scopes.builtins.get(name))
            .or_else(|| self.scopes.prelude.get(name))
            .copied()
    }

    /// Every name in scope without a `use` in a module that imports the
    /// prelude, cases included.
    pub fn prelude_names(&self) -> impl Iterator<Item = (&str, DefId)> {
        self.scopes
            .builtins
            .iter()
<<<<<<< HEAD
            .chain(self.scopes.prelude_cases.iter())
||||||| 997066bb66b
            .chain(&self.scopes.prelude_cases)
=======
            .chain(&self.scopes.prelude)
            .chain(&self.scopes.prelude_cases)
>>>>>>> origin/main
            .map(|(name, def)| (name.as_str(), *def))
    }

    /// The declaration `module` explicitly `use`d under the local name `name`.
    ///
    /// The import tier alone, so an alias answers with what it aliases and a
    /// name the module never imported answers with nothing — the question a
    /// caller asks when the *aliasing* is the point, not what the name means.
    #[must_use]
    pub fn imported_as(&self, module: &ModuleSource, name: &str) -> Option<DefId> {
        self.scopes.imported(module, name)
    }

    /// The declaration `name` refers to as written in `module`, for a spelling
    /// no walk visits — an attribute argument. A reference site reads its own.
    #[must_use]
    pub fn resolve_in(&self, module: &ModuleSource, name: &str) -> Option<DefId> {
        self.scopes.resolve(module, name)
    }

    /// The effect the `with`-clause name at `site` refers to: a parameter for
    /// an `effect` binder, the declaration for an `interface` or resource.
    #[must_use]
    pub fn effect_at(&self, site: AstId, name: &str) -> Option<EffectRef> {
        match self.get(site) {
            Resolution::Binder(binder) => {
                self.recorded(|w| w.effect_binders.get(&binder)).map(|_| {
                    EffectRef::Param(EffectParam {
                        binder,
                        name: name.to_string(),
                    })
                })
            }
            Resolution::Def(def) => self.effect_decl(def),
            Resolution::Projection(_) | Resolution::Unresolved => None,
        }
    }

    /// Every effect parameter the modules this compile walked declare.
    pub fn own_effect_params(&self) -> impl Iterator<Item = EffectParam> + '_ {
        (self.walked[0].effect_binders.iter()).map(|(&binder, name)| EffectParam {
            binder,
            name: name.clone(),
        })
    }

    /// The effect a `with`-clause name written in `module` refers to. Elaboration
    /// reported one reaching none, which stands as a concrete effect of its name.
    #[must_use]
    pub fn effect_named(&self, effect: &ast::EffectName, module: &ModuleSource) -> EffectRef {
        self.effect_at(effect.id, &effect.name)
            .unwrap_or_else(|| EffectRef::unresolved(&effect.name, module))
    }

    /// `def` as an effect, when it declares an `interface` or a resource.
    #[must_use]
    pub fn effect_decl(&self, def: DefId) -> Option<EffectRef> {
        let defs = self.defs();
        defs.kind(def)
            .is_effect()
            .then(|| EffectRef::Concrete(DeclaredHead::new(defs, def)))
    }

    /// Every declaration `module` may name — what each name it can write
    /// reaches, through the one scope order: its `use` imports, then its own
    /// (including what its `pub use` re-exports reach), then the builtin types
    /// and the prelude's.
    ///
    /// A nearer tier shadows a farther one, so a module declaring its own
    /// `Add` reaches that one and not the prelude's. Enumerating the tiers
    /// instead would put both in scope at once, which no name ever resolves to.
    #[must_use]
    pub fn decls_in_scope(&self, module: &ModuleSource) -> hashmap::IndexSet<DefId> {
        let tiers: Vec<_> = self.scopes.tiers(module).collect();
        let mut decls = hashmap::IndexSet::default();
        for (at, tier) in tiers.iter().enumerate() {
            let nearer = &tiers[..at];
            decls.extend(
                tier.iter()
                    .filter(|(name, _)| !nearer.iter().any(|t| t.contains_key(*name)))
                    .map(|(_, def)| *def),
            );
        }
        decls
    }

    /// Whether `def` is one of [`Self::decls_in_scope`], asked without
    /// collecting the rest.
    #[must_use]
    pub fn decl_in_scope(&self, module: &ModuleSource, def: DefId) -> bool {
        self.scopes
            .tiers(module)
            .flatten()
            .any(|(name, &d)| d == def && self.scopes.resolve(module, name) == Some(def))
    }

    /// The local names of `module`'s imports that put `def` in scope there:
    /// each import entry naming it that no nearer tier shadows.
    pub fn imports_admitting<'a>(
        &'a self,
        module: &'a ModuleSource,
        def: DefId,
    ) -> impl Iterator<Item = &'a str> {
        self.imports_in(module)
            .filter(move |&(name, d)| d == def && self.scopes.resolve(module, name) == Some(def))
            .map(|(name, _)| name)
    }

    /// The declaration a reference site names. `None` for a binder, a builtin
    /// shape, an unresolved name, or a site the walk never reached.
    #[must_use]
    pub fn declared(&self, site: AstId) -> Option<DefId> {
        match self.get(site) {
            Resolution::Def(def) => Some(def),
            Resolution::Binder(_) | Resolution::Projection(_) | Resolution::Unresolved => None,
        }
    }

    /// [`Self::declared`] for a consumer that also walks synthesised AST, whose
    /// nodes carry ids no module wrote and no walk answered for.
    #[must_use]
    pub fn declared_if_walked(&self, site: AstId) -> Option<DefId> {
        match self.walked(site)? {
            Resolution::Def(def) => Some(def),
            Resolution::Binder(_) | Resolution::Projection(_) | Resolution::Unresolved => None,
        }
    }

    /// The declaration a bound names: the referent a synthesised bound carries,
    /// else what its site names.
    #[must_use]
    pub fn bound_decl(&self, bound: &ast::TraitBound) -> Option<DefId> {
        bound.resolved.or_else(|| self.declared(bound.id))
    }

    /// The declaration owning what `ident` names: `E` in `[ns::]E::op` through
    /// its site, or the owner of an imported `[ns::]op` through the operation's.
    /// A namespace qualifier declares nothing, so `ns::op` takes the second way.
    #[must_use]
    pub fn operation_owner(&self, ident: &ast::IdentExpr) -> Option<DefId> {
        self.owner_decl(ident)
            .or_else(|| self.defs().parent(self.declared_if_walked(ident.id)?))
    }

    /// The declaration a qualified path's owner segment names: `Color` in
    /// `Color::Red` or `ns::Color::Red`; `None` for a bare name.
    #[must_use]
    pub fn owner_decl(&self, ident: &ast::IdentExpr) -> Option<DefId> {
        self.declared(ident.owner_segment()?.id)
    }

    /// The declaration a written type names at its head.
    #[must_use]
    pub fn head_decl(&self, ty: &ast::Type) -> Option<DefId> {
        head_site(ty).and_then(|site| self.declared(site))
    }

    /// The trait an `impl` header's trait position names: `None` where it names
    /// nothing, or a declaration that is no trait, `interface` or resource.
    #[must_use]
    pub fn impl_trait_decl(&self, trait_type: &ast::Type) -> Option<DefId> {
        self.head_decl(trait_type)
            .filter(|def| self.defs().kind(*def).is_trait_like())
    }

    /// [`Self::head_decl`] for a type that may have been synthesised.
    #[must_use]
    pub fn head_decl_if_walked(&self, ty: &ast::Type) -> Option<DefId> {
        head_site(ty).and_then(|site| self.declared_if_walked(site))
    }

    /// The whole answer for a site the walk reached, `None` for a node it
    /// never saw — the only case for which any other source of truth is honest.
    #[must_use]
    pub fn walked(&self, site: AstId) -> Option<Resolution> {
        self.recorded(|w| w.refs.get(&site).copied())
    }

    /// The answer for a reference site. Total: the walk reaches every site and
    /// a name reaching nothing is [`Resolution::Unresolved`]; panics otherwise.
    #[must_use]
    pub fn get(&self, site: AstId) -> Resolution {
        self.walked(site).unwrap_or_else(|| {
            panic!("every reference site is resolved before elaboration, {site:?} was not")
        })
    }

    /// What the name written in a type position at `site` denotes there.
    #[must_use]
    pub fn denotes(&self, site: AstId) -> Denotes {
        match self.get(site) {
            Resolution::Def(def) => {
                let kind = self.defs().kind(def);
                if kind.is_type() {
                    Denotes::Type
                } else {
                    kind.non_type_wording()
                        .map_or(Denotes::Nothing, Denotes::NonType)
                }
            }
            Resolution::Binder(_) | Resolution::Projection(_) => Denotes::Type,
            Resolution::Unresolved => Denotes::Nothing,
        }
    }
}

/// The names `module`'s namespace imports (`use ns from "…"`) bind.
fn namespace_import_names(module: &Module) -> impl Iterator<Item = (&str, AstId)> {
    module
        .use_decls()
        .flat_map(|decl| &decl.items)
        .filter_map(|item| match item {
            ast::UseItem::Namespace(ns) => Some((ns.name.as_str(), ns.id)),
            _ => None,
        })
}

/// The key a scope answers for `name` written behind `qualifier`.
fn behind(qualifier: &[ast::Ident], name: &str) -> String {
    if qualifier.is_empty() {
        name.to_string()
    } else {
        namespace_member_alias(&ast::joined_segments(qualifier), name)
    }
}

/// `ns::member` written in `module`: through a namespace import, which
/// registers each member under its `ns$member` alias, or through an interface,
/// which names its types.
#[expect(
    clippy::disallowed_methods,
    reason = "the walk resolving a qualified segment"
)]
fn namespace_member(
    symbols: &SymbolTable,
    defs: &DefTable,
    module: &ModuleSource,
    namespace: &str,
    member: &str,
) -> Option<DefId> {
    let alias = namespace_member_alias(namespace, member);
    symbols
        .imported(module, &alias)
        .or_else(|| interface_type(symbols, module, &alias))
        .map(|sym| defs.def_at(sym.defined_at))
}

/// The type a path spelled `Interface$Type` names in `module`: one an
/// interface declares, named through it.
fn interface_type<'s>(
    symbols: &'s SymbolTable,
    module: &ModuleSource,
    key: &str,
) -> Option<&'s Symbol> {
    let (owner, member) = split_namespace_member(key)?;
    symbols.interface_type(module, owner, member)
}

/// The trait an `impl` header names, for a pass that rewrites the AST before
/// [`Resolutions::build`] walks it. It answers as that walk does, through the
/// same scopes, for a head no binder can take.
pub(crate) struct TraitHeads<'a> {
    symbols: &'a SymbolTable,
    defs: &'a DefTable,
    scopes: Scopes,
}

impl<'a> TraitHeads<'a> {
    pub(crate) fn new(
        seed: Option<&Resolutions>,
        served: &hashmap::IndexSet<ModuleSource>,
        modules: &IndexMap<ModuleSource, Module>,
        symbols: &'a SymbolTable,
        defs: &'a DefTable,
    ) -> Self {
        Self {
            symbols,
            defs,
            scopes: Scopes::build(
                seed.map(|seed| &seed.scopes),
                served,
                modules,
                symbols,
                defs,
            ),
        }
    }

    /// The declaration `trait_type`, written in `module`, names.
    pub(crate) fn resolve(&self, module: &ModuleSource, trait_type: &Type) -> Option<DefId> {
        match trait_type {
            Type::Named(named) => self.scopes.resolve(module, &named.name),
            Type::Generic(generic) => self.scopes.resolve(module, &generic.name),
            Type::NamespacedGeneric(ns) => {
                namespace_member(self.symbols, self.defs, module, &ns.namespace, &ns.name)
            }
            _ => None,
        }
    }
}

/// The name an item binds to what it declares: a struct or a variant in its
/// field and payload types, a `trait`, an `impl` or a resource in its body.
const SELF_TYPE: &str = "Self";

/// What a name an item's scope binds stands for.
#[derive(Clone, Copy)]
enum Bound {
    /// A parameter, or the `Self` of a `trait`, an `impl` or a resource, which
    /// each use instantiates.
    Binder(AstId),
    /// The `Self` of a struct or a variant: the declaration itself.
    Decl(DefId),
}

/// Where the pattern being walked sits, which decides what its names do.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PatternSite {
    /// A `match` arm, an `if let` or `while let`, a `matches`: a test whose
    /// names only the construct itself sees.
    Test,
    /// A `let`, with or without `else`, a `for let … of`, a tuple
    /// comprehension: its names enter the enclosing scope.
    Declaration,
}

/// A module's declaration scope: the one implementation of "what does this name
/// mean here", and the only place a name becomes a [`DefId`].
struct Resolver<'a> {
    /// The vantage: the module every name in this walk is written in.
    module: &'a ModuleSource,
    symbols: &'a SymbolTable,
    defs: &'a DefTable,
    /// Binders in scope, innermost last. A name found here is bound by an
    /// enclosing item, and no module scope is consulted for it.
    binders: Vec<IndexMap<String, Bound>>,
    /// The first of `binders` a name may reach. A local struct, or a local
    /// newtype with parameters, raises it past the enclosing items' scopes: it
    /// is elaborated with its own parameters alone, so an outer one is an
    /// unknown type there.
    first_visible_binder: usize,
    /// Items declared inside the function body being walked, innermost block
    /// last. Filled as the walk passes each declaration, because a local item
    /// is visible only after it — like a `let`, and unlike a module-level
    /// declaration.
    locals: Vec<IndexMap<String, DefId>>,
    /// Value bindings in scope — parameters and `let`s, innermost scope last —
    /// each with where it was bound. Held for the shadowing lint, for the
    /// redeclaration check, and for deciding whether an `==` operand or a range
    /// bound reaches a global:
    /// an expression's reference to a local resolves through the elaborator,
    /// not here.
    bindings: Vec<IndexMap<String, Span>>,
    scopes: &'a Scopes,
    /// Where the walk files what it finds.
    walked: &'a mut Walked,
    /// This module's imports, by local name, that answered one of its sites. A
    /// namespace import is held by its own name where a site spells it bare,
    /// as a qualifier the elaborator reads by type (`ns::Case`).
    used_imports: hashmap::IndexSet<String>,
    /// The names this module's namespace imports bind, each with its node.
    namespaces: IndexMap<&'a str, AstId>,
    /// Off under an `#[allow(shadowed_name)]` on any enclosing node, the module
    /// included, and in a `#![generated]` module: a generator's names are not
    /// the user's to rename.
    lint_shadowing: bool,
    /// The names the binder being walked — a `let`, an `if let`, a `while let`
    /// — derives from themselves. Such patterns do not nest, so one slot holds
    /// them.
    derived_names: Vec<String>,
    pattern_site: PatternSite,
    /// While a pattern is walked, the names it has bound, which reach none of
    /// its sites. A name it rebinds from the binding it hides is among them.
    pattern_names: Option<hashmap::IndexSet<String>>,
    /// The names the pattern being walked has reported as redeclared, once
    /// each though every alternative of an or-pattern declares them.
    reported_in_pattern: hashmap::IndexSet<String>,
}

impl Resolver<'_> {
    fn bound(&self, name: &str) -> Option<Bound> {
        self.binders[self.first_visible_binder..]
            .iter()
            .rev()
            .find_map(|scope| scope.get(name).copied())
    }

    fn binder(&self, name: &str) -> Option<AstId> {
        match self.bound(name)? {
            Bound::Binder(id) => Some(id),
            Bound::Decl(_) => None,
        }
    }

    /// What `name` means as the enclosing items bind it, or the items it
    /// encloses in the function body being walked.
    fn resolve_in_items(&self, name: &str) -> Option<Resolution> {
        match self.bound(name) {
            Some(Bound::Binder(id)) => Some(Resolution::Binder(id)),
            Some(Bound::Decl(def)) => Some(Resolution::Def(def)),
            None => self
                .locals
                .iter()
                .rev()
                .find_map(|scope| scope.get(name).copied())
                .map(Resolution::Def),
        }
    }

    /// The declaration a name written in this module refers to. The layers are
    /// ordered, and the order is the rule: the enclosing item's binders, the
    /// module's explicit imports keyed by local name, its own declarations, then
    /// the prelude. Own declarations outranking the prelude is what makes a
    /// local `trait Left` mean itself (#1298).
    fn resolve_value_name(&self, name: &str) -> Resolution {
        if let Some(answer) = self.resolve_in_items(name) {
            return answer;
        }
        self.scopes
            .resolve_value(self.module, name)
            .map_or(Resolution::Unresolved, Resolution::Def)
    }

    fn namespace_member(&self, namespace: &str, member: &str) -> Resolution {
        namespace_member(self.symbols, self.defs, self.module, namespace, member)
            .map_or(Resolution::Unresolved, Resolution::Def)
    }

    /// Record what `namespace::member`, written at `site` as a type or a bound,
    /// refers to. A namespace import registers each member under its
    /// `ns$member` alias, and that is the only spelling naming the declaration
    /// behind it. A binder namespace (`T::Assoc`) is an associated-type
    /// projection, which names no declaration — and neither does a namespace
    /// reaching no member. Resolving the bare member in the writing module
    /// instead would confidently answer with a different declaration that
    /// happens to share the name.
    fn record_qualified(&mut self, site: AstId, namespace: &str, member: &str) {
        let answer = match self.binder(namespace) {
            Some(base) => Resolution::Projection(base),
            None => self.namespace_member(namespace, member),
        };
        self.record(site, &namespace_member_alias(namespace, member), answer);
    }

    fn resolve_name(&self, name: &str) -> Resolution {
        if let Some(answer) = self.resolve_in_items(name) {
            return answer;
        }
        self.scopes
            .resolve(self.module, name)
            .or_else(|| self.interface_type(name))
            .map_or(Resolution::Unresolved, Resolution::Def)
    }

    fn interface_type(&self, key: &str) -> Option<DefId> {
        interface_type(self.symbols, self.module, key).map(|sym| self.defs.def_at(sym.defined_at))
    }

    /// Record what `site`, which named `key` in its scope, refers to.
    fn record(&mut self, site: AstId, key: &str, answer: Resolution) {
        self.note_spelling(site, key, answer);
        self.walked.refs.insert(site, answer);
    }

    /// Note the import that `key`, spelled at `site`, names, where one
    /// answered it.
    fn note_spelling(&mut self, site: AstId, key: &str, answer: Resolution) {
        let given = match answer {
            Resolution::Def(def) => {
                self.note_import(key, def);
                (self.scopes.imported(self.module, key) == Some(def))
                    .then(|| self.symbols.import_alias(self.module, key))
                    .flatten()
            }
            // A bare namespace names no declaration; what it qualifies is the
            // elaborator's to find.
            Resolution::Unresolved => {
                let namespace = self.namespaces.get(key).copied();
                if namespace.is_some() {
                    self.used_imports.insert(key.to_string());
                }
                namespace
            }
            Resolution::Binder(_) | Resolution::Projection(_) => None,
        };
        if let Some(given) = given {
            self.walked.given_names.insert(site, given);
        }
    }

    /// Record what `site` names by `name`, and what its namespace does where it
    /// writes one.
    fn record_behind(&mut self, namespace: Option<&ast::Ident>, site: AstId, name: &str) {
        match namespace {
            Some(ns) => {
                self.record_qualifier(std::slice::from_ref(ns));
                self.record_qualified(site, &ns.name, name);
            }
            None => self.record_name(site, name),
        }
    }

    /// Record what each segment of `path` names. Its last names a type.
    fn record_path(&mut self, path: &[ast::Ident]) {
        let Some((last, qualifier)) = path.split_last() else {
            return;
        };
        self.record_qualifier(qualifier);
        self.record_name(last.id, &behind(qualifier, &last.name));
    }

    /// Record what each segment written ahead of a `::` names.
    fn record_qualifier(&mut self, qualifier: &[ast::Ident]) {
        for (at, segment) in qualifier.iter().enumerate() {
            match &qualifier[..at] {
                [] => self.record_head(segment.id, &segment.name),
                outer => self.record_name(segment.id, &behind(outer, &segment.name)),
            }
        }
    }

    /// Record what `name`, written at `site` as the head of a path, names: a
    /// namespace the module imports, ahead of any other import, declaration or
    /// prelude name it shares its spelling with.
    fn record_head(&mut self, site: AstId, name: &str) {
        if self.resolve_in_items(name).is_none() && self.namespaces.contains_key(name) {
            self.record(site, name, Resolution::Unresolved);
        } else {
            self.record_name(site, name);
        }
    }

    /// Resolve `key` as a type-position name written at `site`, and record it.
    fn record_name(&mut self, site: AstId, key: &str) {
        let answer = self.resolve_name(key);
        self.record(site, key, answer);
    }

    /// Note the import `key` names as used when it is what answered with
    /// `def`, rather than a nearer binder or local item.
    fn note_import(&mut self, key: &str, def: DefId) {
        if self.scopes.imported(self.module, key) == Some(def) {
            self.used_imports.insert(key.to_string());
        } else if let Some((owner, _)) = split_namespace_member(key)
            && self.scopes.imported(self.module, owner).is_some()
        {
            // A `$` key no import holds names no binder or item either, so
            // the imported interface `owner` answered it.
            self.used_imports.insert(owner.to_string());
        }
    }

    /// Note each member `item` declares twice. A field and a method are looked
    /// up apart, and so is every other kind from the rest. An interface's
    /// operations are symbols of the module, whose table reports them. A name
    /// `#[unavailable]` reserves is no method, and may be one's of the other kind.
    fn note_duplicate_members(&mut self, item: &Item) {
        fn methods(all: &[ast::Function]) -> impl Iterator<Item = (&str, Span)> {
            all.iter()
                .filter(|f| !f.is_contract_holder() && f.unavailable().is_none())
                .map(|f| (f.name.as_str(), f.name_span))
        }
        match item {
            Item::Struct(s) => {
                let fields = s.fields.iter().map(|f| (f.name.as_str(), f.name_span));
                self.note_duplicates("field", fields);
            }
            Item::Enum(e) => {
                let cases = e.cases.iter().map(|c| (c.name.as_str(), c.name_span));
                self.note_duplicates("case", cases);
            }
            Item::Variant(v) => {
                let cases = v.cases.iter().map(|c| (c.name.as_str(), c.name_span));
                self.note_duplicates("case", cases);
            }
            Item::Flags(f) => {
                let flags = f.flags.iter().map(|f| (f.name.as_str(), f.name_span));
                self.note_duplicates("flag", flags);
            }
            Item::Resource(r) => self.note_duplicates("method", methods(&r.methods)),
            Item::Trait(t) => {
                let types = t.associated_types.iter();
                self.note_duplicates(
                    "associated type",
                    types.map(|a| (a.name.as_str(), a.name_span)),
                );
                self.note_duplicates("method", methods(&t.methods));
            }
            Item::Impl(i) => {
                let types = i.associated_types.iter();
                self.note_duplicates(
                    "associated type",
                    types.map(|a| (a.name.as_str(), a.name_span)),
                );
                let constants = i.constants.iter();
                self.note_duplicates(
                    "associated constant",
                    constants.map(|c| (c.name.as_str(), c.name_span)),
                );
                self.note_duplicates("method", methods(&i.methods));
            }
            Item::Function(_)
            | Item::Interface(_)
            | Item::Newtype(_)
            | Item::BuiltinTypeDecl(_)
            | Item::TupleTypeDecl(_)
            | Item::World(_)
            | Item::Test(_)
            | Item::Global(_)
            | Item::Use(_)
            | Item::Error(_) => {}
        }
    }

    /// Note each of `members`, all of one `kind`, whose name an earlier one has.
    fn note_duplicates<'m>(
        &mut self,
        kind: &'static str,
        members: impl Iterator<Item = (&'m str, Span)>,
    ) {
        let mut written: IndexMap<&str, Span> = IndexMap::default();
        for (name, span) in members {
            let first = *written.entry(name).or_insert(span);
            if first != span {
                self.walked.duplicate_members.push(DuplicateMember {
                    module: self.module.clone(),
                    kind,
                    name: name.to_string(),
                    first,
                    second: span,
                });
            }
        }
    }

    fn note_family(&mut self, family: FamilyTrait, assoc: &str, params: &[GenericParam]) {
        for (index, param) in params.iter().enumerate() {
            self.walked.family_binders.insert(
                param.id,
                FamilyBinder {
                    family,
                    assoc: assoc.to_string(),
                    index,
                },
            );
        }
    }

    fn push_binders(
        &mut self,
        params: &[GenericParam],
        own_self: Option<Bound>,
        owner: Option<DefId>,
    ) {
        let mut scope: IndexMap<String, Bound> = IndexMap::default();
        if let Some(bound) = own_self {
            scope.insert(SELF_TYPE.to_string(), bound);
        }
        if let Some(owner) = owner {
            let self_binder = match own_self {
                Some(Bound::Binder(id)) => Some(id),
                Some(Bound::Decl(_)) | None => None,
            };
            let declared = params.iter().map(|p| p.id).chain(self_binder);
            self.walked
                .binder_owners
                .extend(declared.map(|binder| (binder, owner)));
            self.walked.packs.extend(
                params
                    .iter()
                    .filter(|p| p.is_pack)
                    .map(|p| (owner, p.name.clone())),
            );
        }
        let mut written: IndexMap<&str, Span> = IndexMap::default();
        for p in params {
            if p.is_written()
                && let Some(&first) = written.get(p.name.as_str())
            {
                self.walked.redeclarations.push(Redeclaration {
                    module: self.module.clone(),
                    name: p.name.clone(),
                    first,
                    second: p.name_span,
                });
            }
            written.entry(p.name.as_str()).or_insert(p.name_span);
            scope.insert(p.name.clone(), Bound::Binder(p.id));
            if p.is_effect {
                self.walked.effect_binders.insert(p.id, p.name.clone());
            }
        }
        self.binders.push(scope);
    }

    fn in_scope(
        &mut self,
        params: &[GenericParam],
        own_self: Option<Bound>,
        owner: Option<DefId>,
        walk: impl FnOnce(&mut Self),
    ) {
        // A param the compiler minted, `with _`'s among them, is fresh per
        // signature and names nothing a reader could confuse.
        for p in params.iter().filter(|p| p.is_written()) {
            self.visit_attributed(&p.attrs, |s| s.check_shadowing(&p.name, p.name_span));
        }
        self.push_binders(params, own_self, owner);
        walk(self);
        self.binders.pop();
    }

    /// Report `name` when it already reaches a declaration or an enclosing
    /// binder.
    fn check_shadowing(&mut self, name: &str, span: Span) {
        if !self.lint_shadowing {
            return;
        }
        let shadowed = if self.bindings.iter().any(|frame| frame.contains_key(name)) {
            Shadowed::Binder
        } else {
            match self.resolve_value_name(name) {
                Resolution::Def(def) => Shadowed::Decl(def),
                Resolution::Binder(_) => Shadowed::Binder,
                // Only a `ns::Name` type site records a projection.
                Resolution::Projection(_) => unreachable!("a value name cannot project"),
                Resolution::Unresolved => return,
            }
        };
        self.walked.shadowings.push(Shadowing {
            module: self.module.clone(),
            name: name.to_string(),
            span,
            shadowed,
        });
    }

    /// Record `name` as bound in the innermost frame, reporting it first unless
    /// the binder being walked derives it from itself.
    fn bind_name(&mut self, name: &str, span: Span) {
        if !self.binder_derives(name) {
            self.check_shadowing(name, span);
        }
        if let Some(frame) = self.bindings.last_mut() {
            frame.insert(name.to_string(), span);
        }
        if let Some(names) = &mut self.pattern_names {
            names.insert(name.to_string());
        }
    }

    /// [`Self::bind_name`] for a declaration — a parameter, or a name a `let`,
    /// `for let … of` or tuple comprehension binds — whose names enter the
    /// innermost scope, reporting a redeclaration instead where one is.
    fn declare_name(&mut self, name: &str, span: Span) {
        if name == WILDCARD {
            return;
        }
        match self.bindings.last().and_then(|frame| frame.get(name)) {
            Some(&first) if self.redeclares(name) => {
                if self.reported_in_pattern.insert(name.to_string()) {
                    self.walked.redeclarations.push(Redeclaration {
                        module: self.module.clone(),
                        name: name.to_string(),
                        first,
                        second: span,
                    });
                }
            }
            _ => self.bind_name(name, span),
        }
    }

    /// [`Self::declare_name`] for a closure parameter, which may take a local
    /// binding's name unreported: it receives its value as an argument, so it
    /// names no second thing a reader has to tell apart. Only the outer frames
    /// exempt it, so a parameter list repeating a name still redeclares it.
    fn declare_closure_param(&mut self, param: &ast::ClosureParam) {
        let (own, outer) = self
            .bindings
            .split_last_mut()
            .expect("a closure's parameters are declared in its own frame");
        if !own.contains_key(&param.name)
            && outer.iter().any(|frame| frame.contains_key(&param.name))
        {
            own.insert(param.name.clone(), param.name_span);
        } else {
            self.declare_name(&param.name, param.name_span);
        }
    }

    /// Whether declaring `name`, which the innermost scope already holds,
    /// redeclares it: always where the pattern being walked bound it, and
    /// otherwise unless the declaring `let` derives it from the binding it
    /// replaces.
    fn redeclares(&self, name: &str) -> bool {
        self.bound_by_pattern(name) || !self.binder_derives(name)
    }

    /// Whether the binder being walked derives `name` from the binding it
    /// replaces.
    fn binder_derives(&self, name: &str) -> bool {
        self.derived_names.iter().any(|derived| derived == name)
    }

    fn bind_pattern_name(&mut self, name: &str, span: Span) {
        match self.pattern_site {
            PatternSite::Test => self.bind_name(name, span),
            PatternSite::Declaration => self.declare_name(name, span),
        }
    }

    /// Walk a pattern standing for a constant: a bare name records the
    /// immutable `global` it reaches, and binds nothing.
    fn visit_constant(&mut self, operand: &ast::Pattern) {
        let ast::Pattern::Ident { id, name, .. } = operand else {
            self.visit_pattern(operand);
            return;
        };
        if let Some(def) = self.immutable_global(name) {
            self.record(*id, name, Resolution::Def(def));
        }
    }

    /// The immutable `global` a bare `name` in an `==` operand or a range
    /// bound reaches, where no binding in scope as the pattern starts has taken
    /// the name.
    fn immutable_global(&self, name: &str) -> Option<DefId> {
        if self.bound_before_pattern(name) {
            return None;
        }
        let Resolution::Def(def) = self.resolve_value_name(name) else {
            return None;
        };
        matches!(
            self.symbols
                .get(&self.defs.ast_id(def))
                .map(|sym| &sym.kind),
            Some(SymbolKind::Global(GlobalSymbol { is_mut: false }))
        )
        .then_some(def)
    }

    fn bound_before_pattern(&self, name: &str) -> bool {
        let Some((innermost, outer)) = self.bindings.split_last() else {
            return false;
        };
        outer.iter().any(|frame| frame.contains_key(name))
            || (innermost.contains_key(name) && !self.bound_by_pattern(name))
    }

    /// Whether the pattern being walked bound `name` itself.
    fn bound_by_pattern(&self, name: &str) -> bool {
        self.pattern_names
            .as_ref()
            .is_some_and(|names| names.contains(name))
    }

    /// A condition's bindings reach the `then` block and stop there, so the
    /// `else` is walked outside their frame.
    fn visit_if(
        &mut self,
        condition: &ast::Condition,
        then_block: &ast::Block,
        else_block: Option<&ast::Block>,
    ) {
        self.in_frame(|s| {
            s.visit_condition(condition);
            s.visit_block(then_block);
        });
        if let Some(block) = else_block {
            self.visit_block(block);
        }
    }

    fn in_frame(&mut self, walk: impl FnOnce(&mut Self)) {
        self.bindings.push(IndexMap::default());
        walk(self);
        self.bindings.pop();
    }

    /// Walk a binder's pattern with the names the binder derives from
    /// themselves.
    fn in_binder(&mut self, derived: Vec<String>, walk: impl FnOnce(&mut Self)) {
        self.derived_names = derived;
        walk(self);
        self.derived_names.clear();
    }

    fn in_pattern_site(&mut self, site: PatternSite, walk: impl FnOnce(&mut Self)) {
        let saved = std::mem::replace(&mut self.pattern_site, site);
        walk(self);
        self.pattern_site = saved;
    }

    /// Walk a block in the innermost frame. Its local items are in scope for
    /// the whole of it, wherever they are written, and for none of it once it
    /// closes.
    fn visit_block_in_frame(&mut self, block: &ast::Block) {
        let mut scope = IndexMap::default();
        for stmt in &block.stmts {
            // A local `impl` block writes no name for the scope to hold.
            if let ast::Stmt::Item(item) = stmt
                && !matches!(**item, ast::Item::Impl(_))
                && let Some(def) = self.defs.of_ast_id(item.id())
            {
                let name = self.defs.name(def).to_string();
                self.visit_attributed(item.attrs(), |s| {
                    s.check_shadowing(&name, item.name_span());
                });
                scope.insert(name, def);
            }
        }
        self.locals.push(scope);
        ast::walk_block(self, block);
        self.locals.pop();
    }
}

/// The names `pattern` binds that `source` already mentions. Such a binder
/// rebuilds the binding it takes the name from rather than hiding it, at
/// whatever scope that binding sits, so the lint passes over it.
fn derived_from(pattern: &ast::Pattern, source: &ast::Expr) -> Vec<String> {
    let mut out = Vec::new();
    ast::for_each_pattern_name(pattern, &mut |bound| {
        if expr_references_var(source, bound.name) {
            out.push(bound.name.to_string());
        }
    });
    out
}

/// Whether this statement scopes the names it binds to itself. With
/// [`expr_scopes_bindings`] it mirrors every `enter_scope` in `bind.rs`.
fn stmt_scopes_bindings(stmt: &ast::Stmt) -> bool {
    matches!(
        stmt,
        ast::Stmt::While(_) | ast::Stmt::For(_) | ast::Stmt::ForOf(_) | ast::Stmt::Match(_)
    )
}

/// [`stmt_scopes_bindings`] for the expression forms. `Match` and `If` frame
/// themselves — each arm apart, and the condition with its `then` block.
fn expr_scopes_bindings(expr: &ast::Expr) -> bool {
    matches!(
        expr,
        ast::Expr::If(_)
            | ast::Expr::Matches(_)
            | ast::Expr::TupleComprehension(_)
            | ast::Expr::Closure(_)
    )
}

impl AstVisitor<'_> for Resolver<'_> {
    fn visit_attributed(&mut self, attrs: &[ast::Attribute], body: impl FnOnce(&mut Self)) {
        for name in ast::ambient_names(attrs) {
            self.record_name(name.id, &name.name);
        }
        let saved = self.lint_shadowing;
        self.lint_shadowing &= !ast::attrs_allow(attrs, ast::lint::SHADOWED_NAME);
        body(self);
        self.lint_shadowing = saved;
    }

    fn visit_item(&mut self, item: &Item) {
        self.note_duplicate_members(item);
        if let Item::Use(decl) = item {
            let given = decl.items.iter().flat_map(ast::UseItem::given_names);
            self.walked
                .given_names
                .extend(given.map(|name| (name.id, name.id)));
        }
        if let Item::World(world) = item {
            for interface in world.interfaces() {
                self.record_name(interface.id, &interface.name);
            }
        }
        // Every item that introduces type parameters opens a binder scope for
        // the whole of its body, so a name inside it is checked against them
        // before any module scope.
        let defs = self.defs;
        let decl_self = |id: AstId| Some(Bound::Decl(defs.def_at(id)));
        let (params, own_self, owner): (&[GenericParam], Option<Bound>, Option<AstId>) = match item
        {
            Item::Struct(s) => (&s.type_params, decl_self(s.id), Some(s.id)),
            Item::Enum(e) => (&e.type_params, None, Some(e.id)),
            Item::Variant(v) => (&v.type_params, decl_self(v.id), Some(v.id)),
            Item::Newtype(n) => (&n.type_params, None, Some(n.id)),
            Item::BuiltinTypeDecl(d) => (&d.type_params, None, Some(d.id)),
            Item::Resource(r) => (&r.type_params, Some(Bound::Binder(r.id)), Some(r.id)),
            Item::Impl(i) => {
                if let Some(head) = head_site(&i.ty) {
                    self.walked.impl_heads.insert(i.id, head);
                }
                if let Some(trait_head) = i.trait_type.as_ref().and_then(head_site) {
                    for binding in &i.associated_types {
                        self.note_family(
                            FamilyTrait::Implemented(trait_head),
                            &binding.name,
                            &binding.type_params,
                        );
                    }
                }
                (&i.type_params, Some(Bound::Binder(i.id)), Some(i.id))
            }
            Item::Trait(t) => {
                // Inside a trait, `Self` is bounded by that trait. The
                // elaborator mints that bound rather than the programmer, and a
                // minted spelling would be a reference the walk never saw — so
                // the declaration node answers for itself and the bound names
                // it instead of respelling its name.
                let def = self.defs.def_at(t.id);
                self.record(t.id, &t.name, Resolution::Def(def));
                for assoc in &t.associated_types {
                    self.note_family(FamilyTrait::Declared(def), &assoc.name, &assoc.type_params);
                    self.walked.family_params.insert(
                        (def, assoc.name.clone()),
                        assoc.type_params.iter().map(|p| p.name.clone()).collect(),
                    );
                }
                (&t.type_params, Some(Bound::Binder(t.id)), Some(t.id))
            }
            Item::Function(_)
            | Item::Interface(_)
            | Item::Flags(_)
            | Item::TupleTypeDecl(_)
            | Item::World(_)
            | Item::Test(_)
            | Item::Global(_)
            | Item::Use(_)
            | Item::Error(_) => (&[], None, None),
        };
        let owner = owner.map(|id| self.defs.def_at(id));
        // A local newtype with no parameters of its own resolves its base in
        // the enclosing scope; one with parameters, and a struct, with only
        // their own.
        let sealed = match item {
            Item::Struct(_) => true,
            Item::Newtype(n) => !n.type_params.is_empty(),
            _ => false,
        };
        let outer_visible = self.first_visible_binder;
        if sealed && !self.locals.is_empty() {
            self.first_visible_binder = self.binders.len();
        }
        // The item's attributes reach its type parameters too, so this walk
        // scopes them rather than `walk_item`.
        self.visit_attributed(item.attrs(), |s| {
            s.in_scope(params, own_self, owner, |s| {
                ast::walk_item_contents(s, item);
            });
        });
        self.first_visible_binder = outer_visible;
    }

    /// A parameter's bounds read the names around the associated type, and
    /// what the parameters scope over reads them too.
    fn visit_assoc_type_params(&mut self, params: &[GenericParam], body: impl FnOnce(&mut Self)) {
        self.in_scope(params, None, None, |s| {
            s.visit_generic_params(params);
            body(s);
        });
    }

    /// The parameters and the body's own bindings share one scope, so a `let`
    /// taking a parameter's name redeclares it.
    fn visit_function(&mut self, func: &ast::Function) {
        for target in &func.export_targets {
            self.record_behind(
                target.namespace.as_ref(),
                target.world.id,
                &target.world.name,
            );
        }
        let owner = self.defs.of_ast_id(func.id);
        self.in_scope(&func.type_params, None, owner, |s| {
            s.in_frame(|s| {
                ast::walk_function_signature(s, func);
                if let Some(body) = &func.body {
                    s.visit_block_in_frame(body);
                }
            });
        });
    }

    /// A default names only the parameters to its left, so each is declared
    /// once its own default is walked.
    fn visit_param(&mut self, param: &ast::Param) {
        ast::walk_param(self, param);
        if param.self_kind == ast::SelfKind::None {
            self.declare_name(&param.name, param.name_span);
        }
    }

    fn visit_block(&mut self, block: &ast::Block) {
        self.in_frame(|s| s.visit_block_in_frame(block));
    }

    /// A construct that binds outside a block of its own — a `for`'s init, an
    /// `if let`'s pattern, a `while let`'s — scopes those bindings to itself.
    fn visit_stmt(&mut self, stmt: &ast::Stmt) {
        match stmt {
            // The `let`'s own pattern declares; a `match` inside its value
            // binds for itself. The pattern is walked last because the name it
            // binds reaches nothing written before it, `else` included.
            ast::Stmt::Let(l) => self.visit_attributed(&l.attrs, |s| {
                let derived = l
                    .value
                    .as_ref()
                    .map(|value| derived_from(&l.pattern, value))
                    .unwrap_or_default();
                s.visit_id(l.id, l.span);
                if let Some(ty) = &l.ty {
                    s.visit_type(ty);
                }
                if let Some(value) = &l.value {
                    s.visit_expr(value);
                }
                if let Some(block) = &l.else_block {
                    s.visit_block(block);
                }
                s.in_binder(derived, |s| {
                    s.in_pattern_site(PatternSite::Declaration, |s| s.visit_pattern(&l.pattern));
                });
            }),
            // The element binding is irrefutable, and the frame is the loop's.
            ast::Stmt::ForOf(f) => self.in_frame(|s| {
                s.visit_id(f.id, f.span);
                s.visit_expr(&f.iterable);
                s.in_pattern_site(PatternSite::Declaration, |s| s.visit_pattern(&f.binding));
                s.visit_block(&f.body);
            }),
            ast::Stmt::If(i) => self.visit_if(&i.condition, &i.then_block, i.else_block.as_ref()),
            _ if stmt_scopes_bindings(stmt) => self.in_frame(|s| ast::walk_stmt(s, stmt)),
            _ => ast::walk_stmt(self, stmt),
        }
    }

    /// `if let Some(x) = x` and `while let Some(x) = x` rebuild `x` from the
    /// binding they replace — the derivation `let x = x + 1` is sanctioned for
    /// — so the lint passes over the names the scrutinee already mentions.
    fn visit_condition(&mut self, cond: &ast::Condition) {
        let ast::Condition::LetChain { elements, .. } = cond else {
            ast::walk_condition(self, cond);
            return;
        };
        for element in elements {
            match element {
                ast::ConditionElement::Let { pattern, expr, .. } => {
                    self.visit_expr(expr);
                    self.in_binder(derived_from(pattern, expr), |s| s.visit_pattern(pattern));
                }
                ast::ConditionElement::Expr(e) => self.visit_expr(e),
            }
        }
    }

    /// Each arm binds for itself alone.
    fn visit_match_expr(&mut self, m: &ast::MatchExpr) {
        self.visit_expr(&m.expr);
        for arm in &m.arms {
            self.in_frame(|s| {
                s.visit_id(arm.id, arm.span);
                s.visit_pattern(&arm.pattern);
                if let Some(guard) = &arm.guard {
                    s.visit_expr(guard);
                }
                s.visit_expr(&arm.body);
            });
        }
    }

    /// A struct pattern's qualifier names a type, so it resolves like one —
    /// through the `ns$Type` alias when it arrived through a namespace import,
    /// the same spelling a struct *literal*'s name uses.
    fn visit_pattern(&mut self, pat: &ast::Pattern) {
        if self.pattern_names.is_none() {
            self.pattern_names = Some(hashmap::IndexSet::default());
            self.visit_pattern(pat);
            self.pattern_names = None;
            self.reported_in_pattern.clear();
            return;
        }
        if let ast::Pattern::Struct {
            path: Some(path), ..
        } = pat
        {
            self.record_path(&path.segments);
        }
        // The alternatives of an or-pattern are one binding set, not successive
        // ones: the language requires them to bind the same names, so each is
        // walked against the bindings the whole pattern started from.
        if let ast::Pattern::Or(alternatives) = pat {
            let before = self.bindings.last().cloned().unwrap_or_default();
            let names_before = self.pattern_names.clone();
            let mut bound = before.clone();
            let mut names = names_before.clone();
            for alternative in alternatives {
                if let Some(frame) = self.bindings.last_mut() {
                    frame.clone_from(&before);
                }
                self.pattern_names.clone_from(&names_before);
                self.visit_pattern(alternative);
                if let Some(frame) = self.bindings.last() {
                    bound.extend(frame.iter().map(|(name, &span)| (name.clone(), span)));
                }
                if let (Some(all), Some(these)) = (&mut names, &self.pattern_names) {
                    all.extend(these.iter().cloned());
                }
            }
            if let Some(frame) = self.bindings.last_mut() {
                *frame = bound;
            }
            self.pattern_names = names;
            return;
        }
        match pat {
            ast::Pattern::Ident { name, span, .. } | ast::Pattern::MutIdent { name, span, .. } => {
                self.bind_pattern_name(name, *span);
            }
            // A bound and an `==` operand name a constant and bind nothing.
            ast::Pattern::Range { start, end, .. } => {
                for bound in [start, end] {
                    self.visit_constant(bound);
                }
                return;
            }
            ast::Pattern::Equal { operand, .. } => {
                self.visit_constant(operand);
                return;
            }
            // One segment ahead of the last may be a namespace: `ns::MAX` is
            // its constant, and `ns::Case` a case of a type it holds.
            ast::Pattern::Variant {
                variant_name,
                variant_qualifier: Some(Type::Named(qualifier)),
                name_id,
                bindings,
                ..
            } => {
                self.record_head(qualifier.id, &qualifier.name);
                let answer = self.namespace_member(&qualifier.name, variant_name);
                let key = namespace_member_alias(&qualifier.name, variant_name);
                self.note_spelling(*name_id, &key, answer);
                for binding in bindings {
                    self.visit_pattern(binding);
                }
                return;
            }
            _ => {}
        }
        ast::walk_pattern(self, pat);
    }

    /// A bound is a reference to a trait, and its associated-type bindings are
    /// references to that trait's members. Every bound position routes here —
    /// `<T: Trait>`, `trait Sub: Super`, `type A: Trait` — so an inherited
    /// supertrait bound carries a resolved site just like a written one.
    fn visit_trait_bounds(&mut self, bounds: &[ast::TraitBound]) {
        for bound in bounds {
            self.record_behind(bound.namespace.as_ref(), bound.id, &bound.name);
            let pinned = bound
                .assoc_types
                .iter()
                .map(|assoc| (assoc.id, &assoc.name));
            let bounded = bound
                .assoc_bounds
                .iter()
                .map(|assoc| (assoc.id, &assoc.name));
            for (id, name) in pinned.chain(bounded) {
                // The member is named relative to the bound's trait, not to
                // this module, so the site is recorded and left for the
                // consumer that knows the trait.
                self.record(id, name, Resolution::Unresolved);
            }
        }
        // The types a bound carries are reached structurally, so a shape the
        // walker knows is never one this pass forgets to answer for.
        ast::walk_trait_bounds(self, bounds);
    }

    /// A qualified path names declarations with the segments before its last:
    /// the head, which `Trait::method` names, and the one just before the final
    /// name, which `Type::CONST` qualifies its constant with. They coincide for
    /// a two-segment path.
    fn visit_expr(&mut self, expr: &ast::Expr) {
        // A binding an expression introduces is the expression's own, so it is
        // framed here the way a statement's is. The enclosing `let` derives its
        // own names, never a name bound inside its value.
        if expr_scopes_bindings(expr) {
            let derived = std::mem::take(&mut self.derived_names);
            let site = std::mem::replace(&mut self.pattern_site, PatternSite::Test);
            if let ast::Expr::If(i) = expr {
                self.visit_if(&i.condition, &i.then_block, i.else_block.as_ref());
            } else {
                self.in_frame(|s| {
                    if let ast::Expr::Closure(closure) = expr {
                        for param in &closure.params {
                            s.visit_attributed(&param.attrs, |s| s.declare_closure_param(param));
                        }
                    }
                    if let ast::Expr::TupleComprehension(c) = expr {
                        s.visit_expr(&c.iterable);
                        s.in_pattern_site(PatternSite::Declaration, |s| {
                            s.visit_pattern(&c.binding);
                        });
                        s.visit_expr(&c.body);
                        return;
                    }
                    ast::walk_expr(s, expr);
                });
            }
            self.pattern_site = site;
            self.derived_names = derived;
            return;
        }
        if let ast::Expr::StructLiteral(lit) = expr {
            if let Some(path) = &lit.path {
                self.record_path(&path.segments);
            }
            let fields = lit.fields.iter().map(|f| (f.name.as_str(), f.name_span));
            self.note_duplicates("field", fields);
        }
        // `_::Case` names no declaration in scope: its case is the expected
        // type's, which only the elaborator knows.
        if let ast::Expr::Ident(ident) = expr
            && ident.has_inferred_qualifier()
        {
            for site in std::iter::once(ident.id).chain(ident.segments.iter().map(|s| s.id)) {
                self.walked.refs.insert(site, Resolution::Unresolved);
            }
            return;
        }
        // `ns::member` resolves under the `ns$member` alias; a path that is no
        // such import answers `Unresolved` and its segments below name it.
        if let ast::Expr::Ident(ident) = expr {
            let written = ident.name.replace("::", "$");
            let answer = self.resolve_value_name(&written);
            // A local binding taking the name leaves the import unread.
            if !self
                .bindings
                .iter()
                .any(|frame| frame.contains_key(&written))
            {
                self.note_spelling(ident.name_id(), &written, answer);
            }
            self.walked.refs.insert(ident.id, answer);
        }
        if let ast::Expr::Ident(ident) = expr
            && let [qualifier @ .., _] = ident.segments.as_slice()
        {
            self.record_qualifier(qualifier);
        }
        ast::walk_expr(self, expr);
    }

    fn visit_type(&mut self, ty: &Type) {
        match ty {
            Type::Named(named) => self.record_name(named.id, &named.name),
            Type::TypePackSpread(spread) => {
                self.record_name(spread.id, &spread.name);
                // The parser mints the pack under a name no source spells, so
                // only this walk can tie the spread to it.
                if let Some(pack) = self.binder(&repeat_pack_name(&spread.name)) {
                    self.walked.repeat_packs.insert(spread.id, pack);
                }
            }
            Type::Generic(generic) => {
                self.record_name(generic.id, &generic.name);
                for arg in &generic.args {
                    self.visit_type(arg);
                }
            }
            Type::NamespacedGeneric(ns) => {
                self.record_qualifier(&ns.qualifier);
                self.record_qualified(ns.id, &ns.namespace, &ns.name);
                for arg in &ns.args {
                    self.visit_type(arg);
                }
            }
            Type::Tuple(_)
            | Type::Reference(_)
            | Type::MutReference(_)
            | Type::Function(_)
            | Type::Infer(_)
            | Type::Error(_) => ast::walk_type(self, ty),
        }
    }

    /// An effect parameter, the `_` a signature's hole mints included, is a
    /// binder; any other effect name resolves like a type name.
    fn visit_effect_name(&mut self, effect: &ast::EffectName) {
        self.record_name(effect.id, &effect.name);
    }
}

/// The reference site a type's head is written at, or `None` for a shape that
/// names no declaration. References are fundamental, so `&T` asks about `T`.
#[must_use]
pub fn head_site(ty: &Type) -> Option<AstId> {
    match ty {
        Type::Named(named) => Some(named.id),
        Type::Generic(generic) => Some(generic.id),
        Type::NamespacedGeneric(ns) => Some(ns.id),
        Type::Reference(inner) | Type::MutReference(inner) => head_site(inner),
        Type::Tuple(_)
        | Type::Function(_)
        | Type::TypePackSpread(..)
        | Type::Infer(_)
        | Type::Error(_) => None,
    }
}

#[cfg(test)]
#[expect(
    clippy::disallowed_methods,
    reason = "a test names its fixture's declarations"
)]
mod tests {
    use super::*;
    use crate::compiler_host::{InMemoryCompilerHost, LogLevel};
    use crate::defs::DefKind;
    use crate::lexer::lex;
    use crate::logger::Logger;
    use crate::module_source::ModuleSourceInterner;
    use crate::{analyze, hashmap, parser};

    /// Resolve two modules together and hand back the table, so a test can ask
    /// what a name means from either vantage.
    fn resolve(entry: &str, other: &str) -> (Resolutions, ModuleSource, ModuleSource) {
        let (r, e, o, _) = resolve_with_ast(entry, other);
        (r, e, o)
    }

    /// The table, both module sources, and the ASTs a test walks for reference
    /// sites.
    type Resolved = (
        Resolutions,
        ModuleSource,
        ModuleSource,
        IndexMap<ModuleSource, Module>,
    );

    fn resolve_with_ast(entry: &str, other: &str) -> Resolved {
        resolve_sources(entry, other, |i| i.local("./other.wado"))
    }

    /// Resolve `entry` against a second module whose source the caller mints —
    /// `core:prelude` for a test about the prelude tier.
    fn resolve_sources(
        entry: &str,
        other: &str,
        mint_other: impl FnOnce(&mut ModuleSourceInterner) -> ModuleSource,
    ) -> Resolved {
        let (symbols, entry, other, modules) = analyze_sources(entry, other, mint_other);
        let defs = Arc::new(DefTable::build(&modules, &symbols));
        let resolutions = Resolutions::build(&modules, &symbols, defs);
        (resolutions, entry, other, modules)
    }

    fn analyze_sources(
        entry: &str,
        other: &str,
        mint_other: impl FnOnce(&mut ModuleSourceInterner) -> ModuleSource,
    ) -> (
        SymbolTable,
        ModuleSource,
        ModuleSource,
        IndexMap<ModuleSource, Module>,
    ) {
        // One interner: `ModuleSource` equality is pointer identity, so two
        // interners would mint values that never compare equal and every import
        // would resolve to a module the map does not hold.
        let interner = std::rc::Rc::new(std::cell::RefCell::new(ModuleSourceInterner::new()));
        let entry_source = interner.borrow_mut().local("main.wado");
        let other_source = mint_other(&mut interner.borrow_mut());
        let mut modules: IndexMap<ModuleSource, Module> = IndexMap::default();
        for (source, text) in [(&entry_source, entry), (&other_source, other)] {
            let lexed = lex(text);
            assert!(lexed.errors.is_empty(), "lex error: {:?}", lexed.errors);
            let ast = parser::Parser::new(lexed.tokens)
                .parse_strict()
                .expect("parse error");
            modules.insert(source.clone(), ast);
        }
        let host = InMemoryCompilerHost::new();
        let logger = Logger::new(&host, LogLevel::Error);
        let mut analyzer = analyze::Analyzer::new(&logger).with_interner(interner);
        let _ =
            analyzer.analyze_loaded_modules(&modules, &entry_source, hashmap::IndexSet::default());
        assert!(
            host.diagnostics().is_empty(),
            "analyze reported: {:?}",
            host.diagnostics()
        );
        (analyzer.into_symbols(), entry_source, other_source, modules)
    }

    /// `maps` as one, each entry rendered, in an order of its own.
    fn rendered<'a, K: std::fmt::Debug + 'a, V: std::fmt::Debug + 'a>(
        maps: impl Iterator<Item = &'a IndexMap<K, V>>,
    ) -> Vec<String> {
        let mut entries: Vec<_> = maps.flatten().map(|entry| format!("{entry:?}")).collect();
        entries.sort();
        entries
    }

    /// Resolving over a seed answers every site as resolving everything does,
    /// and walks only what the seed does not serve.
    #[test]
    fn a_seeded_table_answers_as_a_whole_one() {
        let (symbols, entry, other, modules) = analyze_sources(
            "use { Widget as W, Tagged } from \"./other.wado\";\n\
             pub struct Local<T> { w: W, t: T }\n\
             impl Tagged for Local<i32> { type Tag<U> = W; }\n\
             fn run<effect E, ..P>(f: fn() with E, w: &Local<i32>, p: [..P]) with E { f(); }",
            "pub struct Widget { a: i32 }\n\
             pub trait Tagged { type Tag<U>; }\n\
             impl Tagged for Widget { type Tag<X> = Widget; }\n\
             pub fn each<effect E>(f: fn() with E, w: Widget, n: [..i32]) with E { f(); }",
            |i| i.local("./other.wado"),
        );
        let defs = Arc::new(DefTable::build(&modules, &symbols));
        let whole = Resolutions::build(&modules, &symbols, defs.clone());
        let walk = |seed: Option<&Resolutions>, served: &ModuleSource| {
            let served = std::iter::once(served.clone()).collect();
            Resolutions::build_seeded(seed, &served, &modules, &symbols, defs.clone())
        };
        let seed = walk(None, &entry);
        let seeded = walk(Some(&seed), &other);

        let walked_here: Vec<_> = seeded.walked[0].used_imports.keys().collect();
        assert_eq!(walked_here, [&entry]);
        macro_rules! assert_same {
            ($($field:ident)*) => {$(
                let of = |r: &Resolutions| rendered(r.walked.iter().map(|w| &w.$field));
                assert!(!of(&whole).is_empty(), "the sources exercise {}", stringify!($field));
                assert_eq!(of(&seeded), of(&whole), "{}", stringify!($field));
            )*};
        }
        assert_same!(
            refs used_imports given_names effect_binders binder_owners family_binders
            family_params impl_heads repeat_packs impl_reaches
        );
        for (owner, name) in &whole.walked[0].packs {
            assert!(seeded.declares_pack(*owner, name));
        }
    }

    fn redeclared_names(entry: &str) -> Vec<String> {
        let (r, _, _) = resolve(entry, "");
        r.redeclarations().iter().map(|d| d.name.clone()).collect()
    }

    /// One mistake, one report: a binder reports a name once however many
    /// alternatives bind it, and deriving a name from the binding it hides
    /// does not let the pattern bind it twice.
    #[test]
    fn a_binder_reports_each_redeclared_name_once() {
        assert_eq!(
            redeclared_names(
                "variant V { A(i32), B(i32) }\n\
                 fn f(v: V) { let x = 1; let A(x) | B(x) = v else { return; }; }"
            ),
            ["x"]
        );
        assert_eq!(
            redeclared_names("fn f() { let x = 1; let [x, x] = [x, 2]; }"),
            ["x"]
        );
    }

    /// `_` binds nothing, so no parameter list repeats it.
    #[test]
    fn underscore_parameters_redeclare_nothing() {
        assert_eq!(
            redeclared_names("fn f(_: i32, _: i32) { let g = |_: i32, _: i32| 0; }"),
            Vec::<String>::new()
        );
    }

    /// The prelude tier is in scope outside `core:`, so only a name that reaches
    /// outside `core:` belongs in it. A prelude-private helper is nobody's to
    /// name, however freely `core:prelude` itself calls it.
    #[test]
    fn prelude_tier_holds_only_what_reaches_every_module() {
        let (r, _, _, _) = resolve_sources(
            "fn main() -> i32 { return shared(); }",
            "#![no_prelude]
             fn hidden() -> i32 { return 1; }
             internal fn sibling_only() -> i32 { return 2; }
             pub fn shared() -> i32 { return hidden() + sibling_only(); }",
            |i| i.core("prelude"),
        );
        assert!(r.prelude_decl("shared").is_some());
        assert!(r.prelude_decl("hidden").is_none());
        assert!(r.prelude_decl("sibling_only").is_none());
    }

    /// Every shape a reference can take, so a walk that stops short of one is
    /// visible here rather than as a consumer falling back to a spelling.
    fn reference_sites(ty: &Type, out: &mut Vec<AstId>) {
        match ty {
            Type::Named(n) | Type::TypePackSpread(n) => out.push(n.id),
            Type::Generic(g) => {
                out.push(g.id);
                for a in &g.args {
                    reference_sites(a, out);
                }
            }
            Type::NamespacedGeneric(ns) => {
                out.push(ns.id);
                for a in &ns.args {
                    reference_sites(a, out);
                }
            }
            Type::Reference(inner) | Type::MutReference(inner) => reference_sites(inner, out),
            Type::Tuple(elems) => {
                for e in elems {
                    reference_sites(e, out);
                }
            }
            Type::Function(f) => {
                for pty in &f.params {
                    reference_sites(pty, out);
                }
                reference_sites(&f.return_type, out);
            }
            Type::Infer(_) | Type::Error(_) => {}
        }
    }

    /// The whole class this design exists to end: one spelling, two modules,
    /// two declarations. Each vantage answers with its own.
    #[test]
    fn one_spelling_in_two_modules_is_two_declarations() {
        let (r, entry, other) = resolve(
            "pub struct Widget { a: i32 }",
            "pub struct Widget { b: i32 }",
        );
        let here = r.scopes.resolve(&entry, "Widget").unwrap();
        let there = r.scopes.resolve(&other, "Widget").unwrap();
        assert_ne!(here, there);
        assert_eq!(r.defs().module(here), &entry);
        assert_eq!(r.defs().module(there), &other);
    }

    /// A case is reachable unqualified wherever its type is, in value position
    /// only — and a type of the same name shadows it, whichever tier each is on.
    #[test]
    fn a_type_shadows_a_same_named_case() {
        let (r, entry, other) = resolve(
            r#"use { FieldKind } from "./other.wado";
               pub struct List { n: i32 }"#,
            "pub variant FieldKind { List(i32), Leaf }",
        );
        // `Leaf` reaches nothing in type position and its case in value position.
        assert!(r.scopes.resolve(&entry, "Leaf").is_none());
        let leaf = r.scopes.resolve_value(&entry, "Leaf").unwrap();
        assert_eq!(r.defs().kind(leaf), DefKind::VariantCase);
        assert_eq!(r.defs().module(leaf), &other);

        // `List` is both a case of the imported variant and this module's own
        // struct. The type wins in both positions.
        let list = r.scopes.resolve_value(&entry, "List").unwrap();
        assert_eq!(list, r.scopes.resolve(&entry, "List").unwrap());
        assert_eq!(r.defs().kind(list), DefKind::Struct);
        assert_eq!(r.defs().module(list), &entry);
    }

    /// The import tier answers under the name the module wrote, and holds no
    /// cases — those ride a tier only value position consults.
    #[test]
    fn imports_in_answers_under_the_local_name_and_holds_no_cases() {
        let (r, entry, other) = resolve(
            r#"use { FieldKind as FK } from "./other.wado";"#,
            "pub variant FieldKind { List(i32), Leaf }",
        );
        let imports: Vec<(&str, DefId)> = r.imports_in(&entry).collect();
        assert_eq!(imports.len(), 1, "{imports:?}");
        let (local_name, def) = imports[0];
        assert_eq!(local_name, "FK");
        assert_eq!(r.defs().name(def), "FieldKind");
        assert_eq!(r.defs().module(def), &other);
        // The variant's cases reach value position without entering this tier.
        assert!(r.scopes.resolve_value(&entry, "Leaf").is_some());
    }

    /// A namespace import enters its members under the qualification the
    /// module can name them by.
    #[test]
    fn imports_in_records_a_namespace_member_qualified() {
        let (r, entry, _) = resolve(
            r#"use ns from "./other.wado";"#,
            "pub struct Widget { a: i32 }",
        );
        let names: Vec<&str> = r.imports_in(&entry).map(|(name, _)| name).collect();
        assert!(names.contains(&"ns$Widget"), "{names:?}");
    }

    /// A `struct` declared in a function body shadows a module-level one of
    /// the same name for the rest of that body, and nowhere else.
    #[test]
    fn a_function_local_item_shadows_only_inside_its_body() {
        let source = r#"
            pub struct Widget { a: i32 }
            pub fn local() -> i32 {
                struct Widget { b: i32 }
                let w: Widget = Widget { b: 1 };
                return w.b;
            }
            pub fn outer(w: Widget) -> i32 { return w.a; }
        "#;
        let (r, entry, _, modules) = resolve_with_ast(source, "");
        let defs = r.defs();
        // The module-level `Widget` is the one `outer`'s parameter names — the
        // walk answers for that site from outside the shadowing body.
        let module_level = modules[&entry]
            .items
            .iter()
            .find_map(|item| match item {
                Item::Struct(d) if d.name == "Widget" => defs.of_ast_id(d.id),
                _ => None,
            })
            .unwrap();

        let mut sites = Vec::new();
        for f in modules[&entry].functions() {
            let named = |ty: &Type| head_site(ty).map(|s| (f.name.clone(), r.get(s)));
            sites.extend(f.params.iter().filter_map(|p| named(&p.ty)));
            if let Some(body) = &f.body {
                for stmt in &body.stmts {
                    if let ast::Stmt::Let(l) = stmt
                        && let Some(ty) = &l.ty
                    {
                        sites.extend(named(ty));
                    }
                }
            }
        }
        let answer = |func: &str| sites.iter().find(|(n, _)| n == func).map(|(_, a)| *a);

        let Some(Resolution::Def(inner)) = answer("local") else {
            panic!(
                "the local `Widget` annotation resolved to {:?}",
                answer("local")
            );
        };
        assert_ne!(inner, module_level);
        assert_eq!(defs.name(inner), "Widget");
        assert_eq!(answer("outer"), Some(Resolution::Def(module_level)));
    }

    #[test]
    fn an_alias_resolves_to_the_declaration_it_aliases() {
        let (r, entry, other) = resolve(
            r#"use { Widget as W } from "./other.wado";"#,
            "pub struct Widget { b: i32 }",
        );
        let aliased = r.scopes.resolve(&entry, "W").unwrap();
        assert_eq!(r.defs().module(aliased), &other);
        assert_eq!(r.defs().name(aliased), "Widget");
        // The alias is the only spelling in scope; the original is not.
        assert!(r.scopes.resolve(&entry, "Widget").is_none());
    }

    /// The table answers only for the sites the walk records, so its coverage
    /// is part of the design: a site the walk misses reads as "no answer", and
    /// every consumer of that site falls back to what it can derive from a
    /// spelling. Each shape a reference can take is exercised here.
    #[test]
    fn the_walk_reaches_every_reference_site() {
        let source = r#"
            pub trait Greet { fn hello(&self) -> i32; }
            pub trait Louder: Greet { fn shout(&self) -> i32; }
            pub struct Widget { a: i32 }
            pub struct Pair<A, B> { a: A, b: B }

            pub struct Holder<T: Greet> {
                plain: i32,
                generic: Pair<i32, T>,
                by_ref: &Widget,
                nested: Pair<Widget, Pair<i32, Widget>>,
                tuple: [Widget, i32],
                func: fn(Widget) -> i32,
            }

            pub fn takes<U: Louder>(u: U) -> Widget {
                return Widget { a: 1 };
            }

            impl Greet for Widget {
                fn hello(&self) -> i32 { return 1; }
            }
        "#;
        let (r, entry, _, modules) = resolve_with_ast(source, "pub struct Other { b: i32 }");
        let module = modules.get(&entry).expect("the entry module was walked");

        let mut sites: Vec<AstId> = Vec::new();
        let mut bounds: Vec<AstId> = Vec::new();
        let walk_params = |params: &[GenericParam], bounds: &mut Vec<AstId>| {
            for p in params {
                bounds.extend(p.bounds.iter().map(|b| b.id));
            }
        };
        for item in &module.items {
            match item {
                Item::Struct(s) => {
                    walk_params(&s.type_params, &mut bounds);
                    for f in &s.fields {
                        reference_sites(&f.ty, &mut sites);
                    }
                }
                Item::Trait(t) => bounds.extend(t.supertraits.iter().map(|b| b.id)),
                Item::Function(f) => {
                    walk_params(&f.type_params, &mut bounds);
                    for prm in &f.params {
                        reference_sites(&prm.ty, &mut sites);
                    }
                    if let Some(ret) = &f.return_type {
                        reference_sites(ret, &mut sites);
                    }
                }
                Item::Impl(i) => {
                    reference_sites(&i.ty, &mut sites);
                    if let Some(tr) = &i.trait_type {
                        reference_sites(tr, &mut sites);
                    }
                }
                _ => {}
            }
        }
        assert!(
            sites.len() > 12 && bounds.len() >= 3,
            "expected a rich site set, got {} types and {} bounds",
            sites.len(),
            bounds.len()
        );
        for site in sites.into_iter().chain(bounds) {
            // `get` is total, so a site the walk missed panics here naming
            // itself — the assertion is the call.
            let _ = r.get(site);
        }
    }

    /// A name reaching no declaration is its own answer, never a key made up
    /// from the writing module.
    #[test]
    fn a_name_reaching_nothing_is_unresolved() {
        let (r, entry, _) = resolve(
            "pub struct Widget { a: i32 }",
            "pub struct Other { b: i32 }",
        );
        assert!(r.scopes.resolve(&entry, "Absent").is_none());
    }

    /// A reference site answers from the module that wrote it, so the same
    /// spelling written in two modules resolves to two declarations.
    #[test]
    fn a_reference_site_answers_from_the_module_that_wrote_it() {
        let (r, entry, other) = resolve(
            "pub struct Widget { a: i32 }\npub fn here(w: Widget) {}",
            "pub struct Widget { b: i32 }\npub fn there(w: Widget) {}",
        );
        let mut seen: Vec<(ModuleSource, DefId)> = Vec::new();
        for answer in r.walked.iter().flat_map(|w| w.refs.values()) {
            if let Resolution::Def(def) = answer
                && r.defs().name(*def) == "Widget"
            {
                seen.push((r.defs().module(*def).clone(), *def));
            }
        }
        assert!(seen.iter().any(|(m, _)| m == &entry));
        assert!(seen.iter().any(|(m, _)| m == &other));
        let first = seen[0].1;
        assert!(
            seen.iter().any(|(_, d)| *d != first),
            "the two modules' `Widget` references must not share one identity"
        );
    }
}
