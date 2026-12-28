//! Semantic analyzer for Wado
//!
//! The analyzer performs:
//! 1. Symbol table construction from pre-loaded modules
//! 2. Import validation
//! 3. Name resolution (binding identifiers to their definitions)

use std::hash::Hash;

use crate::ast::{
    AstId, AstVisitor, CmImport, Function, FunctionSite, GenericParam, Ident, ImportAttributes,
    InterfaceDecl, Item, Module, SelfKind, UseDecl, UseItem, UseNameSpelling, Visibility,
    WorldExport, bound_name, cm_import_of, cm_interface_name_of, for_each_function,
    walk_generic_params, walk_item,
};
use crate::attribute::{AttributeFault, check, for_each_attribute};
use crate::compiler_host::{Code, CompilerHost, Diagnostic, DiagnosticSpan, Severity};
use crate::component_model::cm_definition;
use crate::hashmap;
use crate::kiln::InvocationIndex;
use crate::loader::{resolve_use_decl_source, wasm_asset_kind_from_attrs};
use crate::logger::{Bail, Logger};
use crate::module_path::{names_package, validate_module_path};
use crate::module_source::{ModuleSource, ModuleSourceInterner, PackageId};
use crate::name::{
    interface_basename, mangle_local_method, namespace_member_alias, wado_identifier,
};
use crate::path::is_cwd_relative;
use crate::reach::{Reach, Reaches};
use crate::remote::is_remote;
use crate::symbol::{
    EffectSymbol, EnumSymbol, FlagsSymbol, FunctionSymbol, GlobalSymbol, NewtypeSymbol,
    ResourceSymbol, StructSymbol, Symbol, SymbolKind, SymbolTable, TraitSymbol, VariantSymbol,
    WorldExportSymbol, WorldImportSymbol, WorldSymbol,
};
use crate::syntax::undeclarable_name_message;
use crate::token::Span;
use crate::unparse::unparse_type_into;
use crate::wit_consume::exported_interfaces;
use std::cell::RefCell;
use std::rc::Rc;

/// `true` when this `use` declares a wasm asset import
/// (`with { type: "wat" | "wasm" }`).
fn is_wasm_asset_use_decl(use_decl: &UseDecl) -> bool {
    wasm_asset_kind_from_attrs(use_decl.attributes.as_ref()).is_some()
}

/// `true` when `source`, imported by `from` with `attrs`, may be pinned by an
/// `integrity`: a remote file, or a package with no `git` source, which a
/// registry may serve.
fn takes_integrity(source: &str, from: &ModuleSource, attrs: &ImportAttributes) -> bool {
    let remote = is_remote(source) || (from.is_remote() && is_cwd_relative(source));
    remote || (names_package(source) && attrs.git().is_none())
}

/// One name a `use` imports, as it is written.
struct Specifier<'a> {
    /// The node of the name in the source module.
    site: AstId,
    name: &'a str,
    name_span: Span,
    alias: Option<&'a Ident>,
}

/// Every item and type or effect parameter `module` declares under a name only
/// a member may take: an expression keyword's, or the `builtin` prefix's.
fn undeclarable_named_declarations(module: &Module) -> Vec<(String, Span)> {
    struct Names(Vec<(String, Span)>);
    impl Names {
        fn check(&mut self, name: &str, span: Span) {
            if undeclarable_name_message(name).is_some() {
                self.0.push((name.to_string(), span));
            }
        }
    }
    impl AstVisitor<'_> for Names {
        fn visit_item(&mut self, item: &Item) {
            let at = item.name_span();
            match item {
                Item::Function(d) => self.check(&d.name, at),
                Item::Interface(d) => self.check(&d.name, at),
                Item::Struct(d) => self.check(&d.name, at),
                Item::Newtype(d) => self.check(&d.name, at),
                Item::Trait(d) => self.check(&d.name, at),
                Item::Resource(d) => self.check(&d.name, at),
                Item::World(d) => self.check(&d.name, at),
                Item::Global(d) => self.check(&d.name, at),
                Item::BuiltinTypeDecl(d) => self.check(&d.name, at),
                Item::Enum(d) => self.check(&d.name, at),
                Item::Variant(d) => self.check(&d.name, at),
                Item::Flags(d) => self.check(&d.name, at),
                Item::Use(_)
                | Item::Impl(_)
                | Item::Test(_)
                | Item::TupleTypeDecl(_)
                | Item::Error(_) => {}
            }
            walk_item(self, item);
        }

        fn visit_generic_params(&mut self, params: &[GenericParam]) {
            for param in params {
                self.check(&param.name, param.name_span);
            }
            walk_generic_params(self, params);
        }
    }
    let mut names = Names(Vec::new());
    for item in &module.items {
        names.visit_item(item);
    }
    names.0
}

/// Each member a declaration of `module` declares again, as its first
/// declaration's duplicate. An interface's and a resource's operations are
/// symbols, which [`Analyzer::define_unique`] tells apart.
fn members_declared_twice(module: &Module) -> Vec<AnalyzeError> {
    struct Twice(Vec<AnalyzeError>);
    impl Twice {
        /// `members` are the names of one kind, each with what else tells two
        /// apart.
        fn check<'m, K: Eq + Hash>(
            &mut self,
            owner: &str,
            members: impl IntoIterator<Item = (&'m str, K, Span)>,
        ) {
            let mut firsts: hashmap::IndexMap<(&str, K), Span> = hashmap::IndexMap::default();
            for (name, kind, span) in members {
                let first = *firsts.entry((name, kind)).or_insert(span);
                if first != span {
                    self.0.push(AnalyzeError::DuplicateDefinition {
                        name: mangle_local_method(owner, name),
                        span,
                        first,
                    });
                }
            }
        }
    }
    impl AstVisitor<'_> for Twice {
        fn visit_item(&mut self, item: &Item) {
            match item {
                Item::Struct(d) => {
                    self.check(
                        &d.name,
                        d.fields.iter().map(|f| (&*f.name, (), f.name_span)),
                    );
                }
                Item::Enum(d) => {
                    self.check(&d.name, d.cases.iter().map(|c| (&*c.name, (), c.name_span)));
                }
                Item::Variant(d) => {
                    self.check(&d.name, d.cases.iter().map(|c| (&*c.name, (), c.name_span)));
                }
                Item::Flags(d) => {
                    self.check(&d.name, d.flags.iter().map(|f| (&*f.name, (), f.name_span)));
                }
                Item::Trait(d) => {
                    let methods = d.methods.iter();
                    self.check(&d.name, methods.map(|m| (&*m.name, (), m.name_span)));
                    let types = d.associated_types.iter();
                    self.check(&d.name, types.map(|t| (&*t.name, (), t.name_span)));
                }
                Item::Impl(d) => {
                    let mut owner = String::new();
                    unparse_type_into(&d.ty, &mut owner);
                    // An `#[unavailable]` method reserves an instance name or a
                    // static one, two names on one type, and answers only where
                    // no method does.
                    let methods = d.methods.iter().map(|m| {
                        let reserved = (m.unavailable_attr()).map(|_| {
                            (m.params.first()).is_some_and(|p| p.self_kind != SelfKind::None)
                        });
                        (&*m.name, reserved, m.name_span)
                    });
                    self.check(&owner, methods);
                    let types = d.associated_types.iter();
                    self.check(&owner, types.map(|t| (&*t.name, (), t.name_span)));
                    let constants = d.constants.iter();
                    self.check(&owner, constants.map(|c| (&*c.name, (), c.name_span)));
                }
                Item::Function(_)
                | Item::Interface(_)
                | Item::Resource(_)
                | Item::Newtype(_)
                | Item::World(_)
                | Item::Global(_)
                | Item::BuiltinTypeDecl(_)
                | Item::TupleTypeDecl(_)
                | Item::Use(_)
                | Item::Test(_)
                | Item::Error(_) => {}
            }
            walk_item(self, item);
        }
    }
    let mut twice = Twice(Vec::new());
    for item in &module.items {
        twice.visit_item(item);
    }
    twice.0
}

/// Whether a module's functions may omit a body without naming what backs it.
fn allows_bodyless_functions(module_source: &ModuleSource) -> bool {
    matches!(module_source, ModuleSource::Core { name } if name.as_str() == "builtin")
        || takes_names_from_elsewhere(module_source)
}

/// Whether a module's declarations are a foreign export table's (WIT or a Wasm
/// asset), which no Wado source spelled.
fn takes_names_from_elsewhere(module_source: &ModuleSource) -> bool {
    match module_source {
        ModuleSource::Binding { .. } | ModuleSource::Wasm { .. } => true,
        ModuleSource::Core { .. }
        | ModuleSource::Local { .. }
        | ModuleSource::Dependency { .. }
        | ModuleSource::Remote { .. }
        | ModuleSource::EntryPoint { .. }
        | ModuleSource::Redirected { .. } => false,
        ModuleSource::Effect(head) => takes_names_from_elsewhere(head.module()),
    }
}

/// What is wrong with the function `site` declares, if anything.
fn declaration_fault(
    site: FunctionSite<'_>,
    func: &Function,
    module_source: &ModuleSource,
) -> Option<AnalyzeError> {
    if let Some(attr) = func.unavailable_attr() {
        let fault = if !site.allows_unavailable() {
            UnavailableFault::Placement
        } else if func.body.is_some() {
            UnavailableFault::HasBody
        } else if func.is_export {
            UnavailableFault::Exported
        } else if attr.unavailable_reason().is_none_or(str::is_empty) {
            UnavailableFault::NoReason
        } else {
            return None;
        };
        return Some(AnalyzeError::MalformedUnavailable {
            fault,
            span: func.name_span,
        });
    }
    if !site.needs_body()
        || func.body.is_some()
        || func.is_cm_import()
        || allows_bodyless_functions(module_source)
    {
        return None;
    }
    Some(AnalyzeError::MissingFunctionBody {
        name: func.name.clone(),
        span: func.name_span,
    })
}

/// Error that can occur during analysis
#[derive(Debug, Clone)]
pub enum AnalyzeError {
    /// Module not found (not in pre-loaded modules)
    ModuleNotFound {
        module_source: ModuleSource,
        span: Span,
    },
    /// Symbol not found in module
    ImportNotFound {
        module_source: ModuleSource,
        name: String,
        span: Span,
    },
    /// A name two items of one rank share, so it names neither: an operation
    /// two default interfaces declare, a basename two interfaces share, or a
    /// full name without a version where the module offers two. `candidates`
    /// spells each item as a `use` reaches it.
    AmbiguousName {
        module_source: ModuleSource,
        name: String,
        candidates: Vec<String>,
        span: Span,
    },
    /// Duplicate top-level definition within a single module.
    ///
    /// `span` is the location of the duplicate; `first` is the location of
    /// the original definition that the duplicate collides with.
    DuplicateDefinition {
        name: String,
        span: Span,
        first: Span,
    },
    /// An import whose local name the module also declares.
    ///
    /// Nothing can answer which one a reference means, so the layerings that
    /// resolve names each pick one and they need not agree. Rejecting the
    /// program is the only honest answer.
    ImportShadowsDefinition {
        name: String,
        span: Span,
        declared: Span,
    },
    /// A function declared without a body where nothing supplies one.
    MissingFunctionBody { name: String, span: Span },
    /// A declaration or import under a name neither may take: a keyword that
    /// begins an expression, or the `builtin` prefix.
    UndeclarableName { name: String, span: Span },
    /// An `#[unavailable]` that cannot report what it was written to report.
    MalformedUnavailable { fault: UnavailableFault, span: Span },
    /// Undefined symbol reference
    UndefinedSymbol { name: String, span: Span },
    /// Invalid module path (not a valid URI reference)
    InvalidModulePath {
        path: String,
        message: String,
        span: Span,
    },
    /// Type name collides with a prelude type
    PreludeTypeCollision { name: String, span: Span },
    /// Import of a symbol that is not visible at the import site: a
    /// file-private symbol (no modifier), or an `internal` symbol reached
    /// from a different package.
    SymbolNotVisible {
        name: String,
        module_source: ModuleSource,
        reach: Reach,
        span: Span,
    },
    /// A `pub use` / `internal use` that promises more reach than the item it
    /// names actually has.
    ReExportWidensVisibility {
        name: String,
        module_source: ModuleSource,
        source_reach: Reach,
        reexport_visibility: Visibility,
        span: Span,
    },
    /// A struct a package publishes, by `export` or by `export use`, with a
    /// field that is not `pub`: WIT has no private field.
    PrivateFieldPublished {
        owner: String,
        field: String,
        adopted: bool,
        span: Span,
    },
    /// An `export use` naming something its package cannot publish.
    ExportUseUnpublishable {
        name: String,
        why: Unpublishable,
        span: Span,
    },
    /// An `export use` publishing a type its package already publishes under
    /// another name: WIT gives a type one name.
    ExportUseRenamedTwice {
        name: String,
        earlier: String,
        published: String,
        span: Span,
    },
}

/// What is wrong with an `#[unavailable]` declaration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnavailableFault {
    /// The declaration keeps a body, which the attribute stands in for.
    HasBody,
    /// No reason, or an empty one.
    NoReason,
    /// Written where the attribute is not placed.
    Placement,
    /// Written on an `export fn`, which promises the boundary a function.
    Exported,
}

impl UnavailableFault {
    fn message(self) -> &'static str {
        match self {
            Self::HasBody => {
                "`#[unavailable]` replaces a body; this declaration has one, so remove one of them"
            }
            Self::NoReason => {
                "`#[unavailable]` needs a reason, as `#[unavailable(\"write `x` instead\")]`"
            }
            Self::Placement => {
                "`#[unavailable]` belongs on a module function, or on a method of an `impl`, a trait or a resource"
            }
            Self::Exported => {
                "`export` lowers a function at the component boundary; an `#[unavailable]` one has none to lower"
            }
        }
    }
}

impl AnalyzeError {
    /// The code, message, and location this error reports.
    fn render(&self) -> (Code, String, Span) {
        match self {
            AnalyzeError::ModuleNotFound {
                module_source,
                span,
            } => (
                Code::ModuleNotFound,
                format!("module not found: '{module_source}'"),
                *span,
            ),
            AnalyzeError::ImportNotFound {
                module_source,
                name,
                span,
            } => (
                Code::ImportNotFound,
                format!("symbol '{name}' not found in module '{module_source}'"),
                *span,
            ),
            AnalyzeError::AmbiguousName {
                module_source,
                name,
                candidates,
                span,
            } => (
                Code::ImportNotFound,
                format!(
                    "'{name}' names more than one item of module '{module_source}'; \
                     write the one you mean: {}",
                    candidates
                        .iter()
                        .map(|candidate| format!("`{candidate}`"))
                        .collect::<Vec<_>>()
                        .join(", "),
                ),
                *span,
            ),
            AnalyzeError::DuplicateDefinition { name, span, first } => (
                Code::DuplicateDefinition,
                if first.is_synthetic() {
                    format!("duplicate definition '{name}'")
                } else {
                    format!(
                        "duplicate definition '{name}' (first defined at {}:{})",
                        first.line, first.column
                    )
                },
                *span,
            ),
            AnalyzeError::ImportShadowsDefinition {
                name,
                span,
                declared,
            } => (
                Code::DuplicateDefinition,
                format!(
                    "import of '{name}' collides with the declaration at {}:{}",
                    declared.line, declared.column
                ),
                *span,
            ),
            AnalyzeError::MissingFunctionBody { name, span } => (
                Code::MissingFunctionBody,
                format!("function '{name}' has no body"),
                *span,
            ),
            AnalyzeError::UndeclarableName { name, span } => (
                Code::InvalidSyntax,
                undeclarable_name_message(name).expect("only an undeclarable name is reported"),
                *span,
            ),
            AnalyzeError::MalformedUnavailable { fault, span } => (
                Code::MalformedUnavailable,
                fault.message().to_string(),
                *span,
            ),
            AnalyzeError::UndefinedSymbol { name, span } => (
                Code::UndefinedVariable,
                format!("undefined symbol '{name}'"),
                *span,
            ),
            AnalyzeError::InvalidModulePath {
                path,
                message,
                span,
            } => (
                Code::ModuleNotFound,
                format!("invalid module path '{path}': {message}"),
                *span,
            ),
            AnalyzeError::PreludeTypeCollision { name, span } => (
                Code::DuplicateDefinition,
                format!("type '{name}' conflicts with prelude type of the same name"),
                *span,
            ),
            AnalyzeError::SymbolNotVisible {
                name,
                module_source,
                reach,
                span,
            } => (
                Code::PrivateSymbol,
                symbol_not_visible_message(name, module_source, reach),
                *span,
            ),
            AnalyzeError::ReExportWidensVisibility {
                name,
                module_source,
                source_reach,
                reexport_visibility,
                span,
            } => (
                Code::PrivateSymbol,
                reexport_widens_message(name, module_source, source_reach, *reexport_visibility),
                *span,
            ),
            AnalyzeError::PrivateFieldPublished {
                owner,
                field,
                adopted,
                span,
            } => (
                Code::CmBoundaryType,
                format!(
                    "`{owner}` is {}, so its field `{field}` must be `pub`: WIT shows every field of a record",
                    if *adopted {
                        "published by `export use`"
                    } else {
                        "`export`"
                    }
                ),
                *span,
            ),
            AnalyzeError::ExportUseUnpublishable { name, why, span } => (
                Code::CmBoundaryType,
                match why {
                    Unpublishable::NotType => {
                        format!("`export use` publishes a type, and `{name}` is not one")
                    }
                    Unpublishable::Resource => format!(
                        "`{name}` is a resource, and `export use` publishes only a struct, enum, variant, flags or newtype"
                    ),
                    Unpublishable::CmBound => format!(
                        "`{name}` belongs to the interface its `#[cm]` binds, so `export use` cannot publish it again"
                    ),
                    Unpublishable::Generic => format!(
                        "`{name}` is generic, and WIT has no generic type, so `export use` cannot publish it"
                    ),
                },
                *span,
            ),
            AnalyzeError::ExportUseRenamedTwice {
                name,
                earlier,
                published,
                span,
            } => (
                Code::CmBoundaryType,
                format!(
                    "`{name}` is already published as `{earlier}`, so `export use` cannot publish it as `{published}` too: WIT gives a type one name"
                ),
                *span,
            ),
        }
    }
}

/// Why an `export use` cannot publish what it names.
#[derive(Debug, Clone, Copy)]
pub enum Unpublishable {
    NotType,
    Resource,
    CmBound,
    Generic,
}

fn reexport_widens_message(
    name: &str,
    module_source: &ModuleSource,
    source_reach: &Reach,
    reexport_visibility: Visibility,
) -> String {
    let reexport = reexport_visibility.keyword(None);
    let reexport = reexport.trim_end();
    format!(
        "`{reexport} use` of '{name}' reaches further than '{name}' itself, which is \
         {} in '{module_source}'; widen the declaration, or narrow the re-export",
        source_reach.phrase()
    )
}

pub(crate) fn symbol_not_visible_message(
    name: &str,
    module_source: &ModuleSource,
    reach: &Reach,
) -> String {
    match reach {
        Reach::Within { sets, .. } if sets.is_empty() => format!(
            "symbol '{name}' is `internal` to '{module_source}' and cannot be imported \
             from another package; mark it `pub` to export it across packages"
        ),
        Reach::Within { .. } => format!(
            "symbol '{name}' in '{module_source}' is {}, and this module is not one of \
             them; widen the declaration",
            reach.phrase()
        ),
        // `Everywhere` never reaches here (always importable); folded in for exhaustiveness.
        Reach::File(_) | Reach::Nowhere | Reach::Everywhere => format!(
            "symbol '{name}' is private to '{module_source}' and cannot be imported; \
             mark it `internal` (same package) or `pub` (cross package) to export it"
        ),
    }
}

/// Why a field or member `what` cannot be `verb` (accessed, called, read)
/// from here.
pub(crate) fn member_not_visible_message(what: &str, verb: &str, reach: &Reach) -> String {
    match reach {
        Reach::Within { sets, .. } if sets.is_empty() => format!(
            "{what} is `internal` to its package and cannot be {verb} from another package; \
             mark it `pub` to expose it across packages"
        ),
        Reach::Within { .. } => format!(
            "{what} is {}, and this module is not one of them; widen the declaration",
            reach.phrase()
        ),
        Reach::File(_) | Reach::Nowhere | Reach::Everywhere => format!(
            "{what} is private to its defining file; mark it `internal` (same package) or `pub` \
             (cross package) to widen access"
        ),
    }
}

impl From<AnalyzeError> for Diagnostic {
    fn from(e: AnalyzeError) -> Self {
        let (code, message, span) = e.render();
        Diagnostic {
            severity: Severity::Error,
            code,
            message,
            span: Some(DiagnosticSpan::from_span(&span, None)),
        }
    }
}

/// Semantic analyzer
///
/// Builds a symbol table from pre-loaded modules and validates imports.
pub struct Analyzer<'a, H: CompilerHost> {
    /// The symbol table being built
    pub symbols: SymbolTable,
    /// Logger for emitting diagnostics
    logger: &'a Logger<'a, H>,
    /// Modules loaded implicitly by the compiler (not by user imports)
    implicit_modules: hashmap::IndexSet<ModuleSource>,
    entry_module_source: ModuleSource,
    /// Kiln invocation redirects consulted by the import-resolution paths
    /// (`validate_imports`, re-export registration). Empty when the
    /// compilation did not run the Kiln pipeline.
    invocations: InvocationIndex,
    /// `ModuleSource` interner shared with the loader. Forwarded to
    /// [`resolve_use_decl_source`] so analyze-phase imports get
    /// canonicalized identities.
    interner: Rc<RefCell<ModuleSourceInterner>>,
    /// The names two items of one rank of a component share, which import
    /// neither, each with the items as a `use` reaches them.
    ambiguous_names: hashmap::IndexMap<(ModuleSource, String), Vec<String>>,
    /// The name each package's `export use` publishes an adopted type under.
    adopted_names: hashmap::IndexMap<(PackageId, AstId), String>,
}

impl<'a, H: CompilerHost> Analyzer<'a, H> {
    /// Create a new analyzer
    pub fn new(logger: &'a Logger<'a, H>) -> Self {
        Self {
            symbols: SymbolTable::new(),
            logger,
            implicit_modules: hashmap::IndexSet::default(),
            entry_module_source: ModuleSource::entry_point_uninitialized(),
            invocations: InvocationIndex::new(),
            interner: Rc::new(RefCell::new(ModuleSourceInterner::new())),
            ambiguous_names: hashmap::IndexMap::default(),
            adopted_names: hashmap::IndexMap::default(),
        }
    }

    /// Seed the analyzer with the loader's interner so import-site
    /// resolution canonicalizes module identities consistently.
    #[must_use]
    pub fn with_interner(mut self, interner: Rc<RefCell<ModuleSourceInterner>>) -> Self {
        self.interner = interner;
        self
    }

    /// Seed the analyzer with a Kiln invocation index. Call before
    /// [`Self::analyze_loaded_modules`] so import-site redirects line up
    /// with the loader's redirects.
    #[must_use]
    pub fn with_invocations(mut self, invocations: InvocationIndex) -> Self {
        self.invocations = invocations;
        self
    }

    /// Define a top-level symbol, emitting a `DuplicateDefinition` diagnostic
    /// if `name` is already defined directly in `module_source`.
    ///
    /// Duplicates are silently dropped (first-def wins).  Downstream phases
    /// rely on a single registration per `(module, name)`; this matches
    /// codegen's long-standing "first definition wins, skip the rest"
    /// behaviour and makes the error surface before those phases can
    /// miscompile against a different definition.
    fn define_unique(
        &mut self,
        module_source: &ModuleSource,
        ast_id: AstId,
        name: &str,
        kind: SymbolKind,
        visibility: Visibility,
        span: Span,
    ) -> Option<AstId> {
        if let Some(first) = self.symbols.defined_span_in_module(module_source, name) {
            let _ = self.logger.error_in(
                module_source,
                AnalyzeError::DuplicateDefinition {
                    name: name.to_string(),
                    span,
                    first,
                },
            );
            return None;
        }
        Some(
            self.symbols
                .define(module_source, ast_id, name, kind, visibility, Some(span)),
        )
    }

    /// Collect all definitions from a module into the symbol table
    fn collect_definitions(&mut self, module: &Module, module_source: &ModuleSource) {
        for item in &module.items {
            match item {
                Item::Function(func) => {
                    // A function is a builtin if:
                    // 1. It has no body (bodyless declaration like `pub fn foo();`)
                    // 2. Or it's defined in a core::* module
                    let is_builtin =
                        func.body.is_none() || matches!(module_source, ModuleSource::Core { .. });

                    let kind = SymbolKind::Function(FunctionSymbol {
                        params: func.params.iter().map(|p| p.name.clone()).collect(),
                        return_type: func.return_type.as_ref().map(|_| "unknown".to_string()),
                        effects: func.effects.iter().map(|e| e.name.clone()).collect(),
                        is_builtin,
                        cm_import: cm_import_of(&func.attrs).cloned(),
                    });

                    self.define_unique(
                        module_source,
                        func.id,
                        &func.name,
                        kind,
                        func.visibility,
                        func.span,
                    );
                }

                Item::Interface(effect) => {
                    let effect_cm_import = cm_interface_name_of(&effect.attrs);

                    let kind = SymbolKind::Effect(EffectSymbol {
                        methods: effect.methods.iter().map(|m| m.name.clone()).collect(),
                        cm_import: effect_cm_import,
                    });

                    self.define_unique(
                        module_source,
                        effect.id,
                        &effect.name,
                        kind,
                        effect.visibility,
                        effect.span,
                    );

                    // Also register each effect method as a function symbol
                    // with the fully qualified name "{Effect}.{method}"
                    // This allows importing them via use statements
                    for method in &effect.methods {
                        let cm_import = cm_import_of(&method.attrs).cloned();

                        let func_kind = SymbolKind::Function(FunctionSymbol {
                            params: method.params.iter().map(|p| p.name.clone()).collect(),
                            return_type: method.return_type.as_ref().map(|_| "unknown".to_string()),
                            effects: vec![effect.name.clone()], // Effect methods implicitly require their effect
                            is_builtin: matches!(module_source, ModuleSource::Core { .. }),
                            cm_import,
                        });

                        let qualified_name = mangle_local_method(&effect.name, &method.name);
                        self.define_unique(
                            module_source,
                            method.id,
                            &qualified_name,
                            func_kind,
                            effect.visibility,
                            method.span,
                        );
                    }
                }

                Item::Struct(struct_decl) => {
                    if struct_decl.is_export
                        && let Some(field) = struct_decl.first_private_field()
                    {
                        let _ = self.logger.error_in(
                            module_source,
                            AnalyzeError::PrivateFieldPublished {
                                owner: struct_decl.name.clone(),
                                field: field.name.clone(),
                                adopted: false,
                                span: field.span,
                            },
                        );
                    }
                    let kind = SymbolKind::Struct(StructSymbol {
                        fields: struct_decl.fields.iter().map(|f| f.name.clone()).collect(),
                    });

                    self.define_unique(
                        module_source,
                        struct_decl.id,
                        &struct_decl.name,
                        kind,
                        struct_decl.visibility,
                        struct_decl.span,
                    );
                }

                Item::Enum(enum_decl) => {
                    let kind = SymbolKind::Enum(EnumSymbol {
                        cases: enum_decl.cases.iter().map(|c| c.name.clone()).collect(),
                    });

                    self.define_unique(
                        module_source,
                        enum_decl.id,
                        &enum_decl.name,
                        kind,
                        enum_decl.visibility,
                        enum_decl.span,
                    );
                }

                Item::Variant(variant_decl) => {
                    let kind = SymbolKind::Variant(VariantSymbol {
                        cases: variant_decl.cases.iter().map(|c| c.name.clone()).collect(),
                    });

                    self.define_unique(
                        module_source,
                        variant_decl.id,
                        &variant_decl.name,
                        kind,
                        variant_decl.visibility,
                        variant_decl.span,
                    );
                }

                Item::Trait(trait_decl) => {
                    let kind = SymbolKind::Trait(TraitSymbol {
                        methods: trait_decl.methods.iter().map(|m| m.name.clone()).collect(),
                        type_params: trait_decl
                            .type_params
                            .iter()
                            .map(|p| p.name.clone())
                            .collect(),
                    });

                    self.define_unique(
                        module_source,
                        trait_decl.id,
                        &trait_decl.name,
                        kind,
                        trait_decl.visibility,
                        trait_decl.span,
                    );
                }

                Item::Newtype(newtype) => {
                    let mut aliased_type = String::new();
                    unparse_type_into(&newtype.ty, &mut aliased_type);
                    let kind = SymbolKind::Newtype(NewtypeSymbol { aliased_type });

                    self.define_unique(
                        module_source,
                        newtype.id,
                        &newtype.name,
                        kind,
                        newtype.visibility,
                        newtype.span,
                    );
                }

                Item::Resource(resource) => {
                    let kind = SymbolKind::Resource(ResourceSymbol {
                        methods: resource.methods.iter().map(|m| m.name.clone()).collect(),
                        cm_import: cm_import_of(&resource.attrs).cloned(),
                    });

                    self.define_unique(
                        module_source,
                        resource.id,
                        &resource.name,
                        kind,
                        resource.visibility,
                        resource.span,
                    );

                    // Register each resource method as a function symbol
                    // with the fully qualified name "{Resource}::{method}"
                    for method in &resource.methods {
                        let cm_import = cm_import_of(&method.attrs).cloned();

                        let func_kind = SymbolKind::Function(FunctionSymbol {
                            params: method.params.iter().map(|p| p.name.clone()).collect(),
                            return_type: method.return_type.as_ref().map(|_| "unknown".to_string()),
                            effects: vec![], // Resource methods don't have effect requirements
                            is_builtin: matches!(module_source, ModuleSource::Core { .. }),
                            cm_import,
                        });

                        let qualified_name = mangle_local_method(&resource.name, &method.name);
                        self.define_unique(
                            module_source,
                            method.id,
                            &qualified_name,
                            func_kind,
                            resource.visibility,
                            method.span,
                        );
                    }
                }

                Item::World(world) => {
                    let kind = SymbolKind::World(WorldSymbol {
                        imports: world
                            .imports
                            .iter()
                            .map(|i| WorldImportSymbol {
                                interface_name: i.interface.name.clone(),
                            })
                            .collect(),
                        exports: world
                            .exports
                            .iter()
                            .map(|e| match e {
                                WorldExport::Interface(iface) => WorldExportSymbol::Interface {
                                    interface_name: iface.interface.name.clone(),
                                },
                                WorldExport::Function(func) => WorldExportSymbol::Function {
                                    name: func.name.clone(),
                                    is_async: func.is_async,
                                    params: func.params.iter().map(|p| p.name.clone()).collect(),
                                    return_type: func
                                        .return_type
                                        .as_ref()
                                        .map(|_| "unknown".to_string()),
                                },
                            })
                            .collect(),
                    });

                    self.define_unique(
                        module_source,
                        world.id,
                        &world.name,
                        kind,
                        world.visibility,
                        world.span,
                    );
                }

                Item::Use(_) => {
                    // Use declarations are handled in validate_imports
                }

                Item::Impl(_) => {
                    // Impl blocks are handled later
                }

                Item::Flags(flags_decl) => {
                    let kind = SymbolKind::Flags(FlagsSymbol {
                        members: flags_decl.flags.iter().map(|m| m.name.clone()).collect(),
                    });

                    self.define_unique(
                        module_source,
                        flags_decl.id,
                        &flags_decl.name,
                        kind,
                        flags_decl.visibility,
                        flags_decl.span,
                    );
                }

                Item::Test(_) => {
                    // Test declarations are handled in the elaborator, not in the symbol table.
                    // Tests are converted to functions with generated names.
                }

                Item::Global(global) => {
                    let kind = SymbolKind::Global(GlobalSymbol {
                        is_mut: global.mutable,
                    });

                    self.define_unique(
                        module_source,
                        global.id,
                        &global.name,
                        kind,
                        global.visibility,
                        global.span,
                    );
                }

                Item::TupleTypeDecl(_) => {
                    // Tuple type family declaration — handled in orchestration
                }

                Item::BuiltinTypeDecl(decl) => {
                    // Named definition-less builtin type (`pub type Array<T>;`).
                    // Register a type symbol so it has a declaration site (LSP,
                    // `pub use`, prelude collision protection); its resolution
                    // to a builtin `ResolvedType` is wired in the elaborator.
                    self.define_unique(
                        module_source,
                        decl.id,
                        &decl.name,
                        SymbolKind::BuiltinType,
                        decl.visibility,
                        decl.span,
                    );
                }

                Item::Error(_) => {
                    // Error-recovery placeholder; no symbol to define.
                }
            }
        }
    }

    /// Check for type names that collide with prelude-exported types.
    ///
    /// Runs after pub use processing so that `is_prelude_type` can resolve
    /// re-exports from `core:prelude`. Skipped for modules carrying
    /// `#![no_prelude]`: a module that opts out of the prelude auto-import
    /// is also opting out of the prelude's name reservation, and the
    /// bundled stdlib files that *implement* the prelude carry the
    /// attribute precisely so they can define names like `Option`, `Eq`,
    /// `List` without being flagged as collisions with themselves.
    fn check_prelude_collisions(&mut self, module: &Module, module_source: &ModuleSource) {
        if module.has_no_prelude() {
            return;
        }
        for item in &module.items {
            let (name, span) = match item {
                Item::Struct(d) => (&d.name, d.span),
                Item::Enum(d) => (&d.name, d.span),
                Item::Variant(d) => (&d.name, d.span),
                Item::Newtype(d) => (&d.name, d.span),
                Item::Resource(d) => (&d.name, d.span),
                Item::Flags(d) => (&d.name, d.span),
                _ => continue,
            };
            if self.symbols.is_prelude_type(name) {
                let _ = self.logger.error_in(
                    module_source,
                    AnalyzeError::PreludeTypeCollision {
                        name: name.clone(),
                        span,
                    },
                );
            }
        }
    }

    /// Look up a symbol in a specific module
    #[expect(clippy::disallowed_methods, reason = "the table's lookup, re-exported")]
    pub fn lookup_in_module(&self, module_source: &ModuleSource, name: &str) -> Option<&Symbol> {
        self.symbols.lookup_in_module(module_source, name)
    }

    /// Get the symbol table
    pub fn into_symbols(self) -> SymbolTable {
        self.symbols
    }

    /// Get a reference to the symbol table
    pub fn get_symbols(&self) -> &SymbolTable {
        &self.symbols
    }

    /// Analyze pre-loaded modules
    ///
    /// This method takes modules that were already loaded by `ModuleLoader`
    /// and builds a symbol table from them.
    ///
    /// # Arguments
    /// * `modules` - All modules including entry and dependencies
    /// * `entry_source` - Source of the entry module
    /// * `implicit_modules` - Set of implicitly loaded modules
    pub fn analyze_loaded_modules(
        &mut self,
        modules: &hashmap::IndexMap<ModuleSource, Module>,
        entry_source: &ModuleSource,
        implicit_modules: hashmap::IndexSet<ModuleSource>,
    ) -> Result<(), Bail> {
        self.implicit_modules = implicit_modules;
        self.entry_module_source = entry_source.clone();

        let (reaches, faults) = Reaches::build(modules, &self.interner.borrow());
        for (source, fault) in faults {
            match fault.severity {
                Severity::Warning => {
                    let mut span = fault
                        .span
                        .expect("a reach is diagnosed where it is written");
                    span.file = source.source_path();
                    self.logger.warn_at(fault.code, fault.message, span);
                }
                Severity::Error => {
                    let _ = self.logger.error_in(&source, fault);
                }
                Severity::Fatal | Severity::Info | Severity::Debug => {
                    unreachable!("a reach is diagnosed as an error or a warning")
                }
            }
        }
        self.symbols.set_reaches(reaches);

        for (source, module) in modules {
            self.collect_definitions(module, source);
        }

        // Re-exports need every module's symbols collected.
        for (source, module) in modules {
            self.process_reexports(module, source, modules);
        }

        // `is_prelude_type` resolves re-exports from core:prelude, so this
        // follows the re-export pass.
        for (source, module) in modules {
            self.check_prelude_collisions(module, source);
        }

        for (source, module) in modules {
            self.check_function_declarations(module, source);
            for error in members_declared_twice(module) {
                let _ = self.logger.error_in(source, error);
            }
            if !takes_names_from_elsewhere(source) {
                for (name, span) in undeclarable_named_declarations(module) {
                    let _ = self
                        .logger
                        .error_in(source, AnalyzeError::UndeclarableName { name, span });
                }
            }
        }

        for (source, module) in modules {
            self.check_attributes(module, source);
            self.check_import_attributes(module, source);
        }

        let _ = self.validate_all_imports(modules);

        self.logger.ok_or_bail(())
    }

    fn check_attributes(&self, module: &Module, module_source: &ModuleSource) {
        for_each_attribute(module, |written| {
            let Some(fault) = check(&written, module_source.is_program()) else {
                return;
            };
            let code = match fault {
                AttributeFault::Unknown => Code::UnknownAttr,
                AttributeFault::Misplaced { .. }
                | AttributeFault::Position { .. }
                | AttributeFault::Arguments { .. }
                | AttributeFault::Key { .. }
                | AttributeFault::Repeated { .. }
                | AttributeFault::RepeatedInModule
                | AttributeFault::NamePolicy { .. }
                | AttributeFault::StdlibOnly
                | AttributeFault::TrapsByDesign { .. }
                | AttributeFault::WorkloadInTodoModule => Code::AttrMisuse,
            };
            let _ = self.logger.error_in(
                module_source,
                Diagnostic {
                    severity: Severity::Error,
                    code,
                    message: fault.message(written.name),
                    span: Some(DiagnosticSpan::from_span(&written.span, None)),
                },
            );
        });
    }

    /// Report each `with` key nothing reads, and each value of the wrong kind,
    /// on its key. A generated import's clause is Kiln's to check, before the
    /// generator runs.
    fn check_import_attributes(&self, module: &Module, module_source: &ModuleSource) {
        for item in &module.items {
            let Item::Use(UseDecl {
                attributes: Some(attrs),
                source,
                ..
            }) = item
            else {
                continue;
            };
            if attrs.is_generated() {
                continue;
            }
            for (key, entry) in &attrs.entries {
                let message = if !ImportAttributes::STRING_KEYS.contains(&key.as_str()) {
                    format!(
                        "unknown import attribute `{key}`; `with` takes `{}`, or `{}`",
                        ImportAttributes::STRING_KEYS.join("`, `"),
                        ImportAttributes::GENERATOR,
                    )
                } else if entry.value.as_str().is_none() {
                    format!(
                        "import attribute `{key}` must be a string, got {}",
                        entry.value.kind(),
                    )
                } else if key == ImportAttributes::TYPE
                    && wasm_asset_kind_from_attrs(Some(attrs)).is_none()
                {
                    "import attribute `type` is `\"wasm\"` or `\"wat\"` without a `generator`; \
                     another type is a generator's to read"
                        .to_string()
                } else if key == ImportAttributes::INTEGRITY
                    && !takes_integrity(source, module_source, attrs)
                {
                    format!(
                        "import attribute `integrity` pins a remote file or a registry package, \
                         and `{source}` is neither"
                    )
                } else {
                    continue;
                };
                let _ = self.logger.error_in(
                    module_source,
                    Diagnostic {
                        severity: Severity::Error,
                        code: Code::ImportAttrInvalid,
                        message,
                        span: Some(DiagnosticSpan::from_span(&entry.key_span, None)),
                    },
                );
            }
        }
    }

    fn check_function_declarations(&self, module: &Module, module_source: &ModuleSource) {
        for_each_function(module, |site, func| {
            if let Some(error) = declaration_fault(site, func, module_source) {
                let _ = self.logger.error_in(module_source, error);
            }
        });
    }

    fn validate_all_imports(
        &mut self,
        modules: &hashmap::IndexMap<ModuleSource, Module>,
    ) -> Result<(), Bail> {
        for (source, module) in modules {
            self.validate_imports(module, source, modules)?;
        }
        Ok(())
    }

    /// Process re-export declarations (`pub use` / `internal use`) in a module.
    ///
    /// This registers re-export relationships without creating new symbols.
    /// The actual symbol resolution happens in `lookup_in_module` which
    /// follows re-export chains transparently.
    fn process_reexports(
        &mut self,
        module: &Module,
        module_source: &ModuleSource,
        all_modules: &hashmap::IndexMap<ModuleSource, Module>,
    ) {
        if module_source.is_wasm_asset() {
            self.reexport_default_interface(module, module_source);
            self.record_shared_basenames(module, module_source);
        }
        for use_decl in module.use_decls() {
            // A plain `use` is a file-private import that re-exports nothing.
            if !use_decl.visibility.reaches_beyond_file() {
                continue;
            }

            // Validate the import source. Wasm-asset imports skip
            // `validate_module_path` because their `./*.wat` /
            // `./*.wasm` paths are not normal Wado module paths.
            if !is_wasm_asset_use_decl(use_decl) && validate_module_path(&use_decl.source).is_err()
            {
                continue; // Error already collected in validate_imports
            }

            // Resolve the source path to ModuleSource, honoring
            // wasm-asset attributes and Kiln invocation redirects.
            let Some(source_module) = resolve_use_decl_source(
                &mut self.interner.borrow_mut(),
                module_source,
                use_decl,
                Some(&self.entry_module_source),
                &self.invocations,
            ) else {
                continue; // Bad wasm asset path; analyze emits the diagnostic.
            };

            // Check the module exists
            if !all_modules.contains_key(&source_module) {
                continue; // Error already collected in validate_imports
            }

            // Register re-exports (without creating new symbols)
            for use_item in &use_decl.items {
                match use_item {
                    UseItem::Simple {
                        name,
                        spelling,
                        alias,
                        ..
                    } => {
                        // `validate_imports` reports a full name that names no one interface.
                        let Some(name) =
                            &self.symbols.use_item_member(&source_module, name, spelling)
                        else {
                            continue;
                        };
                        self.symbols.register_reexport(
                            module_source,
                            bound_name(name, alias.as_ref()),
                            &source_module,
                            name,
                            use_decl.visibility,
                            alias.as_ref().map(|alias| alias.id),
                        );
                    }
                    UseItem::InterfaceFunctions {
                        interface_name,
                        functions,
                        ..
                    } => {
                        for func_item in functions {
                            let source_name = mangle_local_method(interface_name, &func_item.name);
                            self.symbols.register_reexport(
                                module_source,
                                bound_name(&func_item.name, func_item.alias.as_ref()),
                                &source_module,
                                &source_name,
                                use_decl.visibility,
                                func_item.alias.as_ref().map(|alias| alias.id),
                            );
                        }
                    }
                    UseItem::Wildcard | UseItem::Namespace(_) => {
                        // Wildcard/namespace import: no individual names to re-export
                    }
                }
            }
        }
    }

    /// A component's default interface is its binding module itself: each
    /// operation is also a module-level name, as a source library's `export fn`
    /// is, so the two consume alike. A name the module declares itself, or one
    /// two default interfaces share, stays behind its interface.
    fn reexport_default_interface(&mut self, module: &Module, module_source: &ModuleSource) {
        let defaults: Vec<(&InterfaceDecl, CmImport)> = exported_interfaces(module)
            .map(|(iface, _)| {
                let name =
                    cm_interface_name_of(&iface.attrs).expect("an exported interface is named");
                (iface, name)
            })
            .filter(|(_, name)| name.is_package_default())
            .collect();
        let mut owners: hashmap::IndexMap<&str, Vec<&(&InterfaceDecl, CmImport)>> =
            hashmap::IndexMap::default();
        for default in &defaults {
            for op in &default.0.methods {
                owners.entry(op.name.as_str()).or_default().push(default);
            }
        }
        for (op, ifaces) in owners {
            // A keyword names the operation as a member, but not as the
            // module-level name it is also offered under.
            let bare = wado_identifier(op);
            match ifaces.as_slice() {
                [(iface, _)] if !self.symbols.is_defined_in_module(module_source, &bare) => {
                    self.symbols.register_reexport(
                        module_source,
                        &bare,
                        module_source,
                        &mangle_local_method(&iface.name, op),
                        iface.visibility,
                        None,
                    );
                }
                [_] => {}
                shared => {
                    // An interface sharing its basename is declared under no
                    // name a `use` can write, so its full name stands in.
                    let candidates = shared
                        .iter()
                        .map(|(iface, cm)| {
                            if iface.name == interface_basename(cm) {
                                format!("{}::{op}", iface.name)
                            } else {
                                cm.interface_path_as_written()
                            }
                        })
                        .collect();
                    self.ambiguous_names
                        .insert((module_source.clone(), bare), candidates);
                }
            }
        }
    }

    /// Record each basename two of a component's interfaces share, which the
    /// bindings declare neither under (see `wit_consume`), unless a higher-rank
    /// item took it.
    fn record_shared_basenames(&mut self, module: &Module, module_source: &ModuleSource) {
        let mut sharing: hashmap::IndexMap<String, Vec<String>> = hashmap::IndexMap::default();
        for item in &module.items {
            if let Item::Interface(decl) = item
                && let Some(cm) = cm_interface_name_of(&decl.attrs)
            {
                let basename = interface_basename(&cm);
                if decl.name != basename
                    && !self.symbols.is_defined_in_module(module_source, &basename)
                {
                    sharing
                        .entry(basename)
                        .or_default()
                        .push(cm.interface_path_as_written());
                }
            }
        }
        for (basename, candidates) in sharing {
            assert!(candidates.len() > 1, "a basename no item takes is shared");
            self.ambiguous_names
                .insert((module_source.clone(), basename), candidates);
        }
    }

    /// Emit `SymbolNotVisible` when `name` is a binding in `target_module` not
    /// reachable from `from_module_source`. A name that is neither defined nor
    /// re-exported there is left to the `ImportNotFound` path.
    fn check_import_visibility(
        &self,
        from_module_source: &ModuleSource,
        target_module: &ModuleSource,
        name: &str,
        span: Span,
    ) -> Result<(), Bail> {
        if let Some(reach) =
            self.symbols
                .visibility_barrier(from_module_source, target_module, name)
        {
            self.logger.error_in(
                from_module_source,
                AnalyzeError::SymbolNotVisible {
                    name: name.to_string(),
                    module_source: target_module.clone(),
                    reach,
                    span,
                },
            )?;
        }
        Ok(())
    }

    /// Emit `ReExportWidensVisibility` when a `pub use` / `internal use`
    /// promises more reach than the item it names has.
    fn check_reexport_widening(
        &self,
        from_module_source: &ModuleSource,
        target_module: &ModuleSource,
        name: &str,
        reexport_visibility: Visibility,
        span: Span,
    ) -> Result<(), Bail> {
        if !reexport_visibility.reaches_beyond_file() {
            return Ok(());
        }
        let Some(source_reach) = self.symbols.effective_reach_in_module(target_module, name) else {
            return Ok(());
        };
        let reaches = self.symbols.reaches();
        let reexport_reach = reaches.reach(reexport_visibility, from_module_source);
        if reaches.lies_within(&reexport_reach, &source_reach) {
            return Ok(());
        }
        self.logger.error_in(
            from_module_source,
            AnalyzeError::ReExportWidensVisibility {
                name: name.to_string(),
                module_source: target_module.clone(),
                source_reach,
                reexport_visibility,
                span,
            },
        )
    }

    /// Reject `name` if no import may bind it.
    fn reject_undeclarable_name(
        &self,
        module_source: &ModuleSource,
        name: &str,
        span: Span,
    ) -> Result<(), Bail> {
        if undeclarable_name_message(name).is_none() {
            return Ok(());
        }
        self.logger.error_in(
            module_source,
            AnalyzeError::UndeclarableName {
                name: name.to_string(),
                span,
            },
        )
    }

    /// Imports `lookup_name` from `module_source` into `from` as `import_name`,
    /// or reports why it cannot.
    #[expect(
        clippy::disallowed_methods,
        reason = "an import names its member in the module it imports from, before any walk"
    )]
    fn import_symbol(
        &mut self,
        from: &ModuleSource,
        module_source: &ModuleSource,
        lookup_name: &str,
        specifier: &Specifier<'_>,
        visibility: Visibility,
    ) -> Result<(), Bail> {
        let name_span = specifier.name_span;
        let Some(symbol) = self.symbols.lookup_in_module(module_source, lookup_name) else {
            let key = (module_source.clone(), lookup_name.to_string());
            let error = match self.ambiguous_names.get(&key) {
                Some(candidates) => AnalyzeError::AmbiguousName {
                    module_source: module_source.clone(),
                    name: lookup_name.to_string(),
                    candidates: candidates.clone(),
                    span: name_span,
                },
                None => AnalyzeError::ImportNotFound {
                    module_source: module_source.clone(),
                    name: lookup_name.to_string(),
                    span: name_span,
                },
            };
            return self.logger.error_in(from, error);
        };
        let key = symbol.defined_at;
        self.check_import_visibility(from, module_source, lookup_name, name_span)?;
        self.check_reexport_widening(from, module_source, lookup_name, visibility, name_span)?;
        let import_name = bound_name(specifier.name, specifier.alias);
        let local_span = specifier.alias.map_or(name_span, |alias| alias.span);
        self.reject_import_collision(from, import_name, local_span)?;
        let exported =
            (self.symbols).register_specifier(specifier.site, module_source, lookup_name);
        let alias = specifier.alias.map(|alias| alias.id).or(exported);
        self.symbols.register_import(from, import_name, key, alias);
        Ok(())
    }

    /// The name a `use` item looks up in its source module (see
    /// [`SymbolTable::use_item_member`]); `None` once the error that a full
    /// interface name names no interface, or several versions of one, is
    /// reported.
    fn lookup_name(
        &self,
        from: &ModuleSource,
        module_source: &ModuleSource,
        name: &str,
        spelling: &UseNameSpelling,
        span: Span,
    ) -> Result<Option<String>, Bail> {
        if let Some(member) = self.symbols.use_item_member(module_source, name, spelling) {
            return Ok(Some(member));
        }
        let UseNameSpelling::InterfaceName(wanted, _) = spelling else {
            unreachable!("an identifier names its own member");
        };
        let found = self.symbols.interfaces_named(module_source, wanted);
        let error = match found.as_slice() {
            [] => AnalyzeError::ImportNotFound {
                module_source: module_source.clone(),
                name: name.to_string(),
                span,
            },
            several => AnalyzeError::AmbiguousName {
                module_source: module_source.clone(),
                name: name.to_string(),
                candidates: several
                    .iter()
                    .map(|(_, symbol)| {
                        symbol
                            .cm_import()
                            .expect("an interface found by its `#[cm]`")
                            .interface_path_as_written()
                    })
                    .collect(),
                span,
            },
        };
        self.logger.error_in(from, error)?;
        Ok(None)
    }

    /// Reject an import whose local name the module also declares: the name
    /// would mean two declarations at once. An alias says which one is meant.
    fn reject_import_collision(
        &self,
        module_source: &ModuleSource,
        local_name: &str,
        span: Span,
    ) -> Result<(), Bail> {
        self.reject_undeclarable_name(module_source, local_name, span)?;
        let Some(declared) = self
            .symbols
            .defined_span_in_module(module_source, local_name)
        else {
            return Ok(());
        };
        self.logger.error_in(
            module_source,
            AnalyzeError::ImportShadowsDefinition {
                name: local_name.to_string(),
                span,
                declared,
            },
        )
    }

    /// Validate imports in a module (for pre-loaded modules)
    fn validate_imports(
        &mut self,
        module: &Module,
        from_module_source: &ModuleSource,
        all_modules: &hashmap::IndexMap<ModuleSource, Module>,
    ) -> Result<(), Bail> {
        for use_decl in module.use_decls() {
            // Wasm-asset imports skip the regular module-path
            // validator because their `./*.wat` / `./*.wasm`
            // paths are not normal Wado module paths.
            if !is_wasm_asset_use_decl(use_decl)
                && let Err(message) = validate_module_path(&use_decl.source)
            {
                self.logger.error_in(
                    from_module_source,
                    AnalyzeError::InvalidModulePath {
                        path: use_decl.source.value.clone(),
                        message,
                        span: use_decl.span,
                    },
                )?;
                continue;
            }

            // Resolve the import path to ModuleSource, honoring
            // wasm-asset attributes and Kiln invocation redirects.
            let Some(module_source) = resolve_use_decl_source(
                &mut self.interner.borrow_mut(),
                from_module_source,
                use_decl,
                Some(&self.entry_module_source),
                &self.invocations,
            ) else {
                self.logger.error_in(
                    from_module_source,
                    AnalyzeError::InvalidModulePath {
                        path: use_decl.source.value.clone(),
                        message: "wasm asset paths must be relative (`./` or `../`); \
                             absolute namespace-qualified paths are not supported here"
                            .to_string(),
                        span: use_decl.span,
                    },
                )?;
                continue;
            };

            // Check the module exists in pre-loaded modules
            if !all_modules.contains_key(&module_source) {
                self.logger.error_in(
                    from_module_source,
                    AnalyzeError::ModuleNotFound {
                        module_source: module_source.clone(),
                        span: use_decl.span,
                    },
                )?;
                continue;
            }

            // Register imported symbols
            for use_item in &use_decl.items {
                match use_item {
                    UseItem::Simple {
                        id,
                        name,
                        spelling,
                        name_span,
                        alias,
                    } => {
                        let Some(lookup) = self.lookup_name(
                            from_module_source,
                            &module_source,
                            name,
                            spelling,
                            *name_span,
                        )?
                        else {
                            continue;
                        };
                        let name = &lookup;
                        self.import_symbol(
                            from_module_source,
                            &module_source,
                            name,
                            &Specifier {
                                site: *id,
                                name,
                                name_span: *name_span,
                                alias: alias.as_ref(),
                            },
                            use_decl.visibility,
                        )?;
                        if use_decl.is_export {
                            self.check_adoption(
                                from_module_source,
                                &module_source,
                                name,
                                *name_span,
                                alias.as_ref(),
                                all_modules,
                            );
                        }
                    }
                    UseItem::InterfaceFunctions {
                        id,
                        interface_name,
                        functions,
                        ..
                    } => {
                        self.symbols
                            .register_specifier(*id, &module_source, interface_name);
                        for func_item in functions {
                            self.import_symbol(
                                from_module_source,
                                &module_source,
                                &mangle_local_method(interface_name, &func_item.name),
                                &Specifier {
                                    site: func_item.id,
                                    name: &func_item.name,
                                    name_span: func_item.name_span,
                                    alias: func_item.alias.as_ref(),
                                },
                                use_decl.visibility,
                            )?;
                            if use_decl.is_export {
                                let _ = self.logger.error_in(
                                    from_module_source,
                                    AnalyzeError::ExportUseUnpublishable {
                                        name: func_item.name.clone(),
                                        why: Unpublishable::NotType,
                                        span: func_item.name_span,
                                    },
                                );
                            }
                        }
                    }
                    UseItem::Wildcard => {
                        // Wildcard import: module is loaded for side effects only,
                        // no symbols to register
                    }
                    UseItem::Namespace(ns) => {
                        self.reject_import_collision(from_module_source, &ns.name, ns.span)?;
                        // Register each reachable member under its `ns$member`
                        // alias, matching how the elaborator canonicalizes
                        // `ns::member` at lookup time
                        // (`ModuleImports::canonical_ns_ref`).
                        let symbols: Vec<(String, AstId)> = self
                            .symbols
                            .reachable_members(from_module_source, &module_source)
                            .map(|(name, sym)| (name, sym.defined_at))
                            .collect();
                        for (name, sym_key) in symbols {
                            let alias = self.symbols.export_alias(&module_source, &name);
                            self.symbols.register_import(
                                from_module_source,
                                &namespace_member_alias(&ns.name, &name),
                                sym_key,
                                alias,
                            );
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// Diagnose an `export use` of `name` from `target`, published under
    /// `alias` where it gives one, that cannot publish it: it names no type,
    /// one a `#[cm]` binds to an interface of its own, a generic one, a type
    /// the package already publishes under another name (an `export` on its
    /// declaration publishes it under its own), or a struct with a field WIT
    /// could not show.
    #[expect(
        clippy::disallowed_methods,
        reason = "an `export use` names its member in the module it adopts from, before any walk"
    )]
    fn check_adoption(
        &mut self,
        from: &ModuleSource,
        target: &ModuleSource,
        name: &str,
        span: Span,
        alias: Option<&Ident>,
        all_modules: &hashmap::IndexMap<ModuleSource, Module>,
    ) {
        let Some(symbol) = self.symbols.lookup_in_module(target, name) else {
            return; // `import_symbol` reported it.
        };
        let published = bound_name(name, alias);
        let published_span = alias.map_or(span, |alias| alias.span);
        let name = name.to_string();
        let unpublishable = |why| AnalyzeError::ExportUseUnpublishable {
            name: name.clone(),
            why,
            span,
        };
        let error = match &symbol.kind {
            SymbolKind::Struct(_)
            | SymbolKind::Enum(_)
            | SymbolKind::Variant(_)
            | SymbolKind::Flags(_)
            | SymbolKind::Newtype(_) => {
                let item = all_modules[symbol.module_source()]
                    .items
                    .iter()
                    .find(|item| item.id() == symbol.defined_at)
                    .expect("a type symbol is defined by a module item");
                let decl = item.type_decl().expect("a type symbol names a type item");
                let declared_export = decl.is_export && symbol.module_source().same_package(from);
                let earlier = self
                    .adopted_names
                    .entry((from.package_id(), symbol.defined_at))
                    .or_insert_with(|| {
                        if declared_export {
                            decl.name
                        } else {
                            published
                        }
                        .to_string()
                    });
                if cm_definition(item).is_some() {
                    unpublishable(Unpublishable::CmBound)
                } else if !decl.type_params.is_empty() {
                    unpublishable(Unpublishable::Generic)
                } else if earlier != published {
                    AnalyzeError::ExportUseRenamedTwice {
                        name,
                        earlier: earlier.clone(),
                        published: published.to_string(),
                        span: published_span,
                    }
                } else if let Item::Struct(decl) = item
                    && let Some(field) = decl.first_private_field()
                {
                    AnalyzeError::PrivateFieldPublished {
                        owner: name,
                        field: field.name.clone(),
                        adopted: true,
                        span,
                    }
                } else {
                    return;
                }
            }
            SymbolKind::Resource(_) => unpublishable(Unpublishable::Resource),
            SymbolKind::Function(_)
            | SymbolKind::Effect(_)
            | SymbolKind::Trait(_)
            | SymbolKind::BuiltinType
            | SymbolKind::Variable(_)
            | SymbolKind::World(_)
            | SymbolKind::Global(_) => unpublishable(Unpublishable::NotType),
        };
        let _ = self.logger.error_in(from, error);
    }

    /// Get a copy of the implicit modules set
    pub fn get_implicit_modules(&self) -> &hashmap::IndexSet<ModuleSource> {
        &self.implicit_modules
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_synthesized_first_definition_states_no_position() {
        let err = AnalyzeError::DuplicateDefinition {
            name: "Trip".to_string(),
            span: Span::new(0, 0, 1, 1),
            first: Span::new(0, 0, 1, 1),
        };
        assert_eq!(err.render().1, "duplicate definition 'Trip'");
    }
}
