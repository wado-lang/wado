//! `FlatPackage` — linked compilation context for WIR building and code generation
//!
//! `FlatPackage` is produced by the link phase from a `Package`. It flattens all
//! per-module TIR into flat lists of functions, types, etc. Downstream phases
//! (optimizer, `wir_build`, `codegen`) work directly on these flat lists without
//! needing per-module iteration.

use std::cell::RefCell;
use std::rc::Rc;

use crate::builtin_registry::BuiltinRegistry;
use crate::cells;
use crate::codegen_flags::CodegenFlags;
use crate::component_model::CmInterfaceRegistry;
use crate::elaborator::trait_env::TraitEnv;
use crate::hashmap::{IndexMap, IndexSet};
use crate::loader::WasmAsset;
use crate::module_source::{ModuleSource, ModuleSourceInterner};
use crate::name::FunctionId;
use crate::param_roles::ParamRoles;
use crate::pgo::HeatMap;
use crate::synthesis::effect_dispatch::{HandlerSlot, ResourceWrapperIndex};
use crate::tir::{
    BuiltinDeclarations, StructDef, TirEnum, TirFlags, TirFunction, TirGlobal, TirStruct, TirTest,
    TirVariantDecl, TypeId,
};
use crate::tir_visitor::TirMutVisitor;
use crate::token::Span;
use crate::type_table::TypeTable;
use crate::wir_build::component_plan::ComponentPlan;
use crate::world_registry::{self, WorldRegistry};

/// A linked Wado package ready for WIR building and code generation.
///
/// Produced by [`crate::link::link`] from a [`crate::package::Package`].
/// Contains flattened TIR data (merged from all modules) plus metadata needed
/// by downstream phases (optimizer, WIR build, codegen).
#[derive(Debug)]
pub struct FlatPackage {
    /// The entry module source
    pub entry_module_source: ModuleSource,

    /// Shared type table
    pub type_table: Rc<RefCell<TypeTable>>,

    /// The package's `ModuleSource` interner, carried past link so a
    /// post-monomorphize synthesis can name a module the way the frontend did.
    pub interner: Rc<RefCell<ModuleSourceInterner>>,

    /// The effect-dispatch wrappers a resource `#[cm]` call routes through,
    /// for the calls that were still generic when the early pass ran.
    pub resource_wrappers: ResourceWrapperIndex,

    /// The slots of the handler context, which `synthesis::handler_context`
    /// lays out.
    pub handler_slots: Vec<HandlerSlot>,

    /// All functions from all modules. Each `TirFunction` carries its own `module_source`.
    pub functions: Vec<Rc<RefCell<TirFunction>>>,
    /// All struct declarations (each carries its own `module_source`)
    pub structs: Vec<TirStruct>,
    /// All enum declarations (each carries its own `module_source`)
    pub enums: Vec<TirEnum>,
    /// All variant declarations (each carries its own `module_source`)
    pub variants: Vec<TirVariantDecl>,
    /// All flags declarations (each carries its own `module_source`)
    pub flags: Vec<TirFlags>,
    /// All global variable declarations (each carries its own `module_source`)
    pub globals: Vec<TirGlobal>,
    /// Test declarations (from entry module only)
    pub tests: Vec<TirTest>,
    /// Map of module source to wasm module name (from `#![wasm_module("name")]`)
    pub wasm_module_sources: IndexMap<ModuleSource, String>,
    /// What each bodyless declaration stated about storage, for the lowering
    /// plan to read after monomorphization has dropped the generic ones.
    pub builtin_declarations: BuiltinDeclarations,

    /// Module name for the output (derived from filename)
    pub module_name: String,
    /// Registry of WASI imports from lib/wasi/*.wado
    pub cm_interface_registry: std::sync::Arc<CmInterfaceRegistry>,
    /// Registry of world definitions from lib/wasi/*.wado
    pub world_registry: std::sync::Arc<WorldRegistry>,

    /// The CM functions called, by `CmFunctionInfo::cm_identifier`.
    pub used_wasi_functions: IndexSet<String>,
    /// When true, strip debug name sections for smaller binary size (-Os)
    pub strip_names: bool,
    /// The `org.wado-lang.coverage` section payload, under `wado test --coverage`
    /// or `--pgo`.
    pub coverage_section: Option<Vec<u8>>,
    /// The `org.wado-lang.demanded-imports` section payload, for a library.
    pub demanded_imports_section: Option<Vec<u8>>,
    /// Fine-grained codegen feature flags from the CLI's `-f <flag>` option.
    pub codegen_flags: CodegenFlags,
    /// The calls `vouched` marks that `-f contract-checks` checks, by span.
    /// After `lower::contract_checks`, only those whose copy reports a failed
    /// clause, each such report spanned as its call.
    pub marked_calls: IndexSet<Span>,
    /// The price the applied profile sets on each call site, for the inliner.
    pub heat_map: HeatMap,
    /// When true, skip Wasm validation after code generation.
    pub skip_validation: bool,
    /// Target world fully-qualified name (e.g., "wasi:cli/command", "wasi:http/service")
    pub target_world: String,

    /// Maps world export name → adapter function name.
    pub export_binding_names: IndexMap<String, String>,
    /// The module whose test each adapter runs, where a compile exports the
    /// tests of several. Empty in any other compile.
    pub member_adapters: IndexMap<String, ModuleSource>,

    /// Component Model structure plan.
    pub component_plan: ComponentPlan,

    /// Registry of builtin functions (used by optimizer DCE)
    pub builtin_registry: BuiltinRegistry,

    /// Wasm assets loaded by the loader. Keyed by canonical namespace
    /// string (matches `namespace` in `#[canonical("wasm:<path>",
    /// "<export>")]` attributes). Consumed by
    /// `codegen::component::embed_imported_wasm_modules`.
    pub wasm_assets: IndexMap<String, WasmAsset>,

    /// Project-wide trait knowledge inherited from `Package` and grown
    /// here by [`crate::monomorphize::monomorphize`], which adds the
    /// instantiation layer once it has materialised the concrete
    /// trait-method instances.
    pub trait_env: std::sync::Arc<TraitEnv>,

    /// What `prelower_reach` dropped. Minting a stub for one of these means the
    /// walk owes it a root, which `lower`'s `Interner::resolve` asserts against.
    pub pruned: IndexSet<FunctionId>,
}

/// The listed structs, each under the declaration and type arguments it lowers.
pub type ListedStructs<'a> = IndexMap<(StructDef, &'a [TypeId]), &'a TirStruct>;

impl FlatPackage {
    /// Check if the project targets the synthetic test world.
    pub fn is_test_world(&self) -> bool {
        self.target_world == world_registry::TEST_WORLD
    }

    /// The listed struct `def` instantiated with `type_args` lowers as.
    pub fn listed_struct(&self, def: StructDef, type_args: &[TypeId]) -> Option<&TirStruct> {
        self.structs.iter().find(|s| s.represents(def, type_args))
    }

    /// [`Self::listed_struct`] for every struct, for a caller asking of many.
    pub fn listed_structs(&self) -> ListedStructs<'_> {
        self.structs
            .iter()
            .map(|s| ((s.def, s.type_args.as_slice()), s))
            .collect()
    }

    /// Erase newtypes and `flags`, and the arguments `roles` says no value
    /// holds, and rewrite every type the functions, globals, structs and
    /// variants hold to its erased id, so one type has one id there, and one
    /// struct declaration: instances whose values hold the same data erase to
    /// one type. A `flags` declaration keeps its own id: it declares that type
    /// rather than holding one.
    pub fn erase_newtypes_and_flags(&mut self, roles: ParamRoles) {
        let table = Rc::clone(&self.type_table);
        table.borrow_mut().erase_newtypes_and_flags(roles);
        self.rewrite_erased(&mut table.borrow_mut());
    }

    /// Erase every `Shared<T>` to the `&mut T` it is stored as, as
    /// [`Self::erase_newtypes_and_flags`] rewrites the rest.
    pub fn erase_cells(&mut self) {
        cells::read_through_references(self);
        let table = Rc::clone(&self.type_table);
        table.borrow_mut().erase_cells();
        self.rewrite_erased(&mut table.borrow_mut());
    }

    /// Give every function type a last parameter of type `context`, as
    /// [`Self::erase_newtypes_and_flags`] rewrites the rest.
    pub fn pass_context(&mut self, context: TypeId) {
        let table = Rc::clone(&self.type_table);
        table.borrow_mut().pass_context(context);
        self.rewrite_erased(&mut table.borrow_mut());
    }

    fn rewrite_erased(&mut self, table: &mut TypeTable) {
        struct Eraser<'t>(&'t mut TypeTable);
        impl TirMutVisitor for Eraser<'_> {
            fn visit_type_id(&mut self, type_id: &mut TypeId) {
                *type_id = self.0.erase_type(*type_id);
            }
        }
        let mut eraser = Eraser(table);
        for func in &self.functions {
            eraser.walk_function(&mut func.borrow_mut());
        }
        for global in &mut self.globals {
            eraser.walk_global(global);
        }
        for decl in &mut self.structs {
            let type_args = eraser.0.erase_arguments(decl.def, &decl.type_args);
            eraser.walk_struct(decl);
            decl.type_args = type_args;
        }
        for decl in &mut self.variants {
            eraser.walk_variant_decl(decl);
        }
        let mut layouts: IndexMap<(StructDef, Vec<TypeId>), Vec<TypeId>> = IndexMap::default();
        self.structs.retain(|decl| {
            let layout: Vec<TypeId> = decl.fields.iter().map(|f| f.type_id).collect();
            match layouts.entry((decl.def, decl.type_args.clone())) {
                indexmap::map::Entry::Vacant(entry) => {
                    entry.insert(layout);
                    true
                }
                indexmap::map::Entry::Occupied(entry) => {
                    assert_eq!(*entry.get(), layout, "one struct type has one layout");
                    false
                }
            }
        });
    }

    /// Walk every function body with `visitor`, which may rewrite it in place.
    pub fn visit_bodies_mut(&self, visitor: &mut impl TirMutVisitor) {
        for func_rc in &self.functions {
            if let Some(body) = func_rc.borrow_mut().body.as_mut() {
                visitor.visit_block(body);
            }
        }
    }

    /// Check if any function from the given WASI effect is used.
    pub fn has_interface(&self, interface_name: &str) -> bool {
        let prefix = format!("{interface_name}::");
        self.used_wasi_functions
            .iter()
            .any(|f| f.starts_with(&prefix))
    }
}
