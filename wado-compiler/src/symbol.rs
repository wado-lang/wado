//! Symbol table for name resolution
//!
//! The symbol table tracks all definitions (functions, types, effects, etc.)
//! and their metadata. Each symbol is keyed by the globally-unique [`AstId`]
//! of the AST node that introduced it; the symbol's declaring module is read
//! off [`Symbol::module_source`]. This lets downstream phases and LSP queries
//! translate between source positions, AST nodes, and semantic information
//! without a parallel integer ID space.

use crate::hashmap::IndexMap;

use crate::ast::{AstId, CmImport, UseNameSpelling, Visibility};
use std::sync::Arc;

use crate::layered::LayeredMap;
use crate::module_source::ModuleSource;
use crate::name::{mangle_local_method, split_local_method};
use crate::reach::{Reach, Reaches};
use crate::token::Span;

/// The kind of symbol and its associated data
#[derive(Debug, Clone)]
pub enum SymbolKind {
    /// A function definition
    Function(FunctionSymbol),
    /// An effect definition
    Effect(EffectSymbol),
    /// A struct definition
    Struct(StructSymbol),
    /// An enum definition
    Enum(EnumSymbol),
    /// A flags definition (bitset)
    Flags(FlagsSymbol),
    /// A variant definition (tagged union with payloads)
    Variant(VariantSymbol),
    /// A trait definition
    Trait(TraitSymbol),
    /// A newtype
    Newtype(NewtypeSymbol),
    /// A named, definition-less builtin type (`pub type Array<T>;`). It has
    /// a declaration site (for LSP and `pub use`) but no fields/cases; its
    /// resolution to a builtin `ResolvedType` is wired in the elaborator.
    BuiltinType,
    /// A local variable
    Variable(VariableSymbol),
    /// A resource definition
    Resource(ResourceSymbol),
    /// A world definition
    World(WorldSymbol),
    /// A global variable
    Global(GlobalSymbol),
}

impl SymbolKind {
    /// Whether the symbol declares a type with a definition of its own.
    pub fn declares_type(&self) -> bool {
        matches!(
            self,
            SymbolKind::Struct(_)
                | SymbolKind::Enum(_)
                | SymbolKind::Variant(_)
                | SymbolKind::Flags(_)
                | SymbolKind::Newtype(_)
                | SymbolKind::Resource(_)
        )
    }
}

/// Function symbol data
#[derive(Debug, Clone)]
pub struct FunctionSymbol {
    /// Parameter names and types (types are optional in Wado)
    pub params: Vec<String>,
    /// Return type name (if specified)
    pub return_type: Option<String>,
    /// Effect requirements
    pub effects: Vec<String>,
    /// Whether this is a builtin function (e.g., println from `core::cli`)
    pub is_builtin: bool,
    /// CM import metadata if this function maps to a CM function
    pub cm_import: Option<CmImport>,
}

/// Effect symbol data
#[derive(Debug, Clone)]
pub struct EffectSymbol {
    /// Method names defined in this effect
    pub methods: Vec<String>,
    /// CM import metadata if this effect maps to a CM interface
    pub cm_import: Option<CmImport>,
}

/// Struct symbol data
#[derive(Debug, Clone)]
pub struct StructSymbol {
    /// Field names
    pub fields: Vec<String>,
}

/// Enum symbol data
#[derive(Debug, Clone)]
pub struct EnumSymbol {
    /// Case names
    pub cases: Vec<String>,
}

/// Flags symbol data (bitset type)
#[derive(Debug, Clone)]
pub struct FlagsSymbol {
    /// Member names
    pub members: Vec<String>,
}

/// Variant symbol data (tagged union with payloads)
#[derive(Debug, Clone)]
pub struct VariantSymbol {
    /// Case names (e.g., "Some", "None" for Option)
    pub cases: Vec<String>,
}

/// Trait symbol data
#[derive(Debug, Clone)]
pub struct TraitSymbol {
    /// Method names defined in this trait
    pub methods: Vec<String>,
    /// Type parameter names
    pub type_params: Vec<String>,
}

/// Newtype symbol data
#[derive(Debug, Clone)]
pub struct NewtypeSymbol {
    /// The aliased type name
    pub aliased_type: String,
}

/// Variable symbol data
#[derive(Debug, Clone)]
pub struct VariableSymbol {
    /// Whether the variable is mutable
    pub is_mut: bool,
}

/// Global variable symbol data
#[derive(Debug, Clone)]
pub struct GlobalSymbol {
    /// Whether the global is mutable
    pub is_mut: bool,
}

/// Resource symbol data
#[derive(Debug, Clone)]
pub struct ResourceSymbol {
    /// Method names defined on this resource
    pub methods: Vec<String>,
    /// CM import metadata if this resource maps to a CM resource
    pub cm_import: Option<CmImport>,
}

/// World symbol data
#[derive(Debug, Clone)]
pub struct WorldSymbol {
    /// Imported interfaces (bare interface refs)
    pub imports: Vec<WorldImportSymbol>,
    /// Exported items (interface or function form)
    pub exports: Vec<WorldExportSymbol>,
}

/// An imported interface in a world
#[derive(Debug, Clone)]
pub struct WorldImportSymbol {
    pub interface_name: String,
}

/// An exported item in a world
#[derive(Debug, Clone)]
pub enum WorldExportSymbol {
    /// `export Foo;` — references a `pub interface Foo` declaration.
    Interface { interface_name: String },
    /// `export [async] fn name(...) -> ret;` — direct freestanding-function export.
    Function {
        name: String,
        is_async: bool,
        params: Vec<String>,
        return_type: Option<String>,
    },
}

/// A symbol in the symbol table
#[derive(Debug, Clone)]
pub struct Symbol {
    /// Symbol name
    pub name: String,
    /// Symbol kind and data
    pub kind: SymbolKind,
    /// The declaring AST node's globally-unique id.
    pub defined_at: AstId,
    /// Module the symbol is defined in (the declaring node's home). Stored
    /// directly — not a fact-map key — so navigation reads it without a
    /// space-registry lookup.
    pub module: ModuleSource,
    /// Declared visibility. Function-local and synthesized symbols default to
    /// `Private`.
    pub visibility: Visibility,
    /// Source location (if available)
    pub span: Option<Span>,
}

impl Symbol {
    /// Module where this symbol is defined.
    pub fn module_source(&self) -> &ModuleSource {
        &self.module
    }

    /// Check if this is a builtin function
    pub fn is_builtin_function(&self) -> bool {
        matches!(&self.kind, SymbolKind::Function(f) if f.is_builtin)
    }

    /// Get the CM import metadata if this symbol has one
    pub fn cm_import(&self) -> Option<&CmImport> {
        match &self.kind {
            SymbolKind::Function(f) => f.cm_import.as_ref(),
            SymbolKind::Effect(e) => e.cm_import.as_ref(),
            SymbolKind::Resource(r) => r.cm_import.as_ref(),
            _ => None,
        }
    }
}

/// Target of a re-export (`pub use` / `internal use`)
///
/// Represents where a re-exported symbol originally comes from.
#[derive(Debug, Clone)]
pub struct ReExportTarget {
    /// Module where the symbol is originally defined (or re-exported from)
    pub source_module: ModuleSource,
    /// Original name in the source module
    pub source_name: String,
    /// Visibility of the re-export binding itself (the re-exporting module's
    /// `pub use`/`internal use`), independent of the original symbol's visibility.
    pub visibility: Visibility,
    /// The alias the re-export writes, where it writes one.
    pub alias: Option<AstId>,
}

/// What an imported name means.
#[derive(Debug, Clone, Copy)]
struct Import {
    /// The declaring node of the symbol.
    key: AstId,
    /// The alias whose spelling the name is: the import's own, or the one the
    /// source module exports the symbol under. `None` for a name spelled as
    /// its declaration.
    alias: Option<AstId>,
}

/// The symbol table
///
/// Tracks all symbols organized by module. Symbols are keyed by their
/// declaring node's globally-unique [`AstId`]; the name indices (`modules`,
/// `imports`, `reexports`) map from textual names to that identity. The
/// declaring module of any symbol is read off `Symbol::module_source()`
/// (set at [`Self::define`]).
#[derive(Debug, Default, Clone)]
pub struct SymbolTable {
    /// All symbols keyed by their declaring node's [`AstId`].
    symbols: LayeredMap<AstId, Symbol>,
    /// Module → symbol name → declaring `AstId`.
    modules: LayeredMap<ModuleSource, IndexMap<String, AstId>>,
    /// Re-exports: module → exported name → re-export target
    reexports: LayeredMap<ModuleSource, IndexMap<String, ReExportTarget>>,
    /// Imported symbols, scoped per importing module: module → imported name →
    /// what it means. Each module sees only the names it explicitly
    /// `use`s. This is *not* a program-wide map: a name imported
    /// by one module is not visible to another, so same-named imports in
    /// different modules cannot collide.
    imports: LayeredMap<ModuleSource, IndexMap<String, Import>>,
    /// Each `use` specifier naming what its source module exports under an
    /// alias, and that alias.
<<<<<<< HEAD
    specifier_aliases: LayeredMap<AstId, AstId>,
    /// The names two items of one rank of a component share, which import
    /// neither, each with the items as a `use` reaches them.
    ambiguous_names: LayeredMap<(ModuleSource, String), Vec<String>>,
    /// Builtin type names declared anywhere in the prelude's implementation,
    /// each with its declaring node. They are read without an import, so the
    /// prelude tier takes them and [`Self::is_prelude_type`] reserves them.
    prelude_builtin_types: LayeredMap<String, AstId>,
||||||| 997066bb66b
    specifier_aliases: IndexMap<AstId, AstId>,
    /// Builtin type names declared anywhere in the prelude's implementation,
    /// each with its declaring node. They are read without an import, so the
    /// prelude tier takes them and [`Self::is_prelude_type`] reserves them.
    prelude_builtin_types: IndexMap<String, AstId>,
=======
    specifier_aliases: IndexMap<AstId, AstId>,
    /// Every `type Name;` in the prelude's implementation, with its declaring
    /// node. [`Self::builtin_types`] says which are read without an import.
    prelude_builtin_types: IndexMap<String, AstId>,
>>>>>>> origin/main
    /// What every visibility reaches.
    reaches: Arc<Reaches>,
}

#[expect(clippy::disallowed_methods, reason = "the table's own lookups")]
impl SymbolTable {
    /// Create a new empty symbol table
    pub fn new() -> Self {
        Self::default()
    }

    /// An empty layer over `table`, for the modules it does not hold.
    #[must_use]
    pub fn over(table: &Self) -> Self {
        Self {
            symbols: LayeredMap::over(&table.symbols),
            modules: LayeredMap::over(&table.modules),
            reexports: LayeredMap::over(&table.reexports),
            imports: LayeredMap::over(&table.imports),
            specifier_aliases: LayeredMap::over(&table.specifier_aliases),
            ambiguous_names: LayeredMap::over(&table.ambiguous_names),
            prelude_builtin_types: LayeredMap::over(&table.prelude_builtin_types),
            reaches: Arc::clone(&table.reaches),
        }
    }

    pub fn set_reaches(&mut self, reaches: Reaches) {
        self.reaches = Arc::new(reaches);
    }

    pub fn reaches(&self) -> &Arc<Reaches> {
        &self.reaches
    }

    /// How far `symbol` reaches from its own declaration.
    pub fn reach_of(&self, symbol: &Symbol) -> Reach {
        self.reaches
            .reach(symbol.visibility, symbol.module_source())
    }

    /// Every symbol with its canonical key, across all modules. A caller that
    /// wants a single module filters on [`Symbol::module_source`].
    pub fn iter(&self) -> impl Iterator<Item = (&AstId, &Symbol)> {
        self.symbols.iter()
    }

    /// Every symbol the top layer defines, in `define` order.
    pub fn iter_own(&self) -> impl Iterator<Item = (&AstId, &Symbol)> {
        self.symbols.own().iter()
    }

    /// Check whether a symbol with `name` is already defined directly in
    /// `module_source`.  Unlike [`Self::lookup_in_module`], this does **not**
    /// follow re-export chains — it only inspects symbols registered via
    /// [`Self::define`] for this exact module.  Used by the analyzer to flag
    /// duplicate top-level definitions.
    pub fn is_defined_in_module(&self, module_source: &ModuleSource, name: &str) -> bool {
        self.modules
            .get(module_source)
            .is_some_and(|module| module.contains_key(name))
    }

    /// Return the span of an existing direct definition of `name` in
    /// `module_source`, if any.  Mirrors [`Self::is_defined_in_module`] but
    /// hands back the declaration site for error diagnostics.
    pub fn defined_span_in_module(&self, module_source: &ModuleSource, name: &str) -> Option<Span> {
        self.modules
            .get(module_source)
            .and_then(|module| module.get(name))
            .and_then(|key| self.symbols.get(key))
            .and_then(|sym| sym.span)
    }

    /// Define a symbol in a module.
    ///
    /// The `(module_source, ast_id)` pair uniquely identifies the declaring
    /// AST node. Returns the assigned [`AstId`].
    pub fn define(
        &mut self,
        module_source: &ModuleSource,
        ast_id: AstId,
        name: &str,
        kind: SymbolKind,
        visibility: Visibility,
        span: Option<Span>,
    ) -> AstId {
        let symbol = Symbol {
            name: name.to_string(),
            kind,
            defined_at: ast_id,
            module: module_source.clone(),
            visibility,
            span,
        };
        if matches!(symbol.kind, SymbolKind::BuiltinType) && module_source.is_prelude() {
            self.prelude_builtin_types.insert(name.to_string(), ast_id);
        }
        self.symbols.insert(ast_id, symbol);

        let module = self.modules.entry(module_source.clone()).or_default();
        module.insert(name.to_string(), ast_id);

        ast_id
    }

    /// Register an imported symbol in `importing_module`.
    ///
    /// This makes the symbol accessible by its short name (without module
    /// prefix) when resolving names referenced from `importing_module`.
    /// `alias` is the one whose spelling `name` is.
    pub fn register_import(
        &mut self,
        importing_module: &ModuleSource,
        name: &str,
        key: AstId,
        alias: Option<AstId>,
    ) {
        self.imports
            .entry(importing_module.clone())
            .or_default()
            .insert(name.to_string(), Import { key, alias });
    }

    /// Record that the `use` specifier `site` names what `source` exports as
    /// `name`, and answer the alias that name spells, where it spells one.
    pub fn register_specifier(
        &mut self,
        site: AstId,
        source: &ModuleSource,
        name: &str,
    ) -> Option<AstId> {
        let alias = self.export_alias(source, name);
        if let Some(alias) = alias {
            self.specifier_aliases.insert(site, alias);
        }
        alias
    }

    /// Each `use` specifier spelling an alias its source module exports, and
    /// that alias.
    pub fn own_specifier_aliases(&self) -> impl Iterator<Item = (AstId, AstId)> {
        self.specifier_aliases
            .own()
            .iter()
            .map(|(site, alias)| (*site, *alias))
    }

    /// The alias spelling `name`, which `module_source` exports: its own
    /// re-export's, or one further along the chain an unaliased re-export
    /// starts. `None` for a name spelled as its declaration, or reaching none.
    pub fn export_alias(&self, module_source: &ModuleSource, name: &str) -> Option<AstId> {
        // A chain that reaches a declaration is no cycle, so the walk ends.
        self.lookup_in_module(module_source, name)?;
        let mut at = (module_source, name);
        while !self.is_defined_in_module(at.0, at.1) {
            let reexport = self.get_reexport(at.0, at.1)?;
            if reexport.alias.is_some() {
                return reexport.alias;
            }
            at = (&reexport.source_module, &reexport.source_name);
        }
        None
    }

    /// The alias whose spelling the name `name` imported by `module` is.
    pub fn import_alias(&self, module: &ModuleSource, name: &str) -> Option<AstId> {
        self.imports.get(module)?.get(name)?.alias
    }

    /// Register a re-export in a module
    ///
    /// This records that `export_name` in `module_source` is a re-export of
    /// `source_name` from `source_module`.
    pub fn register_reexport(
        &mut self,
        module_source: &ModuleSource,
        export_name: &str,
        source_module: &ModuleSource,
        source_name: &str,
        visibility: Visibility,
        alias: Option<AstId>,
    ) {
        let module_reexports = self.reexports.entry(module_source.clone()).or_default();
        module_reexports.insert(
            export_name.to_string(),
            ReExportTarget {
                source_module: source_module.clone(),
                source_name: source_name.to_string(),
                visibility,
                alias,
            },
        );
    }

    /// Visibility of the binding named `name` as it appears *in* `module_source`
    /// — a direct definition's, or a re-export's own visibility. `None` when the
    /// module neither defines nor re-exports the name; a plain `use` import is
    /// file-private and is not a binding visible to importers.
    #[must_use]
    pub fn binding_visibility_in_module(
        &self,
        module_source: &ModuleSource,
        name: &str,
    ) -> Option<Visibility> {
        if let Some(symbol) = self
            .modules
            .get(module_source)
            .and_then(|module| module.get(name))
            .and_then(|key| self.symbols.get(key))
        {
            return Some(symbol.visibility);
        }
        self.get_reexport(module_source, name)
            .map(|reexport| reexport.visibility)
    }

    /// The reach `name` actually has in `module_source`, following re-export
    /// chains and narrowing at every hop.
    ///
    /// A re-export cannot grant more reach than the item it names, so the
    /// answer is what every hop on the chain admits.
    pub fn effective_reach_in_module(
        &self,
        module_source: &ModuleSource,
        name: &str,
    ) -> Option<Reach> {
        self.effective_reach_with_visited(module_source, name, &mut Vec::new())
    }

    /// The reach barring `from` from naming `name` in `target`, or `None`
    /// when it may. The one answer to "can this module reach that symbol",
    /// asked both by `use` and by a namespace-qualified path — reaching a
    /// symbol does not depend on which syntax names it.
    pub fn visibility_barrier(
        &self,
        from: &ModuleSource,
        target: &ModuleSource,
        name: &str,
    ) -> Option<Reach> {
        let reach = self.effective_reach_in_module(target, name)?;
        (!self.reaches.admits(&reach, from)).then_some(reach)
    }

    /// Each interface `target` offers that the full interface name `name` names,
    /// with a member name it is offered under. A name without a version may
    /// name the interface at several versions.
    pub fn interfaces_named<'a>(
        &'a self,
        target: &'a ModuleSource,
        name: &CmImport,
    ) -> Vec<(String, &'a Symbol)> {
        let members = self
            .get_module_symbols(target)
            .into_iter()
            .map(|sym| sym.name.clone())
            .chain(self.reexport_names(target));
        let mut found: Vec<(String, &Symbol)> = Vec::new();
        for member in members {
            let Some(symbol) = self.lookup_in_module(target, &member) else {
                continue;
            };
            let names_it = matches!(symbol.kind, SymbolKind::Effect(_))
                && symbol.cm_import().is_some_and(|cm| cm.is_named_by(name));
            if names_it && !found.iter().any(|(_, s)| s.defined_at == symbol.defined_at) {
                found.push((member, symbol));
            }
        }
        found
    }

    /// The member of `target` a `use` item names: its own name, or, for an
    /// interface's full name, the one member that interface is offered under.
    pub fn use_item_member(
        &self,
        target: &ModuleSource,
        name: &str,
        spelling: &UseNameSpelling,
    ) -> Option<String> {
        match spelling {
            UseNameSpelling::Ident => Some(name.to_owned()),
            UseNameSpelling::InterfaceName(interface, _) => {
                match self.interfaces_named(target, interface).as_slice() {
                    [(member, _)] => Some(member.clone()),
                    _ => None,
                }
            }
        }
    }

    /// Every member `from` may name through a namespace import of `target`:
    /// what `target` declares plus what it re-exports, less what visibility
    /// bars. `use { x } from` and `ns::x` reach the same set.
    pub fn reachable_members<'a>(
        &'a self,
        from: &'a ModuleSource,
        target: &'a ModuleSource,
    ) -> impl Iterator<Item = (String, &'a Symbol)> + 'a {
        let declared = self
            .get_module_symbols(target)
            .into_iter()
            .map(|sym| sym.name.clone());
        declared
            .chain(self.reexport_names(target))
            .filter(|name| self.visibility_barrier(from, target, name).is_none())
            .filter_map(|name| {
                let sym = self.lookup_in_module(target, &name)?;
                Some((name, sym))
            })
    }

    fn effective_reach_with_visited(
        &self,
        module_source: &ModuleSource,
        name: &str,
        visited: &mut Vec<(ModuleSource, String)>,
    ) -> Option<Reach> {
        let visit_key = (module_source.clone(), name.to_string());
        if visited.contains(&visit_key) {
            return None;
        }
        visited.push(visit_key);

        if let Some(symbol) = self
            .modules
            .get(module_source)
            .and_then(|module| module.get(name))
            .and_then(|key| self.symbols.get(key))
        {
            return Some(self.reach_of(symbol));
        }

        if let Some(reexport) = self.get_reexport(module_source, name) {
            let source = self.effective_reach_with_visited(
                &reexport.source_module,
                &reexport.source_name,
                visited,
            )?;
            let own = self.reaches.reach(reexport.visibility, module_source);
            return Some(self.reaches.meet(&own, &source));
        }

        // A member reaches as far as the owner reaches from here, and no
        // farther than it reaches from its own declaration.
        let (owner, _) = split_local_method(name)?;
        let owner_reach = self.effective_reach_with_visited(module_source, owner, visited)?;
        let (declaring, qualified) = self.declared_member(module_source, name, &mut Vec::new())?;
        let member_reach = self.effective_reach_with_visited(&declaring, &qualified, visited)?;
        Some(self.reaches.meet(&owner_reach, &member_reach))
    }

    /// Names a module re-exports via `pub use`, in declaration order.
    pub fn reexport_names(&self, module_source: &ModuleSource) -> Vec<String> {
        self.reexports
            .get(module_source)
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default()
    }

    /// Check if a name is re-exported from a module
    pub fn get_reexport(
        &self,
        module_source: &ModuleSource,
        name: &str,
    ) -> Option<&ReExportTarget> {
        self.reexports
            .get(module_source)
            .and_then(|reexports| reexports.get(name))
    }

    /// Every name `module` explicitly `use`d, with the symbol it names.
    ///
    /// The one record of what an explicit import means: the local name (an
    /// alias, or a namespace import's `ns$member`) paired with the declaration
    /// it reaches, re-export chains already followed by
    /// [`crate::analyze::Analyzer`]. A second walk over the `use` declarations
    /// is a second answer to that question, so consumers read this instead.
    pub fn imports_in(&self, module: &ModuleSource) -> impl Iterator<Item = (&str, &Symbol)> {
        self.imports
            .get(module)
            .into_iter()
            .flatten()
            .filter_map(|(name, import)| Some((name.as_str(), self.symbols.get(&import.key)?)))
    }

    /// The symbol `module` explicitly `use`d under the local name `name`.
    /// Only the module's own import list — no prelude fallback and no
    /// declaration of its own — so a caller can order those layers itself.
    pub fn imported(&self, module: &ModuleSource, name: &str) -> Option<&Symbol> {
        self.imports
            .get(module)
            .and_then(|names| names.get(name))
            .and_then(|import| self.symbols.get(&import.key))
    }

    /// Look up a symbol in a specific module
    ///
    /// This resolves re-exports transparently, following re-export chains
    /// to find the original symbol definition.
    pub fn lookup_in_module(&self, module_source: &ModuleSource, name: &str) -> Option<&Symbol> {
        self.lookup_in_module_with_visited(module_source, name, &mut Vec::new())
    }

    /// Internal lookup that tracks visited modules to detect cycles
    fn lookup_in_module_with_visited(
        &self,
        module_source: &ModuleSource,
        name: &str,
        visited: &mut Vec<(ModuleSource, String)>,
    ) -> Option<&Symbol> {
        let visit_key = (module_source.clone(), name.to_string());
        if visited.contains(&visit_key) {
            return None;
        }
        visited.push(visit_key);

        if let Some(symbol) = self
            .modules
            .get(module_source)
            .and_then(|module| module.get(name))
            .and_then(|key| self.symbols.get(key))
        {
            return Some(symbol);
        }

        if let Some(reexport) = self.get_reexport(module_source, name) {
            return self.lookup_in_module_with_visited(
                &reexport.source_module,
                &reexport.source_name,
                visited,
            );
        }

        let (declaring, qualified) = self.declared_member(module_source, name, visited)?;
        self.lookup_in_module_with_visited(&declaring, &qualified, visited)
    }

    /// Where an `Owner::member` name reached from `module_source` is declared.
    fn declared_member(
        &self,
        module_source: &ModuleSource,
        name: &str,
        visited: &mut Vec<(ModuleSource, String)>,
    ) -> Option<(ModuleSource, String)> {
        let (owner, member) = split_local_method(name)?;
        interface_member(
            self.lookup_in_module_with_visited(module_source, owner, visited)?,
            member,
        )
    }

    /// The type `owner::member` written in `module` names, where `owner` is an
    /// interface the module reaches: a type an interface declares is named
    /// through it.
    pub fn interface_type(
        &self,
        module: &ModuleSource,
        owner: &str,
        member: &str,
    ) -> Option<&Symbol> {
        let owner = self
            .imported(module, owner)
            .or_else(|| self.lookup_in_module(module, owner))?;
        let (declaring, qualified) = interface_member(owner, member)?;
        let symbol = self.lookup_in_module(&declaring, &qualified)?;
        symbol.kind.declares_type().then_some(symbol)
    }

    /// Whether `name` names a type `core:prelude` exports: one it declares or
    /// `pub use`s.
    pub fn is_prelude_type(&self, name: &str) -> bool {
        self.lookup_in_module(&ModuleSource::prelude(), name)
            .is_some_and(|symbol| {
                symbol.kind.declares_type() || matches!(symbol.kind, SymbolKind::BuiltinType)
            })
    }

    /// The type every module reads as `name` without importing it, by its
    /// declaring node. `core:prelude` exports none of these: one it exports,
    /// as `Array`, is a prelude type like any other.
    pub fn builtin_type(&self, name: &str) -> Option<AstId> {
        let id = *self.prelude_builtin_types.get(name)?;
        self.lookup_in_module(&ModuleSource::prelude(), name)
            .is_none()
            .then_some(id)
    }

    /// Every [`Self::builtin_type`], by name.
    pub fn builtin_types(&self) -> impl Iterator<Item = (&str, AstId)> {
        self.prelude_builtin_types
            .keys()
            .filter_map(|name| Some((name.as_str(), self.builtin_type(name)?)))
    }

    /// Record that `name`, in the component `module`, is shared by the items
    /// `candidates` spells, each as a `use` reaches it.
    pub fn register_ambiguous(
        &mut self,
        module: &ModuleSource,
        name: String,
        candidates: Vec<String>,
    ) {
        self.ambiguous_names
            .insert((module.clone(), name), candidates);
    }

    /// The items sharing `name` in the component `module`, where several do.
    pub fn ambiguous(&self, module: &ModuleSource, name: &str) -> Option<&[String]> {
        self.ambiguous_names
            .get(&(module.clone(), name.to_string()))
            .map(Vec::as_slice)
    }

    /// Get a symbol by its canonical key.
    pub fn get(&self, key: &AstId) -> Option<&Symbol> {
        self.symbols.get(key)
    }

    /// Check if a symbol exists in a module
    pub fn exists_in_module(&self, module_source: &ModuleSource, name: &str) -> bool {
        self.modules
            .get(module_source)
            .map(|m| m.contains_key(name))
            .unwrap_or(false)
    }

    /// Get all symbols in a module
    pub fn get_module_symbols(&self, module_source: &ModuleSource) -> Vec<&Symbol> {
        self.modules
            .get(module_source)
            .map(|module| {
                module
                    .values()
                    .filter_map(|key| self.symbols.get(key))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Every symbol, across all modules.
    pub fn all_symbols(&self) -> impl Iterator<Item = &Symbol> {
        self.iter().map(|(_, symbol)| symbol)
    }
}

/// Where `member` of the interface `owner` is declared: the interface's module,
/// and the member's name there. `None` when `owner` is no interface.
fn interface_member(owner: &Symbol, member: &str) -> Option<(ModuleSource, String)> {
    matches!(owner.kind, SymbolKind::Effect(_)).then(|| {
        (
            owner.module_source().clone(),
            mangle_local_method(&owner.name, member),
        )
    })
}

#[cfg(test)]
#[expect(
    clippy::disallowed_methods,
    reason = "a test names its fixture's declarations"
)]
mod tests {
    use super::*;
    use crate::ast::AstIdSpace;
    use crate::module_source::ModuleSourceInterner;

    #[test]
    fn test_define_and_lookup() {
        let mut table = SymbolTable::new();

        let core_cli = ModuleSource::cli();
        let key = table.define(
            &core_cli,
            AstId::fresh(),
            "println",
            SymbolKind::Function(FunctionSymbol {
                params: vec!["message".to_string()],
                return_type: None,
                effects: vec!["Stdout".to_string()],
                is_builtin: true,
                cm_import: None,
            }),
            Visibility::Public,
            None,
        );

        let symbol = table.lookup_in_module(&core_cli, "println");
        assert!(symbol.is_some());
        assert_eq!(symbol.unwrap().defined_at, key);
        assert_eq!(symbol.unwrap().name, "println");
    }

    #[test]
    fn define_records_the_symbols_home_module() {
        // `define` stamps the declaring module onto the `Symbol` (the
        // authoritative def-side home), so navigation reads it back without
        // the module ever being part of a key (the role `SymbolKey` played).
        // Ids use real per-module spaces, exactly as the parser mints them.
        let mut table = SymbolTable::new();
        let cli = ModuleSource::cli();
        let space_a = AstIdSpace::next();
        let space_b = AstIdSpace::next();
        assert_ne!(space_a, space_b, "each parse mints a distinct space");

        let id = table.define(
            &cli,
            AstId::new(space_a, 0),
            "f",
            SymbolKind::BuiltinType,
            Visibility::Public,
            None,
        );
        assert_eq!(table.get(&id).unwrap().module_source(), &cli);
        // A same-local id from a different space is a distinct, undefined key.
        assert!(table.get(&AstId::new(space_b, 0)).is_none());
    }

    #[test]
    fn test_import_lookup() {
        let mut table = SymbolTable::new();

        let core_cli = ModuleSource::cli();
        let mut interner = ModuleSourceInterner::new();
        let importer = interner.local("./main.wado");
        let key = table.define(
            &core_cli,
            AstId::fresh(),
            "println",
            SymbolKind::Function(FunctionSymbol {
                params: vec![],
                return_type: None,
                effects: vec![],
                is_builtin: true,
                cm_import: None,
            }),
            Visibility::Public,
            None,
        );

        table.register_import(&importer, "println", key, None);

        let symbol = table.imported(&importer, "println");
        assert!(symbol.is_some());
        assert_eq!(symbol.unwrap().name, "println");

        // The import is scoped to `importer`; another module does not see it.
        let other = interner.local("./other.wado");
        assert!(table.imported(&other, "println").is_none());
    }
}
