//! World registry for Component Model world definitions
//!
//! This module collects world definitions from lib/wasi/*.wado
//! and provides export signature information for code generation.
//!
//! Worlds are keyed by their fully-qualified name (e.g., "wasi:cli/command",
//! "wasi:http/service") derived from the `#[cm("...")]` attribute.

use crate::hashmap::{IndexMap, IndexSet};

use crate::ast::{
    Attribute, CmImport, Type, WorldDecl, WorldExport, WorldExportFn, WorldImport,
    cm_function_path, cm_import_of,
};
use crate::component_model::CmInterfaceRegistry;
use crate::defs::DefId;
use crate::kiln::GENERATOR_WORLD_FQ;
use crate::module_source::ModuleSource;
use crate::tir::TirFunction;

/// Well-known world name for the test world.
///
/// When `--world test` is specified, the compiler treats test functions as the
/// component's exports and DCEs everything else. This is a synthetic world
/// that is not registered in the `WorldRegistry` (its exports are derived
/// dynamically from the entry module's `TirTest` declarations).
pub const TEST_WORLD: &str = "test";

/// An operation of a guest effect a dependency component imports, which the
/// program answers through its handler: the program's component nests the
/// dependency and wires its import to a lift of the binding that calls
/// `wrapper`.
#[derive(Debug, Clone)]
pub struct GuestCallback {
    /// The operation's registry key, its CM function path
    /// (`test:hlc/highlight@0.1.0#highlight`), which also names its binding.
    pub function_key: String,
    /// The interface the operation belongs to.
    pub interface_fq: String,
    /// The dispatch wrapper the binding calls.
    pub wrapper: String,
}

/// What a compiled component imports: the part of its world only the backend
/// knows.
#[derive(Debug, Clone, Default)]
pub struct WorldSurface {
    /// Every CM interface FQ the component imports.
    pub imports: Vec<String>,
}

/// Information about a world export function.
///
/// World exports take two AST shapes (`export Foo;` interface form and
/// `export fn name(...);` function form). Both are normalized into this
/// flat struct: an `export Foo;` is expanded by the registry into one
/// `WorldExportInfo` per interface method, with `from_interface_fq`
/// populated. Bare function exports leave `from_interface_fq` as `None`.
#[derive(Debug, Clone)]
pub struct WorldExportInfo {
    /// Function name (e.g., `"run"`, `"handle"`)
    pub name: String,
    /// Whether this is an async function
    pub is_async: bool,
    /// Parameter types
    pub params: Vec<(String, Type)>,
    /// Return type (if any)
    pub return_type: Option<Type>,
    /// CM FQ of the parent interface when this export was synthesized from
    /// an `export Foo;` interface reference (e.g.,
    /// `"wasi:http/handler@0.3.0"`). `None` for direct
    /// `export fn ...` declarations.
    pub from_interface_fq: Option<String>,
    /// For an `export use` re-export: the origin module and the origin
    /// function's own name (which differs from `name` when the re-export is
    /// aliased). The codegen adapter calls the origin `pub fn` instead of
    /// expecting an `export fn name` in the entry module. `None` for a direct
    /// `export fn` in the entry module.
    pub reexport_origin: Option<(ModuleSource, String)>,
}

impl WorldExportInfo {
    /// Build a `WorldExportInfo` from a function-form AST export. Interface
    /// exports are not handled here; they are expanded at registration time
    /// using interface signatures provided to [`WorldRegistry::register`].
    fn from_function_ast(export: &WorldExportFn) -> Self {
        let params = export
            .params
            .iter()
            .map(|p| (p.name.clone(), p.ty.clone()))
            .collect();

        Self {
            name: export.name.clone(),
            is_async: export.is_async,
            params,
            return_type: export.return_type.clone(),
            from_interface_fq: None,
            reexport_origin: None,
        }
    }
}

/// Resolved view of an interface's exported methods, supplied by the caller
/// when registering a world. Contains everything `WorldRegistry` needs to
/// expand `export Foo;` into per-method `WorldExportInfo` entries.
#[derive(Debug, Clone)]
pub struct InterfaceExportLookup {
    pub cm_interface_fq: String,
    pub methods: Vec<InterfaceExportMethod>,
}

#[derive(Debug, Clone)]
pub struct InterfaceExportMethod {
    pub name: String,
    pub is_async: bool,
    pub params: Vec<(String, Type)>,
    pub return_type: Option<Type>,
}

/// Information about a world's imported interface
/// (a single `import Foo;` line in a Wado world declaration).
///
/// World imports are bare interface references (WIT-faithful). The
/// `interface_name` is the locally-bound name; resolving it to a CM interface
/// FQ goes through the referenced `pub interface Foo` declaration's
/// `#[cm("...")]` attribute and is captured here as `cm_interface_fq` when
/// known.
#[derive(Debug, Clone)]
pub struct WorldImportInfo {
    /// Imported interface name (e.g., `"Stdout"`).
    pub interface_name: String,
    /// CM FQ name resolved from the referenced interface declaration, when
    /// known. `None` while the interface has not been registered.
    pub cm_interface_fq: Option<String>,
}

impl WorldImportInfo {
    /// Create from a parsed [`WorldImport`].
    pub fn from_ast(import: &WorldImport) -> Self {
        Self {
            interface_name: import.interface_name.clone(),
            cm_interface_fq: None,
        }
    }
}

/// Information about a world definition
#[derive(Debug, Clone)]
pub struct WorldInfo {
    /// Fully-qualified world name (e.g., "wasi:cli/command")
    pub fq_name: String,
    /// Exported functions
    pub exports: Vec<WorldExportInfo>,
    /// Imported interfaces (one entry per `import Interface { ... }` block).
    pub imports: Vec<WorldImportInfo>,
}

impl WorldInfo {
    /// True when this world imports the interface whose CM FQ is `fq`
    /// (`wasi:random/random@0.3.0`).
    pub fn imports_cm_interface(&self, fq: &str) -> bool {
        self.imports
            .iter()
            .any(|i| i.cm_interface_fq.as_deref() == Some(fq))
    }
}

/// The package segment of a CM-style fully-qualified name
/// (`"wasi:http/types"` → `"http"`), or `""` without a `scheme:package/...`
/// shape.
pub fn fq_name_package(fq_name: &str) -> &str {
    let Some((_, rest)) = fq_name.split_once(':') else {
        return "";
    };
    rest.split_once('/').map_or("", |(pkg, _)| pkg)
}

/// Registry of world definitions for code generation
///
/// Collects world definitions from wasi/*.wado and provides:
/// - Export signature lookup for component generation
///
/// Worlds are keyed by fully-qualified name (e.g., "wasi:cli/command").
#[derive(Debug, Clone, Default)]
pub struct WorldRegistry {
    /// `fq_name` -> world info (e.g., "wasi:cli/command" -> `WorldInfo`)
    worlds: IndexMap<String, WorldInfo>,
}

/// Extract the fully-qualified world name (without version) from `#[cm("...")]` attribute.
///
/// For example, `#[cm("wasi:cli/command@0.3.0-rc-2026-01-06")]` returns `"wasi:cli/command"`.
fn fq_name_from_attrs(attrs: &[Attribute]) -> Option<String> {
    cm_import_of(attrs).map(CmImport::bare_path)
}

/// The key [`WorldRegistry`] files `world` under: its `#[cm("…")]` name, or
/// failing that its own.
pub fn world_key(world: &WorldDecl) -> String {
    fq_name_from_attrs(&world.attrs).unwrap_or_else(|| world.name.clone())
}

/// What `X` in `export(X::name)` names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExportHead {
    /// A world, by its [`world_key`]: the function provides that world's
    /// export where that world is the selected one.
    World(String),
    /// An interface: the component exports it beside whichever world is
    /// selected, under its CM name (`core:worker/respond@0.1.0`). One without
    /// a `#[cm]` cannot be exported.
    Interface {
        name: String,
        cm_name: Option<String>,
    },
}

/// A function `export(X::name)` names as the export `name` of `head`.
#[derive(Debug, Clone)]
pub struct ExportMapping {
    pub head: ExportHead,
    /// The export it provides.
    pub export_name: String,
    /// The Wado function providing it.
    pub function: DefId,
    /// That function's name, for diagnostics.
    pub function_name: String,
}

/// An export a function provides.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Provided<'a> {
    /// The selected world's export of this name.
    World(&'a str),
    /// The function `name` of the interface `fq`, exported on its own.
    Interface { fq: &'a str, name: &'a str },
}

/// An export of the component.
#[derive(Debug, Clone, Copy)]
pub enum ComponentExport<'a> {
    /// One the selected world declares.
    World(&'a WorldExportInfo),
    /// A function of an interface `export(…)` maps a function onto on its own.
    Interface(&'a WorldExportInfo),
}

impl<'a> ComponentExport<'a> {
    #[must_use]
    pub fn info(self) -> &'a WorldExportInfo {
        match self {
            Self::World(info) | Self::Interface(info) => info,
        }
    }

    /// What tells it apart from the component's other exports, and names its
    /// binding: a world's own `respond` and `core:worker/respond`'s are two.
    #[must_use]
    pub fn key(self) -> String {
        match self {
            Self::World(info) => info.name.clone(),
            Self::Interface(info) => cm_function_path(self.interface_fq(), &info.name),
        }
    }

    /// Whether the selected world declares it.
    #[must_use]
    pub fn is_world(self) -> bool {
        matches!(self, Self::World(_))
    }

    /// Whether it is `provided`.
    #[must_use]
    pub fn is(self, provided: Provided<'_>) -> bool {
        match (self, provided) {
            (Self::World(info), Provided::World(name)) => info.name == name,
            (Self::Interface(info), Provided::Interface { fq, name }) => {
                self.interface_fq() == fq && info.name == name
            }
            (Self::World(_), Provided::Interface { .. })
            | (Self::Interface(_), Provided::World(_)) => false,
        }
    }

    fn interface_fq(self) -> &'a str {
        self.info()
            .from_interface_fq
            .as_deref()
            .expect("an interface's export names the interface")
    }
}

/// Every `export(World::name)` in the entry module.
#[derive(Debug, Clone, Default)]
pub struct ExportMappings(Vec<ExportMapping>);

impl ExportMappings {
    /// Wrap the mappings the entry module declares.
    #[must_use]
    pub fn new(mappings: Vec<ExportMapping>) -> Self {
        Self(mappings)
    }

    /// Each mapping, in declaration order.
    pub fn iter(&self) -> std::slice::Iter<'_, ExportMapping> {
        self.0.iter()
    }

    /// The exports `func` provides where `world` is the selected one: those
    /// `export(…)` maps it to, of `world` or of an interface, and otherwise
    /// the export of its own name when it is an `export fn`.
    pub fn provided<'a>(
        &'a self,
        world: &'a str,
        func: &'a TirFunction,
    ) -> impl Iterator<Item = Provided<'a>> {
        let mut mapped = self
            .0
            .iter()
            .filter(|m| func.is_export && func.def_id == Some(m.function))
            .peekable();
        let unmapped = (func.is_export && mapped.peek().is_none())
            .then_some(Provided::World(func.name.as_str()));
        let mapped = mapped.filter_map(move |m| match &m.head {
            ExportHead::World(w) => (w == world).then_some(Provided::World(&m.export_name)),
            ExportHead::Interface {
                cm_name: Some(fq), ..
            } => Some(Provided::Interface {
                fq,
                name: &m.export_name,
            }),
            ExportHead::Interface { cm_name: None, .. } => None,
        });
        unmapped.into_iter().chain(mapped)
    }

    /// The exports of each interface mapped on its own, which a component
    /// carries beside its world's. An interface `registry` does not hold
    /// contributes none; `export(…)`'s validation reports it.
    pub fn interface_exports(&self, registry: &CmInterfaceRegistry) -> Vec<WorldExportInfo> {
        self.interfaces()
            .filter_map(|fq| registry.export_lookup(fq))
            .flat_map(|lookup| {
                let fq = lookup.cm_interface_fq;
                lookup
                    .methods
                    .into_iter()
                    .map(move |method| WorldExportInfo {
                        name: method.name,
                        is_async: method.is_async,
                        params: method.params,
                        return_type: method.return_type,
                        from_interface_fq: Some(fq.clone()),
                        reexport_origin: None,
                    })
            })
            .collect()
    }

    /// The CM names of the interfaces mapped on their own, each once, in
    /// declaration order.
    fn interfaces(&self) -> impl Iterator<Item = &str> {
        let mut seen = IndexSet::default();
        self.0.iter().filter_map(move |m| match &m.head {
            ExportHead::Interface {
                cm_name: Some(fq), ..
            } if seen.insert(fq.as_str()) => Some(fq.as_str()),
            ExportHead::Interface { .. } | ExportHead::World(_) => None,
        })
    }
}

impl<'a> IntoIterator for &'a ExportMappings {
    type Item = &'a ExportMapping;
    type IntoIter = std::slice::Iter<'a, ExportMapping>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl WorldRegistry {
    /// Create a new empty registry
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a world from a parsed declaration, keyed by its `#[cm("…")]`
    /// fully-qualified name, or failing that its `PascalCase` name. An
    /// `import Foo;` that `lookup_interface_import` leaves unresolved keeps its
    /// entry, with no CM FQ.
    pub fn register(
        &mut self,
        world: &WorldDecl,
        lookup_interface_export: impl Fn(&str) -> Option<InterfaceExportLookup>,
        lookup_interface_import: impl Fn(&str) -> Option<String>,
    ) {
        let fq_name = world_key(world);

        assert!(
            !self.worlds.contains_key(&fq_name),
            "WorldRegistry: duplicate world `{fq_name}` (also declared as `{}`). \
             Each world must be declared exactly once across the stdlib.",
            world.name,
        );

        let mut exports: Vec<WorldExportInfo> = Vec::new();
        for export in &world.exports {
            match export {
                WorldExport::Function(func) => {
                    exports.push(WorldExportInfo::from_function_ast(func));
                }
                WorldExport::Interface(iface) => {
                    // The two-pass stdlib bootstrap registers every `pub
                    // interface Foo` before any world reaches here.
                    let Some(lookup) = lookup_interface_export(&iface.interface_name) else {
                        panic!(
                            "WorldRegistry: interface export `{}` in world `{fq_name}` \
                             references an unknown interface. \
                             Check for a missing `pub interface {}` or `#[cm(\"...\")]`.",
                            iface.interface_name, iface.interface_name,
                        );
                    };
                    for method in lookup.methods {
                        exports.push(WorldExportInfo {
                            name: method.name,
                            is_async: method.is_async,
                            params: method.params,
                            return_type: method.return_type,
                            from_interface_fq: Some(lookup.cm_interface_fq.clone()),
                            reexport_origin: None,
                        });
                    }
                }
            }
        }

        let imports: Vec<WorldImportInfo> = world
            .imports
            .iter()
            .map(|imp| WorldImportInfo {
                interface_name: imp.interface_name.clone(),
                cm_interface_fq: lookup_interface_import(&imp.interface_name),
            })
            .collect();

        let info = WorldInfo {
            fq_name: fq_name.clone(),
            exports,
            imports,
        };

        self.worlds.insert(fq_name, info);
    }

    /// Get world info by fully-qualified name (e.g., "wasi:cli/command")
    pub fn get(&self, fq_name: &str) -> Option<&WorldInfo> {
        self.worlds.get(fq_name)
    }

    /// Get an export from a specific world
    pub fn get_export(&self, fq_name: &str, export_name: &str) -> Option<&WorldExportInfo> {
        self.worlds
            .get(fq_name)
            .and_then(|w| w.exports.iter().find(|e| e.name == export_name))
    }

    /// Every export name across all registered worlds. A user function whose
    /// name matches one is a potential world entry point — liveness seeds it so
    /// a misdeclared entry (e.g. `fn run()` without `export`) survives the
    /// prune after reify and reaches the world-conformance check.
    pub fn all_export_names(&self) -> impl Iterator<Item = &str> {
        self.worlds
            .values()
            .flat_map(|w| w.exports.iter().map(|e| e.name.as_str()))
    }

    /// Check if a world is registered
    pub fn has_world(&self, fq_name: &str) -> bool {
        self.worlds.contains_key(fq_name)
    }

    /// `world`, when it is the kiln generator world. The single predicate
    /// behind kiln-generator detection, so the frontend, `cm_binding`, and
    /// codegen all agree on what counts as a generator world.
    pub fn generator_world(&self, world: &str) -> Option<&WorldInfo> {
        self.get(world).filter(|_| world == GENERATOR_WORLD_FQ)
    }

    pub fn is_generator_world(&self, world: &str) -> bool {
        self.generator_world(world).is_some()
    }

    /// Get the number of registered worlds
    pub fn len(&self) -> usize {
        self.worlds.len()
    }

    /// Check if the registry is empty
    pub fn is_empty(&self) -> bool {
        self.worlds.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::{
        self, AstId, Attribute, CmBoundary, CmImport, GenericType, NamedType, Visibility,
        WorldExportFn,
    };
    use crate::attribute::CM;
    use crate::component_model::CmInterfaceRegistry;
    use crate::name::UNIT_TYPE_NAME;
    use crate::token::Span;

    fn make_span() -> Span {
        Span::new(0, 0, 1, 1)
    }

    #[test]
    fn test_register_and_get() {
        let mut registry = WorldRegistry::new();

        let world = WorldDecl {
            id: AstId::fresh(),
            name: "Command".to_string(),
            name_span: Span::default(),
            visibility: Visibility::Private,
            attrs: vec![Attribute {
                name: CM.to_string(),
                args: vec![ast::AttrArg::Str(ast::StrLit::new(
                    "wasi:cli/command@0.3.0",
                ))],
                cm_boundary: Some(CmBoundary::Import(
                    CmImport::parse("wasi:cli/command@0.3.0").unwrap(),
                )),
                span: make_span(),
            }],
            imports: vec![],
            exports: vec![WorldExport::Function(WorldExportFn {
                name: "run".to_string(),
                is_async: true,
                params: vec![],
                params_span: make_span(),
                return_type: Some(result_return(UNIT_TYPE_NAME, UNIT_TYPE_NAME)),
                span: make_span(),
            })],
            span: make_span(),
        };

        registry.register(&world, |_| None, |_| None);

        assert!(registry.has_world("wasi:cli/command"));
        assert!(!registry.has_world("Command"));
        assert!(!registry.has_world("Unknown"));

        let info = registry.get("wasi:cli/command").unwrap();
        assert_eq!(info.fq_name, "wasi:cli/command");
        assert_eq!(info.exports.len(), 1);

        let run_export = registry.get_export("wasi:cli/command", "run").unwrap();
        assert_eq!(run_export.name, "run");
        assert!(run_export.is_async);
        assert!(run_export.params.is_empty());
        assert!(run_export.return_type.is_some());
        assert!(run_export.from_interface_fq.is_none());
    }

    #[test]
    fn test_parse_cli_wado() {
        // Use the full stdlib bootstrap so that the `Run` interface is known
        // when registering the `wasi:cli/command` world. Without it,
        // `export Run;` would expand to zero methods (lookup callback returns
        // `None`).
        let (_registry, world_registry) = CmInterfaceRegistry::build_from_stdlib();

        assert!(
            world_registry.has_world("wasi:cli/command"),
            "wasi:cli/command world not found"
        );

        // `export Run;` expands to the `run` method.
        let run_export = world_registry
            .get_export("wasi:cli/command", "run")
            .expect("run export not found");
        assert!(run_export.is_async, "run should be async");
        assert!(run_export.params.is_empty(), "run should have no params");
        assert_eq!(
            run_export.from_interface_fq.as_deref(),
            Some("wasi:cli/run@0.3.0"),
            "run should be tagged with its parent interface FQ"
        );
    }

    #[test]
    fn test_kiln_generator_world_registered() {
        let (_registry, world_registry) = CmInterfaceRegistry::build_from_stdlib();
        assert!(
            world_registry.has_world("core:kiln/generator"),
            "core:kiln/generator world should be registered"
        );
        // The static world is an import-only template: each generator
        // synthesizes its own world with a typed `generate` (its `options`
        // shape is per-generator), so the static world carries no `generate`
        // export. It exists to hold the shared imports and anchor the
        // `core:kiln/generator` identity that detection keys on.
        let world = world_registry
            .get("core:kiln/generator")
            .expect("world registered");
        assert!(world_registry.is_generator_world("core:kiln/generator"));
        assert!(!world_registry.is_generator_world("wasi:cli/command"));
        assert!(
            world.exports.is_empty(),
            "the static generator world declares no exports"
        );
    }

    /// Build a `Result<Ok, Err>` return type from two named-type names.
    fn result_return(ok: &str, err: &str) -> Type {
        Type::Generic(GenericType {
            id: AstId::fresh(),
            name: "Result".to_string(),
            args: vec![
                Type::Named(NamedType::new(AstId::fresh(), ok.to_string(), make_span())),
                Type::Named(NamedType::new(AstId::fresh(), err.to_string(), make_span())),
            ],
            span: make_span(),
        })
    }

    #[test]
    fn a_fq_name_package_is_the_segment_between_scheme_and_slash() {
        assert_eq!(fq_name_package("wasi:http/types@0.3.0"), "http");
        assert_eq!(fq_name_package("core:kiln/generator"), "kiln");
        assert_eq!(fq_name_package("test"), "");
        assert_eq!(fq_name_package("orphan/x"), "");
    }

    #[test]
    fn test_imports_populated_from_stdlib() {
        let (_registry, world_registry) = CmInterfaceRegistry::build_from_stdlib();
        let imports = |world: &str| -> Vec<String> {
            world_registry
                .get(world)
                .expect("world registered")
                .imports
                .iter()
                .map(|i| i.interface_name.clone())
                .collect()
        };
        assert_eq!(
            imports("core:kiln/generator"),
            ["Insecure", "InsecureSeed", "Stdout", "Stderr"]
        );
        assert!(imports("wasi:cli/command").contains(&"Stdout".to_string()));
    }
}
