//! WIT text emission from [`Semantics`] — the producer side of WIT
//! interoperability (WEP 2026-05-02), rendering the frontend's interfaces,
//! exports, world and type table through [`wit_encoder`]. `wado wit` prints it;
//! `wado compile` embeds it via [`crate::wit_bundle`]. Reads a [`WitEmitInput`]
//! view, so it never touches monomorphize, lower or codegen.

use std::collections::{BTreeMap, BTreeSet};

use wit_encoder::{
    Field, Flag, Interface, Package, PackageName, Params, ResourceFunc, StandaloneFunc, Type,
    TypeDef, VariantCase, World, WorldItem,
};

use std::sync::Arc;

use crate::ast;
use crate::ast::{NamedType, Type as AstType};
use crate::compiler_item::CompilerItem;
use crate::component_model::{
    CmFunctionInfo, CmInterfaceInfo, CmInterfaceRegistry, ResKind, one_per_cm_name,
    parse_resource_func,
};
use crate::defs::DefId;
use crate::hashmap::IndexMap;
use crate::module_source::ModuleSource;
use crate::name::to_cm_name;
use crate::primitive::PrimitiveType;
use crate::semantics::Semantics;
use crate::synthesis::worker_entries::starts_workers;
use crate::tir::{
    ResolvedType, StructDef, TirEnum, TirFlags, TirModule, TirNewtype, TirStruct, TirVariantDecl,
    TypeId,
};
use crate::type_table::TypeTable;
use crate::unparse::unparse_type_into;
use crate::world_registry::{
    DEFAULT_WORLD, ExportMappings, WORKER_RESPOND_FQ, WorldRegistry, WorldSurface,
};

/// How much of the referenced interface graph to inline into the WIT document.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WitScope {
    /// Inline every referenced interface, including stdlib WASI/CM, producing
    /// a self-describing document.
    #[default]
    Full,
    /// Inline only user-authored interfaces; stdlib references stay as bare
    /// imports resolved against an external registry.
    Local,
}

/// Options threaded from the CLI into the emitter. These are project-level
/// configuration, not frontend-derived facts, so they live here rather than on
/// [`Semantics`].
#[derive(Debug, Clone, Default)]
pub struct WitEmitOptions {
    /// Inlining scope for referenced interfaces.
    pub scope: WitScope,
}

/// The emitted name of a library's world — the component's anonymous root.
pub const LIB_WORLD_NAME: &str = "root";

/// The compiler-owned facts that fix a target's emitted world name and default
/// interface. Set on [`Semantics`] by the CLI (see
/// [`Semantics::set_wit_contract`](crate::semantics::Semantics::set_wit_contract))
/// so `wado wit` and the `wado compile` embed path derive them identically and
/// cannot drift.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WitContract {
    /// World whose local name is emitted, and the registry key for its exports.
    pub world_fq: String,
    /// Name of the default interface grouping bare exports.
    pub default_interface: String,
    /// Whether the target is a library, whose exports always sit in the default
    /// interface: a consumer imports that interface by bare name.
    pub library: bool,
}

/// Single source of truth for a target's emitted world name + default interface.
///
/// Library (`lib_world = Some("ns:name/name@ver")`): the world is the anonymous
/// root — `world_fq = "ns:name/root@ver"`, `default_interface` = the name
/// segment. Non-lib: `world_fq = target_world` (default `wasi:cli/command`),
/// `default_interface` = `default_interface` (fallback `"root"`).
#[must_use]
pub fn wit_contract(
    target_world: Option<&str>,
    lib_world: Option<&str>,
    default_interface: Option<&str>,
) -> WitContract {
    if let Some(lib_fq) = lib_world
        && let Some(parts) = FqParts::parse(lib_fq)
    {
        let version = if parts.version.is_empty() {
            String::new()
        } else {
            format!("@{}", parts.version)
        };
        return WitContract {
            world_fq: format!(
                "{}:{}/{}{}",
                parts.namespace, parts.package, LIB_WORLD_NAME, version
            ),
            default_interface: parts.interface,
            library: true,
        };
    }
    WitContract {
        world_fq: target_world.unwrap_or(DEFAULT_WORLD).to_string(),
        default_interface: default_interface.unwrap_or("root").to_string(),
        library: false,
    }
}

/// The frontend subset the WIT emitter reads, as borrows. A live [`Semantics`]
/// and a detached [`WitEmitSnapshot`] both feed the emitter through this view,
/// so `wado compile` and `wado wit` derive WIT from the same analysis codegen
/// ran (issue #1654).
#[derive(Clone, Copy)]
pub struct WitEmitInput<'a> {
    /// Whether the analysis ran to completion; emission refuses partial state.
    pub is_complete: bool,
    /// TIR modules whose user exports and type decls seed the WIT surface.
    pub tir_modules: &'a IndexMap<ModuleSource, TirModule>,
    /// Resolve-time type snapshot the emitter maps to WIT types.
    pub types: &'a TypeTable,
    /// CM interface registry for `source_interface` resolution and `full`-scope
    /// inlining. `None` when analysis bailed before building it.
    pub cm_interface_registry: Option<&'a CmInterfaceRegistry>,
    /// World registry, to partition world-conformance exports from user exports.
    pub world_registry: Option<&'a WorldRegistry>,
    /// Emitted world name + default interface. `None` until the CLI sets it.
    pub wit_contract: Option<&'a WitContract>,
    /// Which world export each `export(…)` function provides.
    pub export_mappings: &'a ExportMappings,
    /// The name each type the entry's `export use` adopts is published under.
    pub published_names: &'a IndexMap<DefId, String>,
}

/// A detached, owned copy of the WIT-relevant frontend subset, cloned before
/// `Semantics` is destructured into codegen and carried on
/// [`crate::CompileResult`], so the CLI encodes the `component-type` section or
/// renders `wado wit` text without re-running the frontend (issue #1654).
pub struct WitEmitSnapshot {
    tir_modules: IndexMap<ModuleSource, TirModule>,
    types: TypeTable,
    cm_interface_registry: Arc<CmInterfaceRegistry>,
    world_registry: Arc<WorldRegistry>,
    wit_contract: WitContract,
    export_mappings: ExportMappings,
    published_names: IndexMap<DefId, String>,
}

impl WitEmitSnapshot {
    #[must_use]
    pub fn new(
        tir_modules: IndexMap<ModuleSource, TirModule>,
        types: TypeTable,
        cm_interface_registry: Arc<CmInterfaceRegistry>,
        world_registry: Arc<WorldRegistry>,
        wit_contract: WitContract,
        export_mappings: ExportMappings,
        published_names: IndexMap<DefId, String>,
    ) -> Self {
        Self {
            tir_modules,
            types,
            cm_interface_registry,
            world_registry,
            wit_contract,
            export_mappings,
            published_names,
        }
    }

    /// Replace the CM registry with one a later phase completed.
    pub(crate) fn set_cm_interface_registry(&mut self, registry: Arc<CmInterfaceRegistry>) {
        self.cm_interface_registry = registry;
    }

    /// A borrowed [`WitEmitInput`] view over this snapshot.
    #[must_use]
    pub fn input(&self) -> WitEmitInput<'_> {
        WitEmitInput {
            is_complete: true,
            tir_modules: &self.tir_modules,
            types: &self.types,
            cm_interface_registry: Some(&self.cm_interface_registry),
            world_registry: Some(&self.world_registry),
            wit_contract: Some(&self.wit_contract),
            export_mappings: &self.export_mappings,
            published_names: &self.published_names,
        }
    }
}

impl std::fmt::Debug for WitEmitSnapshot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WitEmitSnapshot")
            .field("wit_contract", &self.wit_contract)
            .finish_non_exhaustive()
    }
}

/// A failure that prevents emitting valid WIT.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WitEmitError {
    /// Analysis did not complete, so the frontend facts are unavailable.
    IncompleteSemantics,
    /// A type appears in an exported signature that has no WIT representation.
    UnrepresentableType {
        /// Human-readable description of the offending type.
        description: String,
    },
    /// Re-parsing the emitted WIT, selecting the world, or encoding the
    /// `component-type` metadata failed while embedding (see
    /// [`crate::wit_bundle`]) — a compiler bug or an invalid world FQ.
    Embed {
        /// Human-readable description of the failure.
        description: String,
    },
}

impl std::fmt::Display for WitEmitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::IncompleteSemantics => {
                write!(f, "cannot emit WIT: semantic analysis did not complete")
            }
            Self::UnrepresentableType { description } => {
                write!(f, "type is not representable in WIT: {description}")
            }
            Self::Embed { description } => {
                write!(f, "cannot embed component-type metadata: {description}")
            }
        }
    }
}

impl std::error::Error for WitEmitError {}

/// Render the WIT text for `sem` under `opts`. `surface` is the part of the
/// world only the backend knows, which `Semantics` cannot answer.
pub fn emit_wit_text(
    sem: &Semantics,
    opts: &WitEmitOptions,
    surface: &WorldSurface,
) -> Result<String, WitEmitError> {
    emit_wit_text_from(sem.wit_emit_input(), opts, surface)
}

/// Like [`emit_wit_text`], but from a detached [`WitEmitInput`] view (issue #1654).
pub fn emit_wit_text_from(
    input: WitEmitInput<'_>,
    opts: &WitEmitOptions,
    surface: &WorldSurface,
) -> Result<String, WitEmitError> {
    if !input.is_complete {
        return Err(WitEmitError::IncompleteSemantics);
    }

    let mut emitter = Emitter::new(input);
    let package = emitter.build_package(surface)?;
    let mut out = package.to_string();

    // `full` scope inlines every referenced CM interface as a nested package,
    // preserving the original package/version structure (the same shape
    // `wasm-tools component wit` emits), so the document is self-describing and
    // re-parses without an external registry.
    if opts.scope == WitScope::Full {
        for nested in emitter.build_nested_packages()? {
            out.push('\n');
            out.push_str(&nested.to_string());
        }
    }
    Ok(out)
}

/// Drives one emission pass over the frontend's TIR modules.
struct Emitter<'a> {
    tir_modules: &'a IndexMap<ModuleSource, TirModule>,
    cm_interface_registry: Option<&'a CmInterfaceRegistry>,
    world_registry: Option<&'a WorldRegistry>,
    wit_contract: Option<&'a WitContract>,
    export_mappings: &'a ExportMappings,
    types: &'a TypeTable,
    /// User-authored type declarations keyed by source name, gathered across
    /// every loaded user module so referenced types can be looked up by name.
    decls: TypeDecls<'a>,
    /// CM interface FQs referenced by the world (imports + exports), to inline
    /// under `full` scope. Populated by `build_package`.
    referenced_interfaces: BTreeSet<String>,
    /// Named user types referenced by emitted signatures, awaiting a `TypeDef`,
    /// in source-name order so the output is stable.
    pending: BTreeSet<(String, DefId)>,
    /// Declarations already emitted as a `TypeDef`.
    emitted: BTreeSet<DefId>,
    published_names: &'a IndexMap<DefId, String>,
    /// A library's own package, whose interfaces the document declares at its
    /// top level, as the component names them.
    own_package: Option<FqParts>,
}

/// One exported function gathered from the frontend, before WIT rendering.
struct ExportedFn {
    name: String,
    params: Vec<(String, TypeId)>,
    /// The CM result type, which for an `async` export is what `task return`
    /// delivers.
    return_type: TypeId,
    is_async: bool,
}

/// Declaration-indexed view of the user-authored type declarations.
#[derive(Default)]
struct TypeDecls<'a> {
    structs: IndexMap<DefId, &'a TirStruct>,
    enums: IndexMap<DefId, &'a TirEnum>,
    variants: IndexMap<DefId, &'a TirVariantDecl>,
    flags: IndexMap<DefId, &'a TirFlags>,
    newtypes: IndexMap<DefId, &'a TirNewtype>,
}

impl<'a> Emitter<'a> {
    fn new(input: WitEmitInput<'a>) -> Self {
        let mut decls = TypeDecls::default();
        for module in input.tir_modules.values() {
            for s in &module.structs {
                if let Some(def) = s.def.decl() {
                    decls.structs.insert(def, s);
                }
            }
            for e in &module.enums {
                decls.enums.insert(e.def, e);
            }
            for v in &module.variants {
                decls.variants.insert(v.def, v);
            }
            for fl in &module.flags {
                decls.flags.insert(fl.def, fl);
            }
            // A generic declaration names no single type and has no WIT form —
            // WIT takes no type parameters.
            for nt in module.newtypes.iter().filter(|nt| nt.type_id.is_some()) {
                decls.newtypes.insert(nt.def, nt);
            }
        }
        Self {
            tir_modules: input.tir_modules,
            cm_interface_registry: input.cm_interface_registry,
            world_registry: input.world_registry,
            wit_contract: input.wit_contract,
            export_mappings: input.export_mappings,
            types: input.types,
            decls,
            referenced_interfaces: BTreeSet::new(),
            pending: BTreeSet::new(),
            emitted: BTreeSet::new(),
            published_names: input.published_names,
            own_package: input
                .wit_contract
                .filter(|contract| contract.library)
                .and_then(|contract| FqParts::parse(&contract.world_fq)),
        }
    }

    fn build_package(&mut self, surface: &WorldSurface) -> Result<Package, WitEmitError> {
        let contract = self
            .wit_contract
            .ok_or(WitEmitError::IncompleteSemantics)?
            .clone();
        let exports = self.collect_exported_functions(&contract.world_fq);
        let world_info = self
            .world_registry
            .and_then(|registry| registry.get(&contract.world_fq));

        // World imports: the faithful set the compiled component imports,
        // computed post-DCE at the WIR layer and injected by the caller (WEP
        // `wep-2026-05-02-wit-interoperability.md` §"Faithful imports"). This
        // includes implicit runtime imports (e.g. `wasi:cli/stderr` for assert)
        // and excludes type-alias-only interfaces — neither visible from the
        // effect rows alone.
        let import_fqs: BTreeSet<String> = surface.imports.iter().cloned().collect();

        // Partition exports into world-conformance entry points (`run` /
        // `handle`, which map to a standard export interface like
        // `wasi:cli/run`) and ordinary user exports.
        let mut export_fqs: BTreeSet<String> = BTreeSet::new();
        let mut user_funcs: Vec<StandaloneFunc> = Vec::new();
        for export in &exports {
            if let Some(fq) = world_info.and_then(|info| {
                info.exports
                    .iter()
                    .find(|e| e.name == export.name)
                    .and_then(|e| e.from_interface_fq.clone())
            }) {
                export_fqs.insert(fq);
                continue;
            }
            user_funcs.push(self.render_function(export)?);
        }
        if starts_workers(self.tir_modules) {
            export_fqs.insert(WORKER_RESPOND_FQ.to_string());
        }

        // `full`-scope nested-package bodies need the full type closure over the
        // imports and exports — a superset of the world import list, because a
        // `use duration` reference pulls in `wasi:clocks/types` even though the
        // component does not import that type-alias-only interface.
        let mut referenced: BTreeSet<String> = self.transitive_import_closure(import_fqs.clone());
        referenced.extend(self.transitive_import_closure(export_fqs.clone()));
        self.referenced_interfaces = referenced;

        // Expand the transitive closure of referenced user types into TypeDefs.
        let type_defs = self.drain_pending_type_defs()?;

        let mut package = Package::new(match &self.own_package {
            Some(own) => own.package_name()?,
            None => PackageName::new("root", "component", None),
        });
        let mut world = World::new(to_cm_name(&world_local_name(&contract.world_fq)));

        for fq in &import_fqs {
            world.named_interface_import(self.name_in_document(fq));
        }
        for fq in &export_fqs {
            world.named_interface_export(self.name_in_document(fq));
        }

        let default_interface = to_cm_name(&contract.default_interface);
        if user_funcs.is_empty() {
            // No ordinary user exports beyond world conformance.
        } else if type_defs.is_empty() && !contract.library {
            // A program's functions naming no user type: direct world exports.
            for func in user_funcs {
                world.item(WorldItem::function_export(func));
            }
        } else {
            // Group user exports and their types into the default interface.
            let mut iface = Interface::new(default_interface.clone());
            for ty in type_defs {
                iface.type_def(ty);
            }
            for func in user_funcs {
                iface.function(func);
            }
            package.interface(iface);
            world.named_interface_export(default_interface.clone());
        }
        // The library's other interfaces, such as an effect it leaves
        // unhandled, are this package's too.
        if let (Some(own), Some(registry)) = (&self.own_package, self.cm_interface_registry) {
            let infos: Vec<CmInterfaceInfo> = registry.interfaces().collect();
            for fq in &self.referenced_interfaces {
                if let Some(parts) = FqParts::parse(fq)
                    && own.same_package(&parts)
                    && parts.interface != default_interface
                {
                    package.interface(self.reconstruct_interface(fq, &infos, registry)?);
                }
            }
        }

        package.world(world);
        Ok(package)
    }

    /// How the document names the interface `fq`: by its bare name in the
    /// library's own package, else by the whole FQ.
    fn name_in_document(&self, fq: &str) -> String {
        match (&self.own_package, FqParts::parse(fq)) {
            (Some(own), Some(parts)) if own.same_package(&parts) => parts.interface,
            _ => fq.to_string(),
        }
    }

    /// Render one exported function to a WIT `StandaloneFunc`, seeding `pending`
    /// with any user types it references.
    fn render_function(&mut self, export: &ExportedFn) -> Result<StandaloneFunc, WitEmitError> {
        let mut func = StandaloneFunc::new(to_cm_name(&export.name), export.is_async);
        let mut wit_params = Params::empty();
        for (pname, pty) in &export.params {
            wit_params.push(to_cm_name(pname), self.map_type(*pty)?);
        }
        func.set_params(wit_params);
        func.set_result(self.map_return(export.return_type)?);
        Ok(func)
    }

    /// Exported functions across every loaded user module, in module-then-decl
    /// order, each under the name it provides in `world`.
    fn collect_exported_functions(&self, world: &str) -> Vec<ExportedFn> {
        let mut out = Vec::new();
        for module in self.tir_modules.values() {
            // Only user-authored modules contribute to the WIT contract; the
            // bundled allocator / runtime modules also carry `export fn`
            // (canonical-ABI realloc), but those are not part of the contract.
            let source = &module.module_source;
            if !(source.is_entry_point() || source.is_local()) {
                continue;
            }
            for func_rc in &module.functions {
                let func = func_rc.borrow();
                let Some(name) = self.export_mappings.provided_export(world, &func) else {
                    continue;
                };
                let params = func
                    .params
                    .iter()
                    .map(|p| (p.name.clone(), p.type_id))
                    .collect();
                // `async` exports erase `return_type` to unit; the real CM
                // result travels via `task_return_type`.
                let return_type = if func.is_async {
                    func.task_return_type.unwrap_or(func.return_type)
                } else {
                    func.return_type
                };
                out.push(ExportedFn {
                    name: name.to_string(),
                    params,
                    return_type,
                    is_async: func.is_async,
                });
            }
        }
        out
    }

    /// Expand a set of directly-used CM interface FQs to the full set the
    /// component imports, following each interface's function and type
    /// signatures to the interfaces they reference.
    fn transitive_import_closure(&self, roots: BTreeSet<String>) -> BTreeSet<String> {
        let Some(registry) = self.cm_interface_registry else {
            return roots;
        };
        let infos: Vec<CmInterfaceInfo> = registry.interfaces().collect();

        let mut visited: BTreeSet<String> = BTreeSet::new();
        let mut work: Vec<String> = roots.into_iter().collect();
        while let Some(fq) = work.pop() {
            if !visited.insert(fq.clone()) {
                continue;
            }
            // Interfaces referenced by this interface's function signatures.
            for info in infos.iter().filter(|i| i.path == fq) {
                for func in component_imports(registry, info.functions) {
                    for (_, _, ty) in &func.params {
                        collect_named_type_sources(ty, registry, &mut work);
                    }
                    if let Some(ret) = &func.return_type {
                        collect_named_type_sources(ret, registry, &mut work);
                    }
                }
            }
            // Interfaces referenced by the types this interface defines.
            for (_, _, fields) in registry.structs_for_interface(&fq) {
                for (_, ty) in fields {
                    collect_named_type_sources(ty, registry, &mut work);
                }
            }
            for (_, _, cases) in registry.variants_for_interface(&fq) {
                for case in cases {
                    if let Some(payload) = &case.payload {
                        collect_named_type_sources(payload, registry, &mut work);
                    }
                }
            }
        }
        visited
    }

    /// Build one nested `package` per referenced CM package, each holding the
    /// full reconstructed definitions of the referenced interfaces in it. A
    /// library's own package is the document's, not a nested one.
    fn build_nested_packages(&self) -> Result<Vec<wit_encoder::NestedPackage>, WitEmitError> {
        let Some(registry) = self.cm_interface_registry else {
            return Ok(Vec::new());
        };
        let infos: Vec<CmInterfaceInfo> = registry.interfaces().collect();

        // Group the referenced interface FQs by their owning package.
        let mut by_package: BTreeMap<(String, String, String), Vec<String>> = BTreeMap::new();
        for fq in &self.referenced_interfaces {
            let Some(parts) = FqParts::parse(fq) else {
                continue;
            };
            if self
                .own_package
                .as_ref()
                .is_some_and(|own| own.same_package(&parts))
            {
                continue;
            }
            by_package
                .entry((parts.namespace, parts.package, parts.version))
                .or_default()
                .push(fq.clone());
        }

        let mut packages = Vec::new();
        for ((namespace, package, version), fqs) in by_package {
            let name = FqParts {
                namespace,
                package,
                interface: String::new(),
                version,
            }
            .package_name()?;
            let mut nested = wit_encoder::NestedPackage::new(name);
            for fq in fqs {
                nested.interface(self.reconstruct_interface(&fq, &infos, registry)?);
            }
            packages.push(nested);
        }
        Ok(packages)
    }

    /// Reconstruct one WIT `interface` from the CM registry: its functions, the
    /// types it defines, and `use` statements for types it borrows from other
    /// interfaces.
    fn reconstruct_interface(
        &self,
        fq: &str,
        infos: &[CmInterfaceInfo],
        registry: &CmInterfaceRegistry,
    ) -> Result<Interface, WitEmitError> {
        let local_name = FqParts::parse(fq)
            .map(|p| p.interface)
            .unwrap_or_else(|| fq.to_string());
        let mut iface = Interface::new(local_name);
        let mut uses: Vec<(String, String)> = Vec::new();

        // Types the interface defines.
        for (_, cm_name, fields) in registry.structs_for_interface(fq) {
            let mut wit_fields = Vec::new();
            for (field_name, field_ty) in fields {
                wit_fields.push(Field::new(
                    field_name.clone(),
                    self.map_ast_type(field_ty, fq, &mut uses)?,
                ));
            }
            iface.type_def(TypeDef::record(cm_name.to_string(), wit_fields));
        }
        for (_, cm_name, cases) in registry.variants_for_interface(fq) {
            let mut wit_cases = Vec::new();
            for case in cases {
                match &case.payload {
                    Some(payload) => wit_cases.push(VariantCase::value(
                        case.cm_name.clone(),
                        self.map_ast_type(payload, fq, &mut uses)?,
                    )),
                    None => wit_cases.push(VariantCase::empty(case.cm_name.clone())),
                }
            }
            iface.type_def(TypeDef::variant(cm_name.to_string(), wit_cases));
        }
        for (_, cm_name, variants) in registry.enums_for_interface(fq) {
            iface.type_def(TypeDef::enum_(
                cm_name.to_string(),
                variants.iter().map(String::clone),
            ));
        }
        for (_, cm_name, members) in registry.flags_for_interface(fq) {
            iface.type_def(TypeDef::flags(
                cm_name.to_string(),
                members.iter().map(|m| Flag::new(m.clone())),
            ));
        }
        for (wado_name, base) in registry.newtypes_for_interface(fq) {
            iface.type_def(TypeDef::type_(
                to_cm_name(wado_name),
                self.map_ast_type(base, fq, &mut uses)?,
            ));
        }

        // Functions: resource methods/statics/constructors nest under their
        // resource; everything else is a free interface function.
        let mut resource_funcs: BTreeMap<String, Vec<ResourceFunc>> = BTreeMap::new();
        let mut free_funcs: Vec<StandaloneFunc> = Vec::new();
        for info in infos.iter().filter(|i| i.path == fq) {
            for func in one_per_cm_name(component_imports(registry, info.functions)) {
                if let Some((kind, resource, member)) = parse_resource_func(&func.wasi_func_name) {
                    let rf = self.build_resource_func(func, kind, member, fq, &mut uses)?;
                    resource_funcs
                        .entry(resource.to_string())
                        .or_default()
                        .push(rf);
                } else {
                    let mut wit_func =
                        StandaloneFunc::new(func.wasi_func_name.clone(), func.is_async);
                    let mut params = Params::empty();
                    for (_, cm_name, ty) in &func.params {
                        params.push(cm_name.clone(), self.map_ast_type(ty, fq, &mut uses)?);
                    }
                    wit_func.set_params(params);
                    wit_func.set_result(self.map_cm_result(
                        &func.return_type,
                        func.is_async,
                        fq,
                        &mut uses,
                    )?);
                    free_funcs.push(wit_func);
                }
            }
        }

        // Resources, in declaration order, each with its reconstructed methods.
        let mut resource_order: Vec<String> = Vec::new();
        let mut seen: BTreeSet<String> = BTreeSet::new();
        for (_, cm_name) in registry.resources_for_interface(fq) {
            if seen.insert(cm_name.to_string()) {
                resource_order.push(cm_name.to_string());
            }
        }
        for key in resource_funcs.keys() {
            if seen.insert(key.clone()) {
                resource_order.push(key.clone());
            }
        }
        for resource in resource_order {
            let funcs = resource_funcs.remove(&resource).unwrap_or_default();
            iface.type_def(TypeDef::resource(resource, funcs));
        }

        for func in free_funcs {
            iface.function(func);
        }

        // `use` statements for types borrowed from other interfaces.
        let mut applied: BTreeSet<(String, String)> = BTreeSet::new();
        for (source_fq, item) in uses {
            let target = use_target(fq, &source_fq);
            if applied.insert((target.clone(), item.clone())) {
                iface.use_type(target, item, None);
            }
        }

        Ok(iface)
    }

    /// Reconstruct one resource method/static/constructor as a `ResourceFunc`.
    fn build_resource_func(
        &self,
        func: &CmFunctionInfo,
        kind: ResKind,
        member: &str,
        fq: &str,
        uses: &mut Vec<(String, String)>,
    ) -> Result<ResourceFunc, WitEmitError> {
        let mut rf = match kind {
            ResKind::Constructor => ResourceFunc::constructor(),
            ResKind::Method => ResourceFunc::method(member.to_string(), func.is_async),
            ResKind::Static => ResourceFunc::static_(member.to_string(), func.is_async),
        };
        // Instance methods take the resource handle as an implicit `self`, which
        // WIT omits from the parameter list.
        let skip_self = usize::from(matches!(kind, ResKind::Method));
        let mut params = Params::empty();
        for (_, cm_name, ty) in func.params.iter().skip(skip_self) {
            params.push(cm_name.clone(), self.map_ast_type(ty, fq, uses)?);
        }
        rf.set_params(params);
        if !matches!(kind, ResKind::Constructor) {
            rf.set_result(self.map_cm_result(&func.return_type, func.is_async, fq, uses)?);
        }
        Ok(rf)
    }

    /// Map a CM function's return type to a WIT result, unwrapping the `Future`
    /// wrapper on async functions and collapsing unit to "no result".
    fn map_cm_result(
        &self,
        ret: &Option<ast::Type>,
        is_async: bool,
        fq: &str,
        uses: &mut Vec<(String, String)>,
    ) -> Result<Option<Type>, WitEmitError> {
        let Some(ty) = ret else {
            return Ok(None);
        };
        let inner: Option<&AstType> = if is_async {
            match ty {
                AstType::Generic(g) if g.name == "Future" => g.args.first(),
                other => Some(other),
            }
        } else {
            Some(ty)
        };
        match inner {
            None => Ok(None),
            Some(t) if t.is_unit() => Ok(None),
            Some(t) => Ok(Some(self.map_ast_type(t, fq, uses)?)),
        }
    }

    /// Resolve the WIT name of a CM-defined named type, using the registry's
    /// `cm_name` (which preserves acronym casing, e.g. `DNS-error-payload`) so
    /// references match their definitions. Records a cross-interface `use`.
    fn cm_type_name(
        &self,
        named: &NamedType,
        current_fq: &str,
        uses: &mut Vec<(String, String)>,
    ) -> String {
        let source = self
            .cm_interface_registry
            .and_then(|reg| reg.source_interface(named));
        let cm_name = self
            .cm_interface_registry
            .zip(source.as_deref())
            .and_then(|(reg, src)| reg.cm_type_name(src, &named.name))
            .map(str::to_string)
            .unwrap_or_else(|| to_cm_name(&named.name));
        if let Some(src) = source
            && src != current_fq
        {
            uses.push((src, cm_name.clone()));
        }
        cm_name
    }

    /// Map an AST type from a CM signature to its WIT type, recording any
    /// cross-interface named-type references in `uses` as `(source_fq, item)`.
    /// Structural shapes route through the shared [`assemble`] rule; leaves
    /// render here.
    fn map_ast_type(
        &self,
        ty: &ast::Type,
        current_fq: &str,
        uses: &mut Vec<(String, String)>,
    ) -> Result<Type, WitEmitError> {
        match classify_ast(ty) {
            CmShape::Leaf => self.map_ast_leaf(ty, current_fq, uses),
            shape => assemble(shape, |child| self.map_ast_type(&child, current_fq, uses)),
        }
    }

    /// Render an AST leaf: primitive, named CM type, or `&Resource` borrow.
    fn map_ast_leaf(
        &self,
        ty: &ast::Type,
        current_fq: &str,
        uses: &mut Vec<(String, String)>,
    ) -> Result<Type, WitEmitError> {
        match ty {
            AstType::Named(named) => {
                if let Some(base) = self
                    .cm_interface_registry
                    .and_then(|registry| registry.type_decls().newtype_base(named))
                {
                    return self.map_ast_type(base, current_fq, uses);
                }
                match primitive_by_name(&named.name) {
                    Some(prim) => Ok(prim),
                    None => Ok(Type::named(self.cm_type_name(named, current_fq, uses))),
                }
            }
            // `&Resource` becomes `borrow<resource>`; other references are
            // transparent (already peeled by `classify_ast`).
            AstType::Reference(inner) | AstType::MutReference(inner) => {
                if let AstType::Named(named) = inner.as_ref() {
                    Ok(Type::borrow(self.cm_type_name(named, current_fq, uses)))
                } else {
                    self.map_ast_type(inner, current_fq, uses)
                }
            }
            AstType::Generic(g)
                if g.name == "Borrow"
                    && let [AstType::Named(resource)] = &g.args[..] =>
            {
                Ok(Type::borrow(self.cm_type_name(resource, current_fq, uses)))
            }
            other => {
                let mut written = String::new();
                unparse_type_into(other, &mut written);
                Err(WitEmitError::UnrepresentableType {
                    description: format!("CM signature type `{written}` has no WIT form"),
                })
            }
        }
    }

    fn drain_pending_type_defs(&mut self) -> Result<Vec<TypeDef>, WitEmitError> {
        let mut out = Vec::new();
        while let Some((_, def)) = self.pending.pop_first() {
            if self.emitted.insert(def)
                && let Some(type_def) = self.emit_type_def(def)?
            {
                out.push(type_def);
            }
        }
        Ok(out)
    }

    fn emit_type_def(&mut self, def: DefId) -> Result<Option<TypeDef>, WitEmitError> {
        let cm_name = self.wit_type_name(def);
        if let Some(s) = self.decls.structs.get(&def).copied() {
            let mut fields = Vec::new();
            for field in &s.fields {
                fields.push(Field::new(
                    to_cm_name(&field.name),
                    self.map_type(field.type_id)?,
                ));
            }
            return Ok(Some(TypeDef::record(cm_name, fields)));
        }
        if let Some(e) = self.decls.enums.get(&def).copied() {
            let cases = e.cases.iter().map(|c| to_cm_name(&c.name));
            return Ok(Some(TypeDef::enum_(cm_name, cases)));
        }
        if let Some(v) = self.decls.variants.get(&def).copied() {
            let mut cases = Vec::new();
            for case in &v.cases {
                let payload = self.map_variant_payload(case.payload)?;
                cases.push(match payload {
                    Some(ty) => VariantCase::value(to_cm_name(&case.name), ty),
                    None => VariantCase::empty(to_cm_name(&case.name)),
                });
            }
            return Ok(Some(TypeDef::variant(cm_name, cases)));
        }
        if let Some(fl) = self.decls.flags.get(&def).copied() {
            let members = fl.members.iter().map(|m| Flag::new(to_cm_name(&m.name)));
            return Ok(Some(TypeDef::flags(cm_name, members)));
        }
        if let Some(type_id) = self
            .decls
            .newtypes
            .get(&def)
            .copied()
            .and_then(|nt| nt.type_id)
        {
            // `type_id` is the newtype itself; emit an alias to its base, not
            // a self-referential `type x = x`.
            let base_id = match self.types.get(type_id) {
                ResolvedType::Newtype { base_type, .. } => *base_type,
                _ => type_id,
            };
            let base = self.map_type(base_id)?;
            return Ok(Some(TypeDef::type_(cm_name, base)));
        }
        Err(WitEmitError::UnrepresentableType {
            description: format!(
                "`{}` has no emittable declaration",
                self.types.decl_name(def)
            ),
        })
    }

    /// Map a return-position type: `()` becomes no result.
    fn map_return(&mut self, type_id: TypeId) -> Result<Option<Type>, WitEmitError> {
        if matches!(self.types.get(type_id), ResolvedType::Unit) {
            return Ok(None);
        }
        Ok(Some(self.map_type(type_id)?))
    }

    /// Map a variant case payload: unit payload becomes no payload.
    fn map_variant_payload(&mut self, type_id: TypeId) -> Result<Option<Type>, WitEmitError> {
        if matches!(self.types.get(type_id), ResolvedType::Unit) {
            return Ok(None);
        }
        Ok(Some(self.map_type(type_id)?))
    }

    /// Map a value-position Wado type to its WIT counterpart, recording any
    /// referenced user types for later `TypeDef` emission. Structural shapes
    /// route through the shared [`assemble`] rule; leaves render here.
    fn map_type(&mut self, type_id: TypeId) -> Result<Type, WitEmitError> {
        match self.classify_resolved(type_id) {
            CmShape::Leaf => self.map_resolved_leaf(type_id),
            shape => assemble(shape, |child| self.map_type(child)),
        }
    }

    /// Classify a resolved type into its CM structural shape. `AsyncCall<T>`
    /// is transparent; a `&Resource` is left as a leaf (rendered `borrow<R>`),
    /// while other references are transparent at the value-semantics boundary.
    fn classify_resolved(&self, id: TypeId) -> CmShape<TypeId> {
        match self.types.get(id) {
            ResolvedType::BuiltinArray(inner) => CmShape::List(*inner),
            ResolvedType::Ref(inner) | ResolvedType::MutRef(inner) => {
                if self.is_named_resource(*inner) {
                    CmShape::Leaf
                } else {
                    self.classify_resolved(*inner)
                }
            }
            ResolvedType::Tuple(elems) => CmShape::Tuple(elems.clone()),
            ResolvedType::Resource { .. } if self.is_named_resource(id) => CmShape::Leaf,
            ResolvedType::Struct {
                def: StructDef::Decl(def),
                type_args,
            }
            | ResolvedType::Variant { def, type_args }
            | ResolvedType::Resource { def, type_args } => {
                match (self.types.compiler_type_item(*def), type_args.as_slice()) {
                    (Some(CompilerItem::Option), [arg]) => CmShape::Option(*arg),
                    (Some(CompilerItem::List), [arg]) => CmShape::List(*arg),
                    (Some(CompilerItem::HashMap), [key, value]) => CmShape::Map(*key, *value),
                    (Some(CompilerItem::Result), [ok, err]) => CmShape::Result {
                        ok: self.non_unit(*ok),
                        err: self.non_unit(*err),
                    },
                    (Some(CompilerItem::AsyncCall), [arg]) => self.classify_resolved(*arg),
                    (Some(CompilerItem::Future), args) => CmShape::Future(args.first().copied()),
                    (Some(CompilerItem::Stream), args) => CmShape::Stream(args.first().copied()),
                    _ => CmShape::Leaf,
                }
            }
            _ => CmShape::Leaf,
        }
    }

    /// Render a resolved leaf: primitive, named type, or handle. An owned
    /// resource becomes its bare WIT name (`own<R>`); a borrowed one becomes
    /// `borrow<R>`.
    fn map_resolved_leaf(&mut self, id: TypeId) -> Result<Type, WitEmitError> {
        match self.types.get(id) {
            ResolvedType::Primitive(p) => map_primitive(*p),
            ResolvedType::Struct { .. } if self.types.is_string(id) => Ok(Type::String),
            ResolvedType::Struct { type_args, .. }
                if self.types.is_compiler_item_type(id, CompilerItem::Borrow)
                    && self.is_named_resource(type_args[0]) =>
            {
                Ok(self.borrow_of(type_args[0]))
            }
            // A generic instance has no named WIT type to stand for it.
            ResolvedType::Struct { type_args, .. } | ResolvedType::Variant { type_args, .. }
                if !type_args.is_empty() =>
            {
                Err(WitEmitError::UnrepresentableType {
                    description: self.describe_type(id),
                })
            }
            ResolvedType::Struct { .. }
            | ResolvedType::Enum { .. }
            | ResolvedType::Variant { .. }
            | ResolvedType::Flags { .. }
            | ResolvedType::Newtype { .. } => {
                let def = self
                    .types
                    .nominal_def(id)
                    .expect("a nominal type names a declaration");
                Ok(self.named(def))
            }
            ResolvedType::Resource { def, .. } if self.is_named_resource(id) => {
                Ok(Type::named(to_cm_name(self.types.decl_name(*def))))
            }
            ResolvedType::Ref(inner) | ResolvedType::MutRef(inner) => {
                let inner = *inner;
                if self.is_named_resource(inner) {
                    Ok(self.borrow_of(inner))
                } else {
                    self.map_type(inner)
                }
            }
            _ => Err(WitEmitError::UnrepresentableType {
                description: self.describe_type(id),
            }),
        }
    }

    fn borrow_of(&self, resource: TypeId) -> Type {
        let def = self
            .types
            .nominal_def(resource)
            .expect("a resource names a declaration");
        Type::borrow(to_cm_name(self.types.decl_name(def)))
    }

    fn describe_type(&self, id: TypeId) -> String {
        match self.types.get(id) {
            ResolvedType::Function { .. } => "function type".to_string(),
            ResolvedType::TypeParam { id } => {
                format!("type parameter `{}`", self.types.param_name(*id))
            }
            ResolvedType::Unit => "unit `()`".to_string(),
            ResolvedType::Never => "never `!`".to_string(),
            _ => format!("`{}`", self.types.name(id)),
        }
    }

    /// Whether `id` is a resource rendered by name, `borrow<R>` behind a
    /// reference. A stream's or a future's is a shape of its own.
    fn is_named_resource(&self, id: TypeId) -> bool {
        matches!(self.types.get(id), ResolvedType::Resource { type_args, .. } if type_args.is_empty())
    }

    /// A `Result` arm: a unit arm is absent (`_`).
    fn non_unit(&self, id: TypeId) -> Option<TypeId> {
        if matches!(self.types.get(id), ResolvedType::Unit) {
            None
        } else {
            Some(id)
        }
    }

    /// Reference a named user type, queuing it for `TypeDef` emission.
    fn named(&mut self, def: DefId) -> Type {
        if !self.emitted.contains(&def) {
            self.pending
                .insert((self.types.decl_name(def).to_string(), def));
        }
        Type::named(self.wit_type_name(def))
    }

    /// The WIT name of `def`: the one an `export use` publishes it under, or
    /// its own.
    fn wit_type_name(&self, def: DefId) -> String {
        to_cm_name(
            self.published_names
                .get(&def)
                .map_or(self.types.decl_name(def), String::as_str),
        )
    }
}

/// A single-level structural classification of a CM-boundary type. Children
/// stay in the originating front-end's native representation (`T` is `TypeId`
/// for resolved types, `ast::Type` for CM-registry signatures) so the shared
/// [`assemble`] rule can recurse back through the same mapper. `Leaf` covers
/// primitives, named types, and handles — rendered by the front-end.
pub(crate) enum CmShape<T> {
    Option(T),
    List(T),
    /// 🗺️ `map<K, V>` — the `list<tuple<K, V>>` bytes under their own
    /// constructor, so a consumer reads an associative container.
    Map(T, T),
    Tuple(Vec<T>),
    Result {
        ok: Option<T>,
        err: Option<T>,
    },
    Future(Option<T>),
    Stream(Option<T>),
    Leaf,
}

/// The one place the WIT structural constructors (`option` / `list` / `tuple`
/// / `result` / `future` / `stream`) are built, so the resolved-type and
/// CM-AST front-ends cannot drift in how a shape becomes WIT. `render` maps a
/// child in the front-end's native representation. The `wit_consume` consumer
/// shares the [`CmShape`] classification but renders to `ast::Type` separately
/// (its nodes carry `AstId`s this id-less producer rule cannot supply).
fn assemble<T>(
    shape: CmShape<T>,
    mut render: impl FnMut(T) -> Result<Type, WitEmitError>,
) -> Result<Type, WitEmitError> {
    Ok(match shape {
        CmShape::Leaf => unreachable!("leaves are rendered by the front-end, not assembled"),
        CmShape::Option(t) => Type::option(render(t)?),
        CmShape::List(t) => Type::list(render(t)?),
        CmShape::Map(k, v) => Type::map(render(k)?, render(v)?),
        CmShape::Tuple(ts) => {
            let mut elems = Vec::with_capacity(ts.len());
            for t in ts {
                elems.push(render(t)?);
            }
            Type::tuple(elems)
        }
        CmShape::Result { ok, err } => {
            let ok = ok.map(&mut render).transpose()?;
            let err = err.map(&mut render).transpose()?;
            match (ok, err) {
                (None, None) => Type::result_empty(),
                (Some(o), None) => Type::result_ok(o),
                (None, Some(e)) => Type::result_err(e),
                (Some(o), Some(e)) => Type::result_both(o, e),
            }
        }
        CmShape::Future(t) => Type::future(t.map(&mut render).transpose()?),
        CmShape::Stream(t) => Type::stream(t.map(&mut render).transpose()?),
    })
}

/// Classify a CM-signature AST type into its structural shape. `AsyncCall<T>`
/// is transparent; a `&Named` (a CM resource) is a leaf rendered `borrow<R>`,
/// while other references are transparent.
fn classify_ast(ty: &ast::Type) -> CmShape<ast::Type> {
    match ty {
        AstType::Tuple(elems) => CmShape::Tuple(elems.clone()),
        AstType::Reference(inner) | AstType::MutReference(inner) => {
            if matches!(inner.as_ref(), AstType::Named(_)) {
                CmShape::Leaf
            } else {
                classify_ast(inner)
            }
        }
        AstType::Generic(g) => match g.name.as_str() {
            "Option" if g.args.len() == 1 => CmShape::Option(g.args[0].clone()),
            "List" if g.args.len() == 1 => CmShape::List(g.args[0].clone()),
            "HashMap" if g.args.len() == 2 => CmShape::Map(g.args[0].clone(), g.args[1].clone()),
            "Result" if g.args.len() == 2 => CmShape::Result {
                ok: non_unit_ast(&g.args[0]),
                err: non_unit_ast(&g.args[1]),
            },
            "Future" => CmShape::Future(g.args.first().cloned()),
            "Stream" => CmShape::Stream(g.args.first().cloned()),
            "AsyncCall" if g.args.len() == 1 => classify_ast(&g.args[0]),
            _ => CmShape::Leaf,
        },
        _ => CmShape::Leaf,
    }
}

/// A `Result` arm in AST form: a unit arm is absent (`_`).
fn non_unit_ast(ty: &ast::Type) -> Option<ast::Type> {
    if ty.is_unit() { None } else { Some(ty.clone()) }
}

fn map_primitive(p: PrimitiveType) -> Result<Type, WitEmitError> {
    let ty = match p {
        PrimitiveType::I8 => Type::S8,
        PrimitiveType::I16 => Type::S16,
        PrimitiveType::I32 => Type::S32,
        PrimitiveType::I64 => Type::S64,
        PrimitiveType::U8 => Type::U8,
        PrimitiveType::U16 => Type::U16,
        PrimitiveType::U32 => Type::U32,
        PrimitiveType::U64 => Type::U64,
        PrimitiveType::F32 => Type::F32,
        PrimitiveType::F64 => Type::F64,
        PrimitiveType::Bool => Type::Bool,
        PrimitiveType::Char => Type::Char,
        PrimitiveType::V128 | PrimitiveType::F16 | PrimitiveType::Bf16 => {
            return Err(WitEmitError::UnrepresentableType {
                description: format!("`{}` has no WIT representation", p.as_str()),
            });
        }
    };
    Ok(ty)
}

/// The parsed components of a CM interface FQ, e.g.
/// `wasi:cli/stdout@0.3.0` -> (`wasi`, `cli`, `stdout`, `0.3.0`).
struct FqParts {
    namespace: String,
    package: String,
    interface: String,
    /// Empty for a package that carries no version.
    version: String,
}

impl FqParts {
    fn parse(fq: &str) -> Option<Self> {
        let (path, version) = fq.split_once('@').unwrap_or((fq, ""));
        let (ns_pkg, interface) = path.split_once('/')?;
        let (namespace, package) = ns_pkg.split_once(':')?;
        Some(Self {
            namespace: namespace.to_string(),
            package: package.to_string(),
            interface: interface.to_string(),
            version: version.to_string(),
        })
    }

    fn same_package(&self, other: &Self) -> bool {
        self.namespace == other.namespace
            && self.package == other.package
            && self.version == other.version
    }

    /// The WIT name of the package the interface belongs to.
    fn package_name(&self) -> Result<PackageName, WitEmitError> {
        let semver = if self.version.is_empty() {
            None
        } else {
            Some(semver::Version::parse(&self.version).map_err(|_| {
                WitEmitError::UnrepresentableType {
                    description: format!("package version `{}` is not valid semver", self.version),
                }
            })?)
        };
        Ok(PackageName::new(
            self.namespace.clone(),
            self.package.clone(),
            semver,
        ))
    }

    /// The FQ this parsed, rebuilt.
    fn to_fq(&self) -> String {
        let Self {
            namespace,
            package,
            interface,
            version,
        } = self;
        if version.is_empty() {
            return format!("{namespace}:{package}/{interface}");
        }
        format!("{namespace}:{package}/{interface}@{version}")
    }
}

/// The `use` target for a type defined in `source_fq` referenced from
/// `current_fq`: a bare interface name within the same package — the same
/// version of it, since a bare name resolves against the current package — else
/// the full `namespace:package/interface@version` path.
fn use_target(current_fq: &str, source_fq: &str) -> String {
    match (FqParts::parse(current_fq), FqParts::parse(source_fq)) {
        (Some(cur), Some(src)) if cur.same_package(&src) => src.interface,
        (_, Some(src)) => src.to_fq(),
        _ => source_fq.to_string(),
    }
}

/// The functions of an interface a component imports: a web import is the main
/// module's, so no WIT lists it.
fn component_imports<'a>(
    registry: &'a CmInterfaceRegistry,
    functions: &'a [CmFunctionInfo],
) -> impl Iterator<Item = &'a CmFunctionInfo> {
    functions
        .iter()
        .filter(|func| !registry.is_extern_import(func))
}

/// Map a Wado primitive type name to its WIT type, if it names a primitive.
fn primitive_by_name(name: &str) -> Option<Type> {
    let ty = match name {
        "i8" => Type::S8,
        "i16" => Type::S16,
        "i32" => Type::S32,
        "i64" => Type::S64,
        "u8" => Type::U8,
        "u16" => Type::U16,
        "u32" => Type::U32,
        "u64" => Type::U64,
        "f32" => Type::F32,
        "f64" => Type::F64,
        "bool" => Type::Bool,
        "char" => Type::Char,
        "String" => Type::String,
        _ => return None,
    };
    Some(ty)
}

/// Collect the source-interface FQs of every CM-defined named type referenced
/// by `ty` (recursing through generics, tuples, references, and function
/// types). A user module's own source is not a CM interface and is left out.
fn collect_named_type_sources(
    ty: &ast::Type,
    registry: &CmInterfaceRegistry,
    out: &mut Vec<String>,
) {
    match ty {
        AstType::Named(named) => {
            if let Some(src) = registry.source_interface(named)
                && registry.is_cm_source(&src)
            {
                out.push(src);
            }
        }
        AstType::Generic(generic) => {
            for arg in &generic.args {
                collect_named_type_sources(arg, registry, out);
            }
        }
        AstType::NamespacedGeneric(generic) => {
            for arg in &generic.args {
                collect_named_type_sources(arg, registry, out);
            }
        }
        AstType::Function(func) => {
            for param in &func.params {
                collect_named_type_sources(param, registry, out);
            }
            collect_named_type_sources(&func.return_type, registry, out);
        }
        AstType::Tuple(elems) => {
            for elem in elems {
                collect_named_type_sources(elem, registry, out);
            }
        }
        AstType::Reference(inner) | AstType::MutReference(inner) => {
            collect_named_type_sources(inner, registry, out);
        }
        AstType::TypePackSpread(_) | AstType::Infer(_) | AstType::Error(_) => {}
    }
}

/// The WIT world name the emitter renders for `sem`, in kebab-case. This is the
/// name to pass to `Resolve::select_world` when re-parsing the emitted text (see
/// [`crate::wit_bundle`]). Reads the compiler-owned [`WitContract`]; falls back
/// to the empty local name when unset (callers always set it before emitting).
#[must_use]
pub fn world_name(sem: &Semantics) -> String {
    world_name_from(sem.wit_emit_input())
}

/// Like [`world_name`], but from a detached [`WitEmitInput`] view.
#[must_use]
pub fn world_name_from(input: WitEmitInput<'_>) -> String {
    let world_fq = input
        .wit_contract
        .map(|c| c.world_fq.as_str())
        .unwrap_or("");
    to_cm_name(&world_local_name(world_fq))
}

/// Extract the local name of a world FQ: `wasi:cli/command` -> `command`.
fn world_local_name(world_fq: &str) -> String {
    world_fq
        .rsplit('/')
        .next()
        .unwrap_or(world_fq)
        .split('@')
        .next()
        .unwrap_or(world_fq)
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn world_local_names() {
        assert_eq!(world_local_name("wasi:cli/command"), "command");
        assert_eq!(world_local_name("wasi:http/service@0.3.0"), "service");
        assert_eq!(world_local_name("root"), "root");
    }

    /// A bare interface name resolves within the *current* package, version
    /// included, so it may stand in only for a source of that same version.
    #[test]
    fn a_bare_use_target_needs_the_same_package_version() {
        assert_eq!(
            use_target("wasi:http/types@0.3.0", "wasi:http/handler@0.3.0"),
            "handler"
        );
        assert_eq!(
            use_target("wasi:http/types", "wasi:http/handler"),
            "handler"
        );
        assert_eq!(
            use_target("wasi:http/types@0.3.0", "wasi:http/handler@0.2.0"),
            "wasi:http/handler@0.2.0"
        );
        assert_eq!(
            use_target("wasi:http/types", "wasi:http/handler@0.3.0"),
            "wasi:http/handler@0.3.0"
        );
    }
}
