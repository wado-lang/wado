// A hosted compiler (LSP, browser, Kiln generator) has no stream to write to,
// and a `run` / `serve` driver has a user's program to keep quiet for. A
// user-facing message goes through `Logger`, a developer trace through
// `compiler_trace!`. Not in `Cargo.toml`:
// cargo refuses a `[lints]` table that both inherits the workspace's and adds
// to it.
#![deny(clippy::print_stdout, clippy::print_stderr, clippy::dbg_macro)]

mod affine_holding;
pub mod affine_move_check;
pub mod analyze;
pub mod ast;
pub mod ast_index;
pub mod attribute;
pub mod binding_free_let_else;
mod body_checks;
pub mod builtin_facts;
pub mod builtin_registry;
pub mod call_args;
pub mod canonical;
mod cells;
pub mod cm_abi;
pub mod cm_type_decls;
pub mod codegen;
pub mod codegen_flags;
pub mod comment;
pub mod compiler_host;
pub mod compiler_item;
pub mod component_model;
pub mod const_eval;
pub mod constant_arithmetic;
pub mod coverage;
mod custom_section;
mod cut_memo;
pub mod defs;
pub(crate) mod demanded_imports;
pub(crate) mod dependency_snapshot;
pub mod developer;
pub(crate) mod divergence;
pub mod effect_check;
pub mod elaborator;
pub mod entry_name;
pub(crate) mod escape;
mod exclusive_lends;
pub mod flat_package;
pub mod float_literal_pattern;
pub mod format_spec;
pub(crate) mod graph;
pub mod hashmap;
pub mod hex_suffix_lookalike;
mod instance_lint;
pub mod intern;
pub mod intrinsic;
pub mod kiln;
pub mod layered;
pub mod lean;
mod lend_order;
mod lend_positions;
mod lent_write;
pub mod lexer;
pub mod link;
pub mod loader;
pub mod logger;
pub mod lower;
pub(crate) mod marker;
pub mod module_path;
pub mod module_source;
pub mod monomorphize;
pub mod name;
mod name_mention;
pub mod nir;
pub mod nir_arena;
pub mod nir_engine;
pub mod nir_package;
pub mod nir_unparse;
pub mod nir_value_graph;
pub mod nir_visitor;
mod node_map;
pub mod optimize;
pub mod package;
pub mod parallel;
pub mod param_resolution;
pub mod param_roles;
pub mod parser;
pub mod path;
pub mod pgo;
mod prelower_reach;
pub mod primitive;
mod projection;
pub mod rarity;
pub mod reach;
pub mod reach_report;
mod reflect_marker;
pub mod remarks;
pub mod remote;
pub mod resolve;
pub mod self_by_value;
pub mod self_comparison;
pub mod semantics;
pub mod signature_reach;
mod source_place;
mod stale_reference;
pub mod stdlib;
pub(crate) mod stdlib_snapshot;
pub mod test_names;
mod walk;
mod write_check;
mod write_sites;
use crate::ast::{Item, Type, UseDecl, attrs_allow, inner_attrs_allow, lint};
use std::sync::Arc;

use crate::codegen::EmitFailure;
use crate::component_model::{
    CmInterfaceRegistry, bind_type_names, cm_bound_defs, try_for_each_operation_type,
    try_for_each_signed_type,
};
use crate::defs::DefId;
use crate::elaborator::liveness::{LivenessScope, PackageScope};
use crate::escape::quoted;
use crate::module_path::entry_dir_of;
use crate::param_roles::ParamRoles;
use crate::resolve::Shadowed;
use crate::token::widen;
use crate::wit_consume::module_host_leaf_imports;
use crate::world_registry::{DEFAULT_WORLD, TEST_WORLD, WorldExportInfo, WorldInfo};
pub use stdlib_snapshot::prelude_names;
pub use stdlib_snapshot::prewarm as prewarm_stdlib_snapshot;
pub mod niri;
pub mod symbol;
pub mod symbol_notation;
pub mod syntax;
pub mod synthesis;
pub mod tir;
mod tir_ownership;
mod tir_place;
pub mod tir_visitor;
pub mod token;
pub mod trace;
pub mod trait_solver;
pub mod type_table;
pub mod unparse;
pub mod unportable_import;
pub mod unresolved_types;
pub mod unused_import;
pub mod unused_must_use;
pub mod unused_variable;
pub mod wasm_module_calls;
pub mod wir;
pub mod wir_build;
pub mod wir_optimize;
mod wir_reach;
pub mod wir_unparse;
pub mod wir_visitor;
pub mod wit_bundle;
pub mod wit_consume;
pub mod wit_emit;
mod world_conformance;
mod world_imports;
pub mod world_registry;

pub use analyze::Analyzer;
pub use ast::{AstId, AstNodeKind, AstPtr};
pub use codegen::InvalidArtifact;
pub use codegen_flags::CodegenFlags;
pub use compiler_host::{
    Code, CompilerHost, DependencyIndex, DependencyManifest, Diagnostic, DiagnosticSpan,
    GeneratorError, GeneratorInputFile, GeneratorOutputFile, GeneratorRequest, GeneratorResponse,
    GeneratorRunnerError, KILN_GENERATOR_WIT, LogLevel, ModuleDir, PackageDir, ProbeInput,
    ProbeRequest, Severity, SourceError, SourceReader,
};
use compiler_host::{ErasedHost, LocalBoxFuture};
use developer::DeveloperOptions;
pub use logger::{Bail, Logger};
pub use remarks::{
    CONST_REGION_CLAIM, CONST_REGION_TRACE, EntryCode, Remark, collect_const_region_remarks,
    collect_param_gate_remarks, collect_value_copy_remarks,
};
pub use semantics::{
    Cursor, Definition, Semantics, SymbolResolveError, semantics, semantics_for_world, semantics_of,
};

pub use affine_move_check::{AffineMoveError, check_affine_moves_semantic};
pub use attribute::WadoHost;
use binding_free_let_else::binding_free_let_else_diagnostics;
pub use compiler_host::InMemoryCompilerHost;
use constant_arithmetic::constant_arithmetic_diagnostics;
pub use effect_check::{
    EffectError, INDIRECT_CALLEE, Impurity, PureContext, PurityError, SemanticDiagnostics,
    check_effects_semantic, check_purity_semantic, check_semantics,
};
pub use elaborator::{Elaborator, TypeError};
pub use entry_name::EntryName;
pub use flat_package::FlatPackage;
use float_literal_pattern::float_literal_pattern_diagnostics;
use hex_suffix_lookalike::hex_suffix_lookalike_diagnostics;
pub use lexer::{LexError, LexErrorKind, LexResult, lex, lex_in};
pub use loader::{LoadError, LoadResult, ModuleLoader};
pub use lower::lower;
pub use module_source::ModuleSource;
pub use monomorphize::monomorphize;
use monomorphize::{Monomorphization, lower_instance_patterns};
pub use optimize::{OptLevel, optimize};
pub use package::Package;
pub use package::TestSelection;
pub use parser::{ParseError, ParseErrorKind, Parser};
use self_by_value::self_by_value_diagnostics;
use self_comparison::self_comparison_diagnostics;
use synthesis::SynthesisError;
use synthesis::cm_binding::{ImportBinder, validate_boundary_signatures};
pub use token::Span;
pub use trace::{TraceSink, set_sink as set_trace_sink};
use unused_must_use::unused_must_use_diagnostics;
use wasm_module_calls::calls_out_of_wasm_modules;
use world_conformance::JudgedEntry;
pub use write_check::{WriteError, check_writes};

/// Build the diagnostic message for an unresolved `Type^Trait::method` call —
/// `Type` does not implement `Trait` (see the WIR-build trait-bound check).
/// Report one diagnostic per distinct violation, and bail if there was any.
/// A call lowered more than once reaches here once per lowering.
fn report_violations<H: CompilerHost>(
    logger: &Logger<'_, H>,
    entry_filename: &str,
    code: compiler_host::Code,
    violations: impl IntoIterator<Item = (Span, String)>,
) -> Result<(), Bail> {
    let mut seen = hashmap::IndexSet::default();
    for (span, message) in violations {
        if seen.insert((span, message.clone())) {
            let _ = logger.error(compiler_host::Diagnostic {
                severity: compiler_host::Severity::Error,
                code,
                message,
                span: Some(compiler_host::DiagnosticSpan::from_span(
                    &span,
                    Some(entry_filename),
                )),
            });
        }
    }
    if seen.is_empty() { Ok(()) } else { Err(Bail) }
}

fn trait_bound_violation_message(
    violation: &wir::TraitBoundViolation,
    display_trait_name: &str,
) -> String {
    let wir::TraitBoundViolation {
        type_display,
        trait_display,
        ..
    } = violation;
    // `display_trait_name` comes from the registry, not a literal.
    missing_trait_message(
        type_display,
        trait_display,
        trait_display == display_trait_name,
    )
}

/// The one wording of a type lacking a trait a call needs, wherever it is
/// caught. `Display` has a ready `${x:?}` alternative.
pub(crate) fn missing_trait_message(type_name: &str, trait_name: &str, is_display: bool) -> String {
    let hint = if is_display {
        "; use `${x:?}` for debug output, or add an `impl Display`"
    } else {
        ""
    };
    format!("type `{type_name}` does not implement trait `{trait_name}`{hint}")
}

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::iter::once;
use std::rc::Rc;

use wado_path_pattern::WadoPath;

use crate::body_checks::check_bodies;
use crate::hashmap::{IndexMap, IndexSet};
use crate::instance_lint::InstanceLint;

/// Result of compiling a Wado source file
#[derive(Debug)]
pub struct CompileResult {
    /// Compiled WebAssembly component bytes
    pub wasm: Vec<u8>,
    /// Parsed module AST (includes data section if present)
    pub module: ast::Module,
    /// WIR module (retained when `CompilerOptions::retain_wir` is true)
    pub wir_package: Option<wir::WirPackage>,
    /// Whether the entry module has `#![TODO]`
    pub is_todo_module: bool,
    /// WIT-relevant frontend subset, retained when
    /// [`CompilerOptions::embed_wit_contract`] is set (issue #1654); `None`
    /// otherwise.
    pub wit_emit_snapshot: Option<wit_emit::WitEmitSnapshot>,
    /// Structural description of the generator's `export struct Options`,
    /// populated only when the target world is a generator world and the
    /// Options struct extracts cleanly. Consumed by the CLI's kiln
    /// provider to skip a second compile when the driver asks for the
    /// descriptor.
    pub kiln_options_descriptor: Option<kiln::OptionsDescriptor>,
    /// Each region [`CompilerOptions::profile`] marked, as
    /// `module:line:column kind mark`.
    pub marked_regions: Vec<String>,
    /// The package's modules each member of a [`compile_tests`] loads, itself
    /// included, by the path the host read each from. Empty for any other
    /// compile.
    pub member_modules: Vec<IndexSet<String>>,
}

/// Report a compilation error the pipeline has no span for — it names the
/// offending declaration instead.
pub(crate) fn report_without_span<H: CompilerHost>(
    logger: &Logger<'_, H>,
    code: Code,
    message: String,
) {
    let _ = logger.error(Diagnostic {
        severity: Severity::Error,
        code,
        message,
        span: None,
    });
}

/// Hand the invalid binary to the host to save, then stop: a pipeline that
/// emits what it cannot validate has no result to return.
fn panic_on_invalid_artifact<H: CompilerHost>(host: &H, invalid: &InvalidArtifact) -> ! {
    let subject = invalid.subject;
    let saved = match host.save_internal_artifact(invalid.file_stem, &invalid.wasm) {
        Some(path) => {
            format!("The full invalid {subject} is at {path} (inspect with `wasm-tools print`).")
        }
        None => format!("The invalid {subject} was not saved: this host keeps no files."),
    };
    panic!("{}\n{saved}", invalid.report);
}

/// [`report_without_span`], for a caller that stops at the first such error.
pub(crate) fn bail_with<H: CompilerHost>(
    logger: &Logger<'_, H>,
    code: Code,
    message: String,
) -> Bail {
    report_without_span(logger, code, message);
    Bail
}

/// Bail where monomorphization refused a template or an instance, reporting why.
fn refuse_instances<H: CompilerHost>(
    refusals: impl IntoIterator<Item = (ModuleSource, Diagnostic)>,
    logger: &Logger<'_, H>,
) -> Result<(), Bail> {
    let mut refused = false;
    for (module, diagnostic) in refusals {
        let _ = logger.error_in(&module, diagnostic);
        refused = true;
    }
    if refused { Err(Bail) } else { Ok(()) }
}

/// Bind the `#[cm]` calls of every function, now that `mono` made their types
/// concrete. An installed handler claims a call before the CM binding does. The
/// adapters and helpers that binding mints hold `#[cm]` calls of their own, and
/// call generics whose new instances do (a stream lift's `List<R>::push` drops
/// an `R`), so binding and instantiating repeat until neither adds a function.
fn bind_monomorphized<H: CompilerHost>(
    flat: &mut FlatPackage,
    mono: &mut Monomorphization,
    logger: &Logger<'_, H>,
) -> Result<(), Bail> {
    let mut imports = ImportBinder::default();
    let mut unbound = 0;
    loop {
        let bound = flat.functions.len();
        // Ahead of the rewrites: both consume the pristine `#[cm]` call shape
        // the scan matches.
        let validated = synthesis::cm_binding::reject_unresolvable_payloads(flat, unbound)
            .map_err(|error| bail_with_synthesis(logger, vec![error]))?;
        synthesis::effect_dispatch::route_operation_calls(flat, unbound);
        imports.bind(flat, unbound);
        synthesis::cm_binding::rewrite_async_primitives(flat, &validated, unbound);
        mono.resume(flat);
        refuse_instances(mono.refused_templates(), logger)?;
        if flat.functions.len() == bound {
            return Ok(());
        }
        unbound = bound;
    }
}

/// Report each synthesis failure, at what it concerns where it names that.
fn bail_with_synthesis<H: CompilerHost>(
    logger: &Logger<'_, H>,
    errors: Vec<SynthesisError>,
) -> Bail {
    for error in errors {
        let file = error.module.as_deref().map(ModuleSource::source_path);
        let _ = logger.error(Diagnostic {
            severity: Severity::Error,
            code: error.code,
            message: error.message,
            span: error
                .span
                .map(|span| DiagnosticSpan::from_span(&span, file.as_deref())),
        });
    }
    Bail
}

/// The `-f` flags for a build, in the test world or not: the test world checks
/// contracts by default.
fn parse_codegen_flags<H: CompilerHost>(
    flags: &[String],
    opt_level: OptLevel,
    test_world: bool,
    logger: &Logger<'_, H>,
) -> Result<CodegenFlags, Bail> {
    CodegenFlags::parse(flags, opt_level, test_world).map_err(|flag| {
        bail_with(
            logger,
            Code::UnsupportedFeature,
            CodegenFlags::unknown_flag_message(&flag),
        )
    })
}

/// Compilation failure with metadata from the successfully-parsed AST.
///
/// Internal `Bail` carries no data (errors are already emitted to the host).
/// This wrapper adds the `is_todo_module` flag so callers can distinguish
/// expected failures in `#![TODO]` modules from real errors.
#[derive(Debug)]
pub struct CompileFailure {
    /// Whether the entry module has `#![TODO]`
    pub is_todo_module: bool,
}

impl std::fmt::Display for CompileFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "compilation failed")
    }
}

impl std::error::Error for CompileFailure {}

/// Result of dumping compiler internal state
#[derive(Debug)]
pub struct DumpResult {
    /// Source code
    pub source: String,
    /// Tokens from lexer
    pub tokens: Vec<token::Token>,
    /// The main module's AST (after parser).
    pub ast: ast::Module,
    /// Symbol table after analysis
    pub symbols: symbol::SymbolTable,
    /// Loaded module sources
    pub loaded_modules: Vec<ModuleSource>,
    /// Modules loaded implicitly by the compiler
    pub implicit_modules: Vec<ModuleSource>,
    /// Entry module source
    pub entry_module_source: ModuleSource,
    /// All TIR modules after resolution (in topological order)
    pub tir_modules: Option<IndexMap<ModuleSource, tir::TirModule>>,
    /// Power-assert capture plans, one block per `assert` (unparsed text).
    /// See `docs/wep-2026-08-19-power-assert-coverage.md`.
    pub assert_plan_text: Option<String>,
    /// The entry module's coverage plan (unparsed text).
    pub coverage_plan_text: Option<String>,
    /// Monomorphized TIR snapshot (unparsed text)
    pub monomorphized_tir_text: Option<String>,
    /// Lowered TIR snapshot (unparsed text)
    pub lowered_nir_text: Option<String>,
    /// The inliner's decisions about the functions `inline_decisions` named.
    pub inline_decisions_text: Option<String>,
    /// `options.lean_roots`, the test blocks where `options.lean_tests`, and
    /// what they call, as Lean; `None` where the options ask for nothing.
    pub lean: Option<Result<String, lean::LeanErrors>>,
    /// Optimized NIR package — the post-`optimize` body IR consumed by
    /// `wir_build` and `codegen`. See WEP `wep-2026-05-11-nir.md`.
    pub optimized_package: Option<nir_package::NirPackage>,
    /// WIR module (after `tir_to_wir` translation)
    pub wir_package: Option<wir::WirPackage>,
    /// AstId-keyed trivia for unparsing the dumped AST.
    pub trivia: comment::TriviaMap,
    /// Whether `compile` rejected the program past its analysis, reported
    /// already, leaving the views after the failing phase empty.
    pub rejected: bool,
}

/// A provider component supplied to satisfy a dependency's guest-effect import.
/// Built with `--implement <import_fq>`, so it exports that interface; codegen
/// wires `provider.export[import_fq] -> dependency.import[import_fq]`.
#[derive(Debug, Clone)]
pub struct ProviderComponent {
    /// The provider as a diagnostic names it: its path as the source wrote it.
    pub source: String,
    /// The interface FQ the provider exports and the dependency imports.
    pub import_fq: String,
    /// The provider component bytes.
    pub bytes: Vec<u8>,
}

/// The largest inlining threshold an override may set: far past any body's
/// size, and small enough that the inliner's rescan cap, its square, fits a
/// 32-bit `usize`.
pub const MAX_INLINE_THRESHOLD: usize = 1 << 15;

/// What a caller may override in the optimizer, each `None` meaning "whatever
/// the level decides".
#[derive(Debug, Clone, Default)]
pub struct OptOverrides {
    pub inline_threshold: Option<usize>,
    /// The threshold at a call site a profile measured hot.
    pub inline_hot_callsite_threshold: Option<usize>,
    /// The threshold at a call site a profile measured cold.
    pub inline_cold_callsite_threshold: Option<usize>,
    pub inline_growth: Option<u32>,
    pub iterations: Option<u32>,
    /// The clones constant-argument specialization may mint over the module.
    pub specializations: Option<usize>,
    /// The clones a large function may get for the closures passed to it outside
    /// any loop. One that would need more gets none of them.
    pub closure_specializations: Option<usize>,
    /// The share of a branch's runs past which the branch is predictable.
    pub predictable_branch_threshold: Option<pgo::Percent>,
    /// The share of all runs that places a profile's hot line.
    pub profile_summary_cutoff_hot: Option<pgo::Cutoff>,
    /// The share of all runs that places a profile's cold line.
    pub profile_summary_cutoff_cold: Option<pgo::Cutoff>,
}

impl OptOverrides {
    /// How a profile's counts are read.
    #[must_use]
    pub fn profile_thresholds(&self) -> pgo::Thresholds {
        let default = pgo::Thresholds::default();
        pgo::Thresholds {
            predictable_branch: self
                .predictable_branch_threshold
                .unwrap_or(default.predictable_branch),
            hot: self.profile_summary_cutoff_hot.unwrap_or(default.hot),
            cold: self.profile_summary_cutoff_cold.unwrap_or(default.cold),
        }
    }
}

/// Compilation options for the compiler
#[derive(Debug, Clone)]
pub struct CompilerOptions {
    /// Optimization level
    pub opt_level: OptLevel,
    /// Target world fully-qualified name (e.g., "wasi:cli/command", "wasi:http/service")
    pub target_world: Option<String>,
    /// Skip Wasm validation after code generation.
    /// When true, the compiler returns raw Wasm bytes even if they fail validation.
    /// Useful for debugging the code generator.
    pub skip_validation: bool,
    /// When true, retain the WIR module in [`CompileResult::wir_package`].
    /// Used by test infrastructure to inspect WIR without a second compilation pass.
    pub retain_wir: bool,
    /// What to override in the optimizer instead of taking `opt_level`'s
    /// defaults.
    pub opt: OptOverrides,
    /// What to show or leave out for whoever develops the compiler.
    pub developer: DeveloperOptions,
    /// Log level for compiler diagnostics.
    /// When `None`, uses the default (`Info`).
    pub log_level: Option<LogLevel>,
    /// Which allocator to use (e.g., `"freelist"`, `"debug"`).
    /// Matches `#[allocator("...")]` attributes in `core:allocator`.
    /// When `None`, the compiler auto-selects: `"debug"` for test world, `"freelist"` otherwise.
    pub allocator: Option<String>,
    /// Kiln invocation redirects consulted by the module loader. Callers
    /// that have run the Kiln pipeline (wado-cli, wado-lsp) populate this;
    /// everyone else leaves it empty.
    pub invocations: kiln::InvocationIndex,
    /// The tests the test world exports; the rest become dead code and are
    /// removed by early DCE, so they are never compiled into the output.
    /// Ignored outside the test world.
    pub test_selection: TestSelection,
    /// Raw codegen feature flags forwarded from the CLI's generic `-f <flag>`
    /// option (e.g. `["no-branch-hinting"]`). Parsed into [`CodegenFlags`] during
    /// compilation; an unrecognized flag is a hard error. Empty by default.
    pub codegen_flags: Vec<String>,
    /// The modules the source-level lints report in; the CLI's `--no-lint`,
    /// `--lint` and `--lint-generated` set it.
    pub lints: Lints,
    /// Emit unused diagnostics (`DeadFunction` / `DeadGlobal`, …) where
    /// `lints` reports. Off where another compile decides them, as
    /// [`compile_package`] does for `wado check`. Gates only the diagnostic
    /// emission, never the liveness analysis itself.
    pub unused_diagnostics: bool,
    /// The package whose members the entry imports, set by [`compile_package`]
    /// and [`compile_tests`].
    pub package: Option<PackageCompile>,
    /// Library world FQ (`namespace:name/name@version`) for `wado compile
    /// --lib`. When `Some`, the compiler synthesizes a library world from the
    /// entry module's `export fn`s, exported in the interface this FQ names,
    /// instead of conforming to a fixed WASI world. Sets `target_world` to this
    /// FQ and bypasses the static world-registry lookup.
    pub lib_world: Option<String>,
    /// The caller discards the component it asks for (`wado check`), so a rule
    /// that only protects an emitted artifact does not apply.
    pub analysis_only: bool,
    /// The `wado` host that runs the component, or `None` where any host may.
    /// An import beyond it warns (`unportable_import`). The test world always
    /// runs on the toolchain host.
    pub wado_host: Option<WadoHost>,
    /// The library implements a foreign interface, `lib_world` (a provider
    /// component), whose consumers connect by interface FQ. A provider is a
    /// leaf: it resolves no providers of its own.
    pub is_provider: bool,
    /// Provider components that satisfy a dependency's guest-effect imports.
    /// Each is composed as a sibling and wired `provider.export[fq] ->
    /// dependency.import[fq]` (research-cm-boundary-callbacks.md).
    pub providers: Vec<ProviderComponent>,
    /// What the param-resolution pass resolves each `#[param]` global against.
    pub params: param_resolution::ParamInputs,
    /// When `Some`, retain a [`wit_emit::WitEmitSnapshot`] (using this contract)
    /// on [`CompileResult::wit_emit_snapshot`], so the CLI derives the
    /// `component-type` section / `wado wit` text from this compile rather than
    /// re-analyzing the frontend (issue #1654). `None` skips the clone.
    pub embed_wit_contract: Option<wit_emit::WitContract>,
    /// When `Some`, instrument the modules this scope measures and carry
    /// their plan in the `org.wado-lang.coverage` section. Test world only.
    pub coverage: Option<coverage::CoverageScope>,
    /// The entry's profile. Where `-f pgo` is in force, mark cold each region
    /// it recorded no run of. A module is looked up under its name
    /// ([`coverage::ModulePlan::name`]).
    pub profile: Option<Arc<pgo::Profile>>,
    /// How many threads lowering and the optimizer visit functions on. The
    /// output does not depend on it. A host compiling several files at once
    /// passes 1.
    pub parallelism: usize,
    /// The entry module's functions `wado lean` translates. Monomorphization
    /// roots them whatever reaches them, and the dump returns them as Lean.
    pub lean_roots: Vec<String>,
    /// Whether `wado lean` also translates the entry module's test blocks, a
    /// `#guard` on each checking how it ends. `#[TODO]` tests are left out.
    pub lean_tests: bool,
}

impl Default for CompilerOptions {
    fn default() -> Self {
        Self {
            opt_level: OptLevel::default(),
            target_world: None,
            skip_validation: false,
            retain_wir: false,
            opt: OptOverrides::default(),
            developer: DeveloperOptions::default(),
            log_level: None,
            allocator: None,
            invocations: kiln::InvocationIndex::default(),
            test_selection: TestSelection::default(),
            codegen_flags: Vec::new(),
            lints: Lints::default(),
            unused_diagnostics: true,
            package: None,
            lib_world: None,
            analysis_only: false,
            wado_host: None,
            is_provider: false,
            providers: Vec::new(),
            params: param_resolution::ParamInputs::default(),
            embed_wit_contract: None,
            coverage: None,
            profile: None,
            parallelism: 1,
            lean_roots: Vec::new(),
            lean_tests: false,
        }
    }
}

/// Compile the entry module `source`, the main entry point, running the whole
/// pipeline: lexer → parser → binder → loader → analyzer → elaborator → lower →
/// optimize → `tir_to_wir`. `host` loads imported modules and receives
/// diagnostics, and `entry` names `source` in them.
pub async fn compile_with_host<H: CompilerHost>(
    source: &str,
    host: &H,
    entry: impl Into<EntryName>,
    opt_level: OptLevel,
) -> Result<CompileResult, CompileFailure> {
    let options = CompilerOptions {
        opt_level,
        target_world: None,
        ..CompilerOptions::default()
    };
    compile_with_options(source, host, entry, options).await
}

/// Build unused-item warnings from the liveness classification: `DeadFunction`
/// / `DeadGlobal` (reached by neither production nor tests) and
/// `TestOnlyFunction` / `TestOnlyGlobal` (reached only by `test` blocks), then
/// `UnusedImport` and `UnusedVariable` / `UnusedParameter`, in the modules
/// `lints` names. Pure over `Semantics`;
/// `in_test_run` suppresses the `TestOnly*` warnings.
fn unused_diagnostics(
    sem: &semantics::Semantics,
    lints: Lints,
    in_test_run: bool,
) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    let mut collect = |ids: &[AstId], fn_code: Code, global_code: Code, reason: &str| {
        for id in ids {
            let Some(owning) = sem.module_of_id(*id) else {
                continue;
            };
            let Some(module) = sem.modules.get(owning) else {
                continue;
            };
            if !lints.reports_in(owning, module) {
                continue;
            }
            let filename = owning.source_path();
            for item in &module.items {
                let (code, message, span) = match item {
                    Item::Function(func) if func.id == *id => (
                        fn_code,
                        format!("function `{}` {reason}", func.name),
                        &func.name_span,
                    ),
                    Item::Global(global) if global.id == *id => (
                        global_code,
                        format!("global `{}` {reason}", global.name),
                        &global.name_span,
                    ),
                    _ => continue,
                };
                out.push(Diagnostic {
                    severity: Severity::Warning,
                    code,
                    message,
                    span: Some(DiagnosticSpan::from_span(span, Some(filename.as_str()))),
                });
            }
        }
    };

    collect(
        &sem.liveness.dead_items,
        Code::DeadFunction,
        Code::DeadGlobal,
        "is never used",
    );

    // A test-only item is production dead code, but flagging it during a
    // `wado test` run — where the `test` blocks that reach it are the whole
    // point — would be noise. Report it only in non-test builds (`wado
    // compile` / `wado check`).
    if !in_test_run {
        collect(
            &sem.liveness.test_only_items,
            Code::TestOnlyFunction,
            Code::TestOnlyGlobal,
            "is only used by tests",
        );
    }

    out.extend(unused_import::unused_import_diagnostics(sem, lints));
    out.extend(unused_variable::unused_variable_diagnostics(sem, lints));
    out
}

/// The source line of a `use` binding `binding` to the module `specifier`
/// names, for an entry the toolchain writes itself.
pub fn use_declaration(binding: &str, specifier: &str) -> String {
    format!("use {binding} from {};\n", quoted(specifier))
}

/// What a compile of several of a package's files is for.
#[derive(Debug, Clone)]
pub enum PackageCompile {
    /// To judge the package as a whole, as [`compile_package`] does.
    Judged(PackageSources),
    /// To run the members' tests, as [`compile_tests`] does.
    Tests(PackageSources),
}

/// Source files of one package, for [`compile_package`] or [`compile_tests`].
/// Each member is a folded path relative to `root`, which is also its `use`
/// specifier.
#[derive(Debug, Clone)]
pub struct PackageSources {
    pub root: WadoPath,
    pub members: Vec<String>,
    /// The worlds the package gives a member: the manifest's, to the `lib`
    /// entry and each world's, and `core:kiln/generator` to a generator a
    /// clause names by path.
    pub given_worlds: BTreeMap<String, Vec<String>>,
}

impl PackageSources {
    /// The name of the module that imports every member.
    fn entry_name(&self) -> EntryName {
        let path = name::synthesized_module_path(self.root.as_str(), "package");
        EntryName::File(WadoPath::parse(&path).expect("a file under a folded root folds"))
    }

    fn entry_source(&self) -> String {
        self.members
            .iter()
            .map(|member| use_declaration("_", member))
            .collect()
    }

    /// The module `load`, this package's, made of each member.
    fn member_modules<'a>(&self, load: &'a loader::LoadResult) -> &'a [ModuleSource] {
        let members = load
            .imports
            .get(&load.entry_module_source)
            .map_or(&[][..], Vec::as_slice);
        assert_eq!(members.len(), self.members.len(), "one module per member");
        members
    }

    /// The modules each member's own compile would load, of those `load`, this
    /// package's, holds. An error where one program would not treat each member
    /// as that compile does: an impl that only some of them load would answer
    /// the others too.
    fn loaded_by_member<H: CompilerHost>(
        &self,
        load: &loader::LoadResult,
        logger: &Logger<'_, H>,
    ) -> Result<Vec<IndexSet<ModuleSource>>, Bail> {
        let next = |source: &ModuleSource| {
            let imports = load.imports.get(source);
            imports.into_iter().flatten().collect()
        };
        let loaded: Vec<IndexSet<ModuleSource>> = (self.member_modules(load).iter())
            .map(|member| reach(once(member), next))
            .collect();
        // The standard library's impls answer alike whoever loads them.
        for (source, module) in load
            .modules
            .iter()
            .filter(|(source, _)| source.is_program())
        {
            let loaders = loaded.iter().filter(|loads| loads.contains(source)).count();
            if (1..loaded.len()).contains(&loaders) && module.has_impl_between_others() {
                return Err(bail_with(
                    logger,
                    Code::UnsupportedFeature,
                    format!(
                        "`{source}` holds an impl of a trait and for a type it does not declare, \
                         so files that do not all load it cannot compile together"
                    ),
                ));
            }
        }
        Ok(loaded)
    }

    /// What `load`, this package's, makes its members: the entries, those given
    /// a world and those naming their own, and what they reach by `use`.
    fn scope(&self, load: &loader::LoadResult) -> PackageScope {
        let imports =
            |source: &ModuleSource| load.imports.get(source).map_or(&[][..], Vec::as_slice);
        let members = self.member_modules(load);
        let given: IndexMap<ModuleSource, Vec<String>> = (members.iter().zip(&self.members))
            .filter_map(|(source, path)| {
                Some((source.clone(), self.given_worlds.get(path)?.clone()))
            })
            .collect();
        let entries: IndexSet<ModuleSource> = members
            .iter()
            .filter(|source| given.contains_key(*source) || load.modules[*source].names_its_world())
            .cloned()
            .collect();
        let next = |source: &ModuleSource| imports(source).iter().collect();
        let production = reach(entries.iter(), next);
        let mut judged_apart: IndexMap<ModuleSource, IndexSet<String>> = IndexMap::default();
        for (member, worlds) in &given {
            for source in reach(once(member), next) {
                judged_apart
                    .entry(source)
                    .or_default()
                    .extend(worlds.iter().cloned());
            }
        }
        let judged_here = (entries.iter())
            .filter(|entry| !given.contains_key(*entry))
            .map(|entry| (entry.clone(), reach(once(entry), next)))
            .collect();
        PackageScope {
            members: members.to_vec(),
            given,
            entries,
            production,
            judged_apart,
            judged_here,
        }
    }

    /// The identity the package's load gives `member`.
    pub fn member_identity(&self, member: &str) -> String {
        module_path::resolve_local_identity(self.root.as_str(), None, member)
            .expect("the package's load reported a member it cannot name")
    }

    /// What a Kiln pipeline run with `member` as its entry calls it, where no
    /// compile of its own has named it.
    pub fn member_entry(&self, member: &str) -> EntryName {
        let identity = self.member_identity(member);
        EntryName::File(WadoPath::parse(&identity).expect("a member's identity is folded"))
    }

    /// Fold `index`, what a Kiln pipeline run with `member` as its entry
    /// produced, into `into`, keyed as the package's load names its modules.
    /// The run names `member` by `run_name` and every other module relative to
    /// `member`'s directory. Members run apart because two of them may generate
    /// one schema under different options, which one run rejects as a conflict.
    pub fn adopt_member_invocations(
        &self,
        member: &str,
        run_name: &EntryName,
        index: &kiln::InvocationIndex,
        into: &mut kiln::InvocationIndex,
    ) {
        let member_identity = self.member_identity(member);
        for (decl, from, uri) in index.entries() {
            let decl = if Some(decl) == run_name.text() {
                member_identity.clone()
            } else {
                module_path::resolve_local_identity(
                    self.root.as_str(),
                    Some(&member_identity),
                    decl,
                )
                .expect("a pipeline run names modules its load named")
            };
            into.insert(&decl, from, uri);
        }
    }
}

/// Compile every member of `package` as one program, under `options`. Its
/// entries' `pub` items are roots, what they reach is production code, and the
/// rest of the members are its tests. An entry given a world has a compile of
/// its own, which judges what it reaches, so there this compile reports only
/// the unused lints, which no single entry can decide.
pub async fn compile_package<H: CompilerHost>(
    host: &H,
    package: PackageSources,
    options: CompilerOptions,
) -> Result<CompileResult, CompileFailure> {
    compile_members(host, package, PackageCompile::Judged, options).await
}

/// Compile the members of `package` into one component that exports the tests
/// of each, under `options`, whose target is the test world. Each member is
/// judged as its own compile for the test world judges it.
/// [`test_export_member`](name::test_export_member) says whose a test is.
pub async fn compile_tests<H: CompilerHost>(
    host: &H,
    package: PackageSources,
    options: CompilerOptions,
) -> Result<CompileResult, CompileFailure> {
    compile_members(host, package, PackageCompile::Tests, options).await
}

async fn compile_members<H: CompilerHost>(
    host: &H,
    package: PackageSources,
    purpose: fn(PackageSources) -> PackageCompile,
    options: CompilerOptions,
) -> Result<CompileResult, CompileFailure> {
    let source = package.entry_source();
    let name = package.entry_name();
    let options = CompilerOptions {
        package: Some(purpose(package)),
        ..options
    };
    compile_with_options(&source, host, name, options).await
}

/// `from`, and every module `next` leads to from there.
pub(crate) fn reach<'a>(
    from: impl Iterator<Item = &'a ModuleSource>,
    next: impl Fn(&ModuleSource) -> Vec<&'a ModuleSource>,
) -> IndexSet<ModuleSource> {
    let mut reached = IndexSet::default();
    let mut work: Vec<&ModuleSource> = from.collect();
    while let Some(source) = work.pop() {
        if reached.insert(source.clone()) {
            work.extend(next(source));
        }
    }
    reached
}

/// The modules the source-level lints report in.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Lints {
    /// None: every lint is off.
    Off,
    /// The entry package's own modules, a `#![generated]` one aside. Its
    /// generator, not whoever compiles it, is the one who could fix it.
    #[default]
    Own,
    /// The entry package's own modules, `#![generated]` ones included, for a
    /// generator's author.
    Generated,
}

impl Lints {
    /// Whether a lint reports in `module`, loaded from `source`.
    pub(crate) fn reports_in(self, source: &ModuleSource, module: &ast::Module) -> bool {
        source.is_entry_package()
            && match self {
                Self::Off => false,
                Self::Own => !module.has_generated(),
                Self::Generated => true,
            }
    }

    /// The entries of `modules` a lint reports in.
    pub(crate) fn modules(
        self,
        modules: &IndexMap<ModuleSource, ast::Module>,
    ) -> impl Iterator<Item = (&ModuleSource, &ast::Module)> {
        modules
            .iter()
            .filter(move |(source, module)| self.reports_in(source, module))
    }
}

/// Every source-level lint, in the modules `lints` names. `unused` gates the
/// unused lints alone; the rest are waived by `allow` instead.
pub fn lint_diagnostics(
    sem: &semantics::Semantics,
    lints: Lints,
    unused: bool,
    in_test_run: bool,
) -> Vec<Diagnostic> {
    if lints == Lints::Off {
        return Vec::new();
    }
    let mut out = shadowing_diagnostics(sem, lints);
    out.extend(undecided_effect_diagnostics(sem, lints));
    out.extend(undeclared_effect_diagnostics(sem, lints));
    out.extend(self_by_value_diagnostics(sem, lints));
    out.extend(self_comparison_diagnostics(sem, lints));
    out.extend(constant_arithmetic_diagnostics(sem, lints));
    out.extend(hex_suffix_lookalike_diagnostics(sem, lints));
    out.extend(binding_free_let_else_diagnostics(sem, lints));
    out.extend(float_literal_pattern_diagnostics(sem, lints));
    out.extend(unused_must_use_diagnostics(sem, lints));
    // An unused verdict reads the absence of a use, which a partial snapshot
    // cannot tell from one its error left unrecorded.
    if unused && sem.is_complete() {
        out.extend(unused_diagnostics(sem, lints, in_test_run));
    }
    out
}

/// Source-level `ShadowedName` warnings: every binder the resolution pass found
/// taking a name that already reached a declaration or an enclosing binder.
fn shadowing_diagnostics(sem: &semantics::Semantics, lints: Lints) -> Vec<Diagnostic> {
    let Some(resolutions) = sem.resolutions() else {
        return Vec::new();
    };
    let defs = resolutions.defs();
    resolutions
        .shadowings()
        .iter()
        .filter(|s| lints.reports_in(&s.module, &sem.modules[&s.module]))
        .map(|shadowing| {
            let what = match shadowing.shadowed {
                Shadowed::Decl(def) => format!("the {} of the same name", defs.kind(def).label()),
                Shadowed::Binder => "a binding of the same name".to_string(),
            };
            Diagnostic {
                severity: Severity::Warning,
                code: Code::ShadowedName,
                message: format!(
                    "`{}` shadows {what}; rename it, or mark the binder \
                     `#[allow(shadowed_name)]` if that is deliberate",
                    shadowing.name
                ),
                span: Some(DiagnosticSpan::from_span(
                    &shadowing.span,
                    Some(shadowing.module.source_path().as_str()),
                )),
            }
        })
        .collect()
}

/// Source-level `UndecidedEffects` diagnostics: every trait head that says
/// nothing about the effects its impls may declare.
fn undecided_effect_diagnostics(sem: &semantics::Semantics, lints: Lints) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    for (src, module) in lints.modules(&sem.modules) {
        if inner_attrs_allow(&module.inner_attributes, lint::UNDECIDED_EFFECTS) {
            continue;
        }
        for item in &module.items {
            let Item::Trait(trait_decl) = item else {
                continue;
            };
            if !matches!(trait_decl.head, ast::TraitHead::Undecided)
                || attrs_allow(&trait_decl.attrs, lint::UNDECIDED_EFFECTS)
            {
                continue;
            }
            let severity = if trait_decl.visibility.is_public() {
                Severity::Warning
            } else {
                Severity::Info
            };
            out.push(Diagnostic {
                severity,
                code: Code::UndecidedEffects,
                message: format!(
                    "`{}` says nothing about the effects its impls may declare; \
                     write `with ()` to forbid them, `with _` to leave them to the impl, \
                     or `#[allow(undecided_effects)]` while deciding",
                    trait_decl.name
                ),
                span: Some(DiagnosticSpan::from_span(
                    &trait_decl.name_span,
                    Some(src.source_path().as_str()),
                )),
            });
        }
    }
    out
}

/// Source-level `UndeclaredEffects` warnings: every `#[ambient]` a program
/// writes. Hiding an effect from callers is provisionally the standard
/// library's alone, and a lint never reports there.
fn undeclared_effect_diagnostics(sem: &semantics::Semantics, lints: Lints) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    for (src, module) in lints.modules(&sem.modules) {
        if inner_attrs_allow(&module.inner_attributes, lint::UNDECLARED_EFFECTS) {
            continue;
        }
        let mut report =
            |enclosing: &[ast::Attribute], attrs: &[ast::Attribute], name: &str, whose: &str| {
                if attrs_allow(enclosing, lint::UNDECLARED_EFFECTS)
                    || attrs_allow(attrs, lint::UNDECLARED_EFFECTS)
                {
                    return;
                }
                for attr in attrs.iter().filter(|attr| attr.name == attribute::AMBIENT) {
                    let effects: Vec<&str> = attr.args.iter().map(ast::AttrArg::name).collect();
                    out.push(Diagnostic {
                        severity: Severity::Warning,
                        code: Code::UndeclaredEffects,
                        message: format!(
                            "`#[ambient]` hides `{}` from the {whose} of `{name}`, which only the \
                         standard library is meant to do for now; declare it with `with`, \
                         or mark it `#[allow(undeclared_effects)]` if that is deliberate",
                            effects.join("`, `"),
                        ),
                        span: Some(DiagnosticSpan::from_span(
                            &attr.span,
                            Some(src.source_path().as_str()),
                        )),
                    });
                }
            };
        for item in &module.items {
            let (enclosing, methods): (&[ast::Attribute], &[ast::Function]) = match item {
                Item::Function(func) => {
                    report(&[], &func.attrs, &func.name, "callers");
                    continue;
                }
                Item::Global(global) => {
                    report(&[], &global.attributes, &global.name, "readers");
                    continue;
                }
                Item::Impl(block) => (&block.attrs, &block.methods),
                Item::Trait(decl) => (&decl.attrs, &decl.methods),
                Item::Interface(decl) => (&decl.attrs, &decl.methods),
                Item::Resource(decl) => (&decl.attrs, &decl.methods),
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
                | Item::Error(_) => continue,
            };
            for method in methods {
                report(enclosing, &method.attrs, &method.name, "callers");
            }
        }
    }
    out
}

/// The interface FQ a `core:kiln/generator` component's synthesized world uses
/// for `generate` and its options record. A generator's
/// `generate` is grouped into this interface (it references the local `Options`
/// record), and the record type is registered under this FQ.
// TODO(kiln-abi-v3): derive from the generator package's own namespace/name so the
// published component's WIT carries a package-specific identity.
const KILN_GENERATOR_IMPL_FQ: &str = "kiln:generator/generator@0.1.0";

#[derive(Default)]
struct LibSurface {
    submodule_exports: Vec<world_registry::WorldExportInfo>,
    submodule_type_decls: Vec<(ModuleSource, ast::Item)>,
    submodule_interfaces: Vec<ast::InterfaceDecl>,
    /// Published beside the submodules' types, but declared outside them: what
    /// the `export use` adopts from another package or a generator, and each
    /// stdlib newtype the surface reaches.
    foreign_types: Vec<(ModuleSource, ast::Item)>,
}

impl LibSurface {
    /// Every type the component publishes beyond the entry module's own.
    fn published_type_decls(&self) -> impl Iterator<Item = &(ModuleSource, ast::Item)> {
        self.submodule_type_decls.iter().chain(&self.foreign_types)
    }

    fn published_type_decls_mut(&mut self) -> impl Iterator<Item = &mut (ModuleSource, ast::Item)> {
        self.submodule_type_decls
            .iter_mut()
            .chain(&mut self.foreign_types)
    }
}

/// Whether a build records what its exports demand of a consumer, as a
/// library does in its `org.wado-lang.demanded-imports` section.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Exports {
    Recorded,
    Unrecorded,
}

/// The functions a library exports, each with its module: every `export fn`
/// under its own name, in the entry module or another module of the package.
fn lib_export_functions<'a>(
    entry_source: &'a ModuleSource,
    modules: &'a hashmap::IndexMap<ModuleSource, ast::Module>,
) -> impl Iterator<Item = (&'a ModuleSource, &'a ast::Function)> {
    modules
        .iter()
        .filter(move |(source, _)| *source == entry_source || source.is_local())
        .flat_map(|(source, module)| {
            module.items.iter().filter_map(move |item| match item {
                Item::Function(func) if func.exports_own_name() => Some((source, func)),
                _ => None,
            })
        })
}

fn collect_lib_surface(
    entry_source: &ModuleSource,
    modules: &hashmap::IndexMap<ModuleSource, ast::Module>,
) -> LibSurface {
    let submodule_exports = lib_export_functions(entry_source, modules)
        .filter(|(source, _)| *source != entry_source)
        .map(|(source, func)| WorldExportInfo {
            name: func.name.clone(),
            is_async: func.is_async,
            params: func
                .params
                .iter()
                .map(|p| (p.name.clone(), p.ty.clone()))
                .collect(),
            return_type: func.return_type.clone(),
            from_interface_fq: None,
            reexport_origin: Some((source.clone(), func.name.clone())),
        })
        .collect();
    let mut submodule_type_decls = Vec::new();
    let mut submodule_interfaces = Vec::new();
    for (source, module) in modules {
        if source == entry_source || !source.is_local() {
            continue;
        }
        for item in &module.items {
            match item {
                // Only public interfaces reach the API: an effect a consumer
                // satisfies is public (it appears in an exported signature). A
                // private, internally-handled effect is excluded.
                Item::Interface(decl) if decl.visibility.is_public() => {
                    submodule_interfaces.push(decl.clone());
                }
                _ if item.publishable_type_decl().is_some() => {
                    submodule_type_decls.push((source.clone(), item.clone()));
                }
                _ => {}
            }
        }
    }
    LibSurface {
        submodule_exports,
        submodule_type_decls,
        submodule_interfaces,
        foreign_types: Vec::new(),
    }
}

/// Publish the types the package's `export use` adopts on `surface`, each
/// under the name the `export use` gives it: a type the surface already
/// carries is renamed where it stands, and any other joins it.
fn adopt_types(
    surface: &mut LibSurface,
    resolutions: &resolve::Resolutions,
    modules: &hashmap::IndexMap<ModuleSource, ast::Module>,
    entry_source: &ModuleSource,
) {
    let defs = resolutions.defs();
    for (def, published) in defs.adopted_by(entry_source) {
        let ast_id = defs.ast_id(def);
        let item = if let Some((_, item)) = surface
            .submodule_type_decls
            .iter_mut()
            .find(|(_, item)| item.id() == ast_id)
        {
            item
        } else {
            let source = defs.module(def);
            let item = modules[source]
                .items
                .iter()
                .find(|item| item.id() == ast_id)
                .expect("`export use` adopts a module-level declaration");
            surface.foreign_types.push((source.clone(), item.clone()));
            &mut surface.foreign_types.last_mut().expect("just pushed").1
        };
        *item
            .type_decl_name_mut()
            .expect("`export use` adopts a type") = published.to_string();
    }
}

/// The stdlib newtypes a library's surface names, at any depth. The library
/// publishes each as its own alias, as `wado wit` renders it: `ByteList`
/// crosses as `type byte-list = list<u8>`.
fn stdlib_newtypes_in_lib_surface(
    resolutions: &resolve::Resolutions,
    modules: &hashmap::IndexMap<ModuleSource, ast::Module>,
    entry: Option<&ast::Module>,
    surface: &LibSurface,
) -> Vec<(ModuleSource, ast::Item)> {
    let defs = resolutions.defs();
    let stdlib_newtypes: hashmap::IndexMap<DefId, (&ModuleSource, &Item)> = modules
        .iter()
        .filter(|(source, _)| source.is_core())
        .flat_map(|(source, module)| module.items.iter().map(move |item| (source, item)))
        .filter(|(_, item)| matches!(item, Item::Newtype(_)))
        .map(|(source, item)| (defs.def_at(item.id()), (source, item)))
        .collect();

    fn signature(f: &ast::Function) -> Vec<&ast::Type> {
        f.params
            .iter()
            .map(|p| &p.ty)
            .chain(f.return_type.as_ref())
            .collect()
    }
    let entry_items = entry.into_iter().flat_map(|module| &module.items);
    let mut pending: Vec<&ast::Type> = entry_items
        .chain(surface.published_type_decls().map(|(_, item)| item))
        .flat_map(|item| match item {
            Item::Function(f) if f.exports_own_name() => signature(f),
            Item::Interface(decl) => decl.methods.iter().flat_map(signature).collect(),
            _ => declared_member_types(item),
        })
        .chain(
            surface
                .submodule_exports
                .iter()
                .flat_map(|e| e.params.iter().map(|(_, ty)| ty).chain(&e.return_type)),
        )
        .chain(
            surface
                .submodule_interfaces
                .iter()
                .flat_map(|decl| decl.methods.iter().flat_map(signature)),
        )
        .collect();

    let published: hashmap::IndexSet<DefId> = surface
        .published_type_decls()
        .map(|(_, item)| defs.def_at(item.id()))
        .collect();
    let mut reached: hashmap::IndexMap<DefId, (ModuleSource, Item)> = hashmap::IndexMap::default();
    while let Some(ty) = pending.pop() {
        ty.for_each(&mut |ty| {
            if let ast::Type::Named(named) = ty
                && let Some(def) = resolutions.declared_if_walked(named.id)
                && let Some(&(source, item)) = stdlib_newtypes.get(&def)
                && !published.contains(&def)
                && !reached.contains_key(&def)
            {
                reached.insert(def, (source.clone(), item.clone()));
                pending.extend(declared_member_types(item));
            }
        });
    }
    reached.into_values().collect()
}

fn first_duplicate<'a>(names: impl IntoIterator<Item = &'a str>) -> Option<String> {
    let mut seen = hashmap::IndexSet::default();
    for name in names {
        if !seen.insert(name.to_string()) {
            return Some(name.to_string());
        }
    }
    None
}

/// Synthesize a `--lib` [`WorldInfo`] from the entry module's `export fn`
/// signatures, every one in the interface `fq` names, with parameter and return
/// types taken straight from the AST.
fn synthesize_lib_world_info(
    fq: &str,
    entry_module: &ast::Module,
    reexports: &[world_registry::WorldExportInfo],
) -> world_registry::WorldInfo {
    let mut exports: Vec<WorldExportInfo> = entry_module
        .items
        .iter()
        .filter_map(|item| match item {
            Item::Function(func) if func.exports_own_name() => Some(WorldExportInfo {
                name: func.name.clone(),
                is_async: func.is_async,
                params: func
                    .params
                    .iter()
                    .map(|p| (p.name.clone(), p.ty.clone()))
                    .collect(),
                return_type: func.return_type.clone(),
                from_interface_fq: None,
                reexport_origin: None,
            }),
            _ => None,
        })
        .collect();
    exports.extend(reexports.iter().cloned());

    // Always the interface, never bare world functions: a consumer imports a
    // package's default interface by bare name, so the exports keep one shape
    // whether or not a signature names a type.
    for export in &mut exports {
        export.from_interface_fq = Some(fq.to_string());
    }

    WorldInfo {
        fq_name: fq.to_string(),
        exports,
        imports: Vec::new(),
    }
}

/// Names each type a synthesized world's surface writes by the name the world
/// publishes it under, and answers the site with the world's interface or the
/// `#[cm(…)]` one it binds.
struct LibTypeBinder<'a> {
    resolutions: &'a resolve::Resolutions,
    registry: &'a CmInterfaceRegistry,
    interfaces: hashmap::IndexMap<DefId, String>,
    published_names: hashmap::IndexMap<DefId, String>,
}

impl<'a> LibTypeBinder<'a> {
    fn new<'m>(
        resolutions: &'a resolve::Resolutions,
        registry: &'a CmInterfaceRegistry,
        fq: &str,
        modules: &'m hashmap::IndexMap<ModuleSource, ast::Module>,
        published: impl Iterator<Item = &'m ast::Item>,
    ) -> Self {
        let defs = resolutions.defs();
        let published_names: hashmap::IndexMap<DefId, String> = published
            .map(|item| {
                let decl = item.type_decl().expect("a world publishes types");
                (defs.def_at(item.id()), decl.name.to_string())
            })
            .collect();
        let mut interfaces: hashmap::IndexMap<DefId, String> = published_names
            .keys()
            .map(|def| (*def, fq.to_string()))
            .collect();
        let items = modules.values().flat_map(|module| &module.items);
        for (def, source) in cm_bound_defs(items, defs) {
            interfaces.entry(def).or_insert(source);
        }
        Self {
            resolutions,
            registry,
            interfaces,
            published_names,
        }
    }

    fn bind_type(&self, ty: &mut ast::Type) -> Result<(), !> {
        bind_type_names(ty, self.resolutions, &mut |named, def| {
            if let Some(source) = self.interfaces.get(&def) {
                self.registry.set_source_interface(named.id, source.clone());
            }
            Ok(self.published_names.get(&def).cloned())
        })
    }

    fn bind_export(&self, export: &mut world_registry::WorldExportInfo) {
        let Ok(()) = export
            .params
            .iter_mut()
            .map(|(_, ty)| ty)
            .chain(export.return_type.as_mut())
            .try_for_each(|ty| self.bind_type(ty));
    }

    fn bind_item(&self, item: &mut ast::Item) {
        let Ok(()) = try_for_each_signed_type(item, &mut |_, ty| self.bind_type(ty));
    }

    fn bind_interface(&self, decl: &mut ast::InterfaceDecl) {
        let Ok(()) = try_for_each_operation_type(decl, &mut |_, ty| self.bind_type(ty));
    }
}

/// The types a library declaration carries: a struct's fields, a variant's
/// payloads, a newtype's base. What [`resource_in_lib_sig`] follows a name into.
fn declared_member_types(item: &ast::Item) -> Vec<&ast::Type> {
    match item {
        Item::Struct(s) => s.fields.iter().map(|f| &f.ty).collect(),
        Item::Variant(v) => v.cases.iter().filter_map(|c| c.payload.as_ref()).collect(),
        Item::Newtype(n) => vec![&n.ty],
        _ => Vec::new(),
    }
}

/// The first resource an exported library signature reaches, through the
/// declarations it names as well as the types it spells. Every Wado `resource`
/// binds one another interface owns, so the library's own instance type has no
/// export for the handle to point at.
fn resource_in_lib_sig<'a>(
    registry: &'a component_model::CmInterfaceRegistry,
    resolutions: &resolve::Resolutions,
    declared: &hashmap::IndexMap<ast::AstId, &ast::Item>,
    ty: &ast::Type,
    entered: &mut hashmap::IndexSet<ast::AstId>,
) -> Option<&'a str> {
    let mut follow =
        |t: &ast::Type| resource_in_lib_sig(registry, resolutions, declared, t, entered);
    match ty {
        Type::Generic(g) => g.args.iter().find_map(&mut follow),
        Type::Tuple(elems) => elems.iter().find_map(&mut follow),
        Type::Reference(inner) | Type::MutReference(inner) => follow(inner),
        Type::Named(named) => {
            if let Some(source) = registry.source_interface(named)
                && let Some(cm) = registry.get_resource_cm_name_by_source(&source, &named.name)
            {
                return Some(cm);
            }
            // Which declaration the name means, since two modules may each
            // write one and only the reference site says which is meant.
            let resolve::Resolution::Def(def) = resolutions.get(named.id) else {
                return None;
            };
            let item_id = resolutions.defs().ast_id(def);
            // A recursive declaration (`struct Node { next: Option<Node> }`)
            // reaches itself, and a second visit answers what the first did.
            if !entered.insert(item_id) {
                return None;
            }
            declared_member_types(declared.get(&item_id)?)
                .into_iter()
                .find_map(|t| resource_in_lib_sig(registry, resolutions, declared, t, entered))
        }
        _ => None,
    }
}

/// Select the allocator: tag the `#[allocator("<mode>")]` function matching the
/// chosen mode as the `realloc` export and clear the export from the others.
/// `None` picks the world's default (debug for test, freelist otherwise).
/// Shared by the compile and dump pipelines.
fn select_allocator<H: CompilerHost>(
    package: &mut Package,
    allocator: Option<String>,
    logger: &Logger<'_, H>,
) -> Result<(), Bail> {
    let allocator_tag = allocator.unwrap_or_else(|| {
        if package.is_test_world() {
            "debug".to_string()
        } else {
            "freelist".to_string()
        }
    });
    if let Some(alloc_module) = package.tir_modules.get_mut(&ModuleSource::allocator()) {
        let mut found = false;
        for func_rc in &alloc_module.functions {
            let mut func = func_rc.borrow_mut();
            if func.allocator_tag.as_deref() == Some(&*allocator_tag) {
                func.export_name = Some("realloc".to_string());
                found = true;
            } else if func.allocator_tag.is_some() {
                func.export_name = None;
            }
        }
        if !found {
            return Err(bail_with(
                logger,
                Code::UnsupportedFeature,
                format!("unknown allocator: `{allocator_tag}`"),
            ));
        }
    }
    Ok(())
}

/// Compile Wado source code with full options.
///
/// This is the main compilation entry point with all options. It runs the full compilation pipeline:
/// lexer -> parser -> binder -> loader -> analyzer -> elaborator -> lower -> optimize -> `tir_to_wir`
///
/// # Arguments
/// * `source` - The entry module source code
/// * `host` - `CompilerHost` for loading imported modules and emitting diagnostics
/// * `entry` - What the entry module is called, which its imports resolve against
/// * `options` - Compilation options including optimization level and target world
pub async fn compile_with_options<H: CompilerHost>(
    source: &str,
    host: &H,
    entry: impl Into<EntryName>,
    options: CompilerOptions,
) -> Result<CompileResult, CompileFailure> {
    let entry = entry.into();
    compile_erased(source, &ErasedHost::new(host), entry.text(), options).await
}

fn compile_erased<'a>(
    source: &'a str,
    host: &'a ErasedHost<'a>,
    filename: Option<&'a str>,
    options: CompilerOptions,
) -> LocalBoxFuture<'a, Result<CompileResult, CompileFailure>> {
    let developer = options.developer.clone();
    developer::scoped(
        &developer,
        filename,
        Box::pin(compile_body(source, host, filename, options)),
    )
}

async fn compile_body(
    source: &str,
    host: &ErasedHost<'_>,
    filename: Option<&str>,
    mut options: CompilerOptions,
) -> Result<CompileResult, CompileFailure> {
    let log_level = options.log_level.unwrap_or_default();
    let logger = Logger::new(host, log_level);
    let filename = filename.map(String::from);

    // === Phase 1: Load all modules ===
    // Loader performs: lex → parse → bind for each module, and preserves
    // the entry AST for tooling that takes it by value.
    let mut load_result = {
        let module_loader = loader::ModuleLoader::new(host, log_level)
            .with_invocations(options.invocations.clone());
        module_loader
            .load_all(source, filename.as_deref())
            .await
            .map_err(|e| {
                let _ = logger.error(e);
                // Parse failed — cannot determine TODO status
                CompileFailure {
                    is_todo_module: false,
                }
            })?
    };

    // Detect #![TODO] from the entry module AST (available after Phase 1)
    let is_todo_module = load_result.entry_ast.has_todo();

    // Provider pre-pass: an `import with { provider: "./p.wado" }` compiles `p`
    // on-demand into a component satisfying the dependency's guest-effect
    // imports, before effect-check (which discharges the requirement) and
    // codegen (which composes it). A provider build (`is_provider`) is
    // a leaf: skipping it there bounds the reentrant compile so a
    // provider-references-provider chain cannot recurse without limit.
    if !options.is_provider {
        match resolve_inline_providers(&mut load_result, host, &options, &logger).await {
            Ok(mut extra) => options.providers.append(&mut extra),
            Err(Bail) => return Err(CompileFailure { is_todo_module }),
        }
    }

    let dependencies = dependency_seed(&load_result, host, &options).await;
    compile_after_load(
        load_result,
        dependencies,
        options,
        &logger,
        filename,
        is_todo_module,
    )
    .map_err(|Bail| CompileFailure { is_todo_module })
}

/// The dependency snapshot a compile under `options` seeds from. A probed or
/// profiled compile marks what it reifies, which a snapshot built unmarked
/// would not.
async fn dependency_seed(
    load: &loader::LoadResult,
    host: &ErasedHost<'_>,
    options: &CompilerOptions,
) -> Option<Rc<semantics::Semantics>> {
    if options.coverage.is_some() || options.profile.is_some() {
        return None;
    }
    dependency_snapshot::dependency_snapshot(load, host).await
}

/// Compile each `with { provider: "./p.wado" }` directive into a provider
/// component satisfying its dependency's guest-effect imports. The provider's
/// `export fn`s are lowered into the imported interface, and the result is wired
/// `provider.export -> dependency.import` at codegen; a supplied provider also
/// discharges the reconstructed effect at effect-check.
async fn resolve_inline_providers(
    load_result: &mut loader::LoadResult,
    host: &ErasedHost<'_>,
    parent: &CompilerOptions,
    logger: &Logger<'_, ErasedHost<'_>>,
) -> Result<Vec<ProviderComponent>, Bail> {
    let entry_dir = entry_dir_of(Some(&load_result.entry_module_source));
    let mut providers = Vec::new();
    for ProviderDirective {
        src,
        prov_path,
        at,
        fq,
    } in accepted_provider_directives(load_result, logger)?
    {
        let report = |diagnostic: Diagnostic| {
            let _ = logger.error(diagnostic);
            Bail
        };
        let bail = |code: Code, message: String| {
            report(Diagnostic {
                severity: Severity::Error,
                code,
                message,
                span: Some(at.clone()),
            })
        };
        let bail_load = |error: LoadError| report(Diagnostic::from(error.at_path(at.clone())));
        let resolved =
            loader::resolve_relative_file(&src, &prov_path, &entry_dir).map_err(bail_load)?;
        let bytes = host
            .load_source(&resolved)
            .await
            .map_err(|e| bail_load(LoadError::reading(e, &prov_path)))?;
        let provider_src = String::from_utf8_lossy_owned(bytes);
        // Inherit the parent's compilation options so the provider is built the
        // same way (optimization, `-D` params, codegen flags, log level); only
        // the world is overridden, and `providers` stays empty (the
        // provider is a leaf — see the `is_provider` guard above).
        let opts = CompilerOptions {
            lib_world: Some(fq.clone()),
            is_provider: true,
            opt_level: parent.opt_level,
            opt: parent.opt.clone(),
            developer: parent.developer.clone(),
            log_level: parent.log_level,
            codegen_flags: parent.codegen_flags.clone(),
            params: parent.params.clone(),
            ..Default::default()
        };
        let result = compile_erased(&provider_src, host, Some(&resolved), opts)
            .await
            .map_err(|e| {
                bail(
                    Code::EffectHandlerInvalid,
                    format!("provider `{prov_path}` failed to compile: {e}"),
                )
            })?;
        providers.push(ProviderComponent {
            source: prov_path,
            import_fq: fq,
            bytes: result.wasm,
        });
    }
    Ok(providers)
}

/// A `with { provider: "./p.wado" }` directive, and the one guest-effect
/// interface its dependency imports, which the provider satisfies.
struct ProviderDirective {
    src: ModuleSource,
    prov_path: String,
    at: DiagnosticSpan,
    fq: String,
}

/// The provider directives of a program a build goes on with. Reports each
/// refused one, and bails if there was any.
fn accepted_provider_directives<H: CompilerHost>(
    load_result: &mut loader::LoadResult,
    logger: &Logger<'_, H>,
) -> Result<Vec<ProviderDirective>, Bail> {
    let (directives, refused) = provider_directives(load_result);
    if refused.is_empty() {
        return Ok(directives);
    }
    for error in refused {
        let _ = logger.error(error);
    }
    Err(Bail)
}

/// Every provider directive the loaded modules write that names a component
/// importing exactly one guest effect, and an error for each other one.
fn provider_directives(
    load_result: &mut loader::LoadResult,
) -> (Vec<ProviderDirective>, Vec<Diagnostic>) {
    let entry_source = load_result.entry_module_source.clone();
    let mut jobs: Vec<(ModuleSource, UseDecl, String, DiagnosticSpan)> = Vec::new();
    for (src, module) in &load_result.modules {
        for use_decl in module.use_decls() {
            if let Some((path, span)) = use_decl.attributes.as_ref().and_then(|a| a.provider_path())
            {
                let at = DiagnosticSpan::from_span(&span, Some(&src.source_path()));
                jobs.push((src.clone(), use_decl.clone(), path.to_string(), at));
            }
        }
    }

    let mut directives = Vec::new();
    let mut refused = Vec::new();
    for (src, use_decl, prov_path, at) in jobs {
        let mut refuse = |message: String| {
            refused.push(Diagnostic {
                severity: Severity::Error,
                code: Code::ImportAttrInvalid,
                message,
                span: Some(at.clone()),
            });
        };
        // Resolve against the loader's own interner so the `ModuleSource`'s
        // interned strings match the loaded binding module's key (identity, not
        // string, equality).
        let dep_source = loader::resolve_use_decl_source(
            &mut load_result.interner,
            &src,
            &use_decl,
            Some(&entry_source),
            &load_result.invocations,
        );
        let Some(dep_module) = dep_source.and_then(|s| load_result.modules.get(&s)) else {
            refuse(format!(
                "`provider` on `{}` names an import that is not a component",
                use_decl.source
            ));
            continue;
        };
        let guest_fqs: Vec<String> = module_host_leaf_imports(dep_module)
            .into_iter()
            .filter(|fq| !name::is_wasi_fq(fq))
            .collect();
        let fq = match guest_fqs.as_slice() {
            [fq] => fq.clone(),
            [] => {
                refuse(format!(
                    "`provider` on `{}`, which imports no guest effect to satisfy",
                    use_decl.source
                ));
                continue;
            }
            _ => {
                refuse(format!(
                    "`provider` on `{}` imports multiple guest effects ({}); a single \
                     provider file for several interfaces is not yet supported",
                    use_decl.source,
                    guest_fqs.join(", ")
                ));
                continue;
            }
        };
        directives.push(ProviderDirective {
            src,
            prov_path,
            at,
            fq,
        });
    }
    (directives, refused)
}

/// Run [`check_bodies`] and report what it finds. Every pipeline does so before
/// synthesis: a later phase assumes a program the checks passed. Under
/// [`Exports::Recorded`], answers the `wasi:*` interfaces the library's exports
/// hold.
fn check_effects_and_moves<H: CompilerHost>(
    sem: &mut semantics::Semantics,
    exports: Exports,
    lints: Lints,
    logger: &Logger<'_, H>,
) -> Result<Option<hashmap::IndexSet<String>>, Bail> {
    let _span = logger.span("effect-check");
    let library_exports: Option<Vec<_>> = (exports == Exports::Recorded)
        .then(|| lib_export_functions(&sem.entry_module_source, &sem.modules).collect());
    let found = check_bodies(sem, library_exports.as_deref(), lints, logger);
    sem.write_back_effect_rows(&found.rows);
    for warning in found.warnings {
        logger.warn_at(
            warning.code,
            warning.message,
            warning.span.expect("a scope has a span"),
        );
    }
    let had_error = !found.errors.is_empty();
    for error in found.errors {
        let _ = logger.error(error);
    }
    if had_error {
        return Err(Bail);
    }
    Ok(found.exported_host_interfaces)
}

/// Run the checks every pipeline runs before synthesis over an analyzed
/// program, for a caller that stops there. Reports each error to `host`, and
/// no lint.
pub fn check_analyzed<H: CompilerHost>(
    sem: &mut semantics::Semantics,
    host: &H,
) -> Result<(), Bail> {
    let logger = Logger::new(host, LogLevel::default());
    check_effects_and_moves(sem, Exports::Unrecorded, Lints::Off, &logger)?;
    Ok(())
}

/// Internal: run compilation phases after module loading.
fn compile_after_load<H: CompilerHost>(
    load_result: loader::LoadResult,
    dependencies: Option<Rc<semantics::Semantics>>,
    mut options: CompilerOptions,
    logger: &Logger<'_, H>,
    filename: Option<String>,
    is_todo_module: bool,
) -> Result<CompileResult, Bail> {
    let providers = std::mem::take(&mut options.providers);
    let retain_wir = options.retain_wir;
    let provided_import_fqs = providers.iter().map(|p| p.import_fq.clone()).collect();
    let member_modules = match &options.package {
        Some(PackageCompile::Tests(package)) => package
            .loaded_by_member(&load_result, logger)?
            .iter()
            .map(|loaded| {
                let local = loaded.iter().filter(|source| source.is_local());
                local.map(ModuleSource::source_path).collect()
            })
            .collect(),
        Some(PackageCompile::Judged(_)) | None => Vec::new(),
    };
    let Built {
        nir,
        wir_package,
        entry_ast,
        wit_emit_snapshot,
        kiln_options_descriptor,
        marked_regions,
    } = build_after_load(
        load_result,
        dependencies,
        options,
        provided_import_fqs,
        logger,
        filename,
        None,
        CheckedMarks::All,
    )?
    .built();

    // === Phase 14: Emit Wasm (WirPackage → Wasm component bytes) ===
    let wasm = {
        let _span = logger.span("codegen");
        match codegen::emit_wasm(&nir, &wir_package, &providers) {
            Ok(wasm) => wasm,
            Err(EmitFailure::Invalid(invalid)) => {
                panic_on_invalid_artifact(logger.host(), &invalid)
            }
            Err(EmitFailure::Provider(mismatch)) => {
                // TODO: room for improvement: this reports without a position.
                // Pointing at the provider path in the `use` needs
                // `ProviderComponent` to carry that path's span.
                return Err(bail_with(
                    logger,
                    Code::EffectHandlerInvalid,
                    format!(
                        "provider `{}` does not implement `{}`: {}",
                        mismatch.provider, mismatch.import_fq, mismatch.reason
                    ),
                ));
            }
        }
    };

    Ok(CompileResult {
        wasm,
        module: entry_ast,
        wir_package: retain_wir.then_some(wir_package),
        is_todo_module,
        wit_emit_snapshot,
        kiln_options_descriptor,
        marked_regions,
        member_modules,
    })
}

/// What the pipeline makes of a loaded program short of its bytes.
struct Built {
    nir: nir_package::NirPackage,
    wir_package: wir::WirPackage,
    entry_ast: ast::Module,
    wit_emit_snapshot: Option<wit_emit::WitEmitSnapshot>,
    kiln_options_descriptor: Option<kiln::OptionsDescriptor>,
    marked_regions: Vec<String>,
}

/// The views of the analysis that `dump` reports, taken before the pipeline
/// consumes it.
struct AnalysisViews {
    symbols: symbol::SymbolTable,
    entry_module_source: ModuleSource,
    /// `None` where the analysis is incomplete.
    tir_modules: Option<IndexMap<ModuleSource, tir::TirModule>>,
    assert_plan_text: Option<String>,
    coverage_plan_text: Option<String>,
}

/// What `dump` records of a compile as it passes each view.
#[derive(Default)]
struct DumpViews {
    /// The pattern naming the functions whose inlining decisions to record.
    inline_decisions: Option<String>,
    analysis: Option<AnalysisViews>,
    monomorphized_tir_text: Option<String>,
    lowered_nir_text: Option<String>,
    inline_decisions_text: Option<String>,
    lean: Option<Result<String, lean::LeanErrors>>,
}

/// Run the pipeline from a loaded program through optimized WIR: the program
/// `compile` emits and `dump` shows, built once for both. `provided_import_fqs`
/// are the imports a provider supplies, which the effect check discharges.
fn build_after_load<H: CompilerHost>(
    load_result: loader::LoadResult,
    dependencies: Option<Rc<semantics::Semantics>>,
    options: CompilerOptions,
    provided_import_fqs: IndexSet<String>,
    logger: &Logger<'_, H>,
    filename: Option<String>,
    mut views: Option<&mut DumpViews>,
    checked_marks: CheckedMarks<'_>,
) -> Result<Pipeline, Bail> {
    let module_name = filename.unwrap_or_else(|| "module".to_string());
    // Kept for attributing optimizer remarks to the entry file; `module_name`
    // itself is moved into the `Package` before remarks are emitted.
    let entry_filename = module_name.clone();
    let implicit_modules = load_result.implicit_modules.clone();
    let entry_ast = load_result.entry_ast.clone();
    let mut load_result = load_result;

    let is_test_world = options.target_world.as_deref() == Some(TEST_WORLD);
    assert!(
        options.coverage.is_none() || is_test_world,
        "coverage instruments the test world only"
    );
    let codegen_flags = parse_codegen_flags(
        &options.codegen_flags,
        options.opt_level,
        is_test_world,
        logger,
    )?;
    let remarks_logged = logger.would_log(compiler_host::Severity::Info);
    let reverify = (remarks_logged
        && codegen_flags.contract_checks
        && matches!(checked_marks, CheckedMarks::All))
    .then(|| Reverify {
        load_result: load_result.clone(),
        dependencies: dependencies.clone(),
        options: options.clone(),
        provided_import_fqs: provided_import_fqs.clone(),
        filename: entry_filename.clone(),
    });

    // === Phase 1a: Kiln `Request<T>` adapter rewrite ===
    kiln::request_adapter::inject_kiln_request_adapter(
        options.target_world.as_deref(),
        &load_result.entry_module_source,
        &mut load_result.modules,
        &mut load_result.cm_source_interfaces,
        logger.host(),
    );

    // Save wasm asset bytes before `semantics_with_logger` consumes the
    // `LoadResult`. They flow through the package to codegen below.
    let wasm_assets = load_result.wasm_assets.clone();

    // === Phases 2 + 6a + 6b: Analyze + Annotate + Lower TIR ===
    // `semantics_with_logger` always returns a `Semantics`, carrying the
    // `TirModule`s the batch compiler needs plus LSP's use→def map. Batch
    // compilation refuses to continue on an incomplete one — the downstream
    // phases assume populated `state` / `tir_modules` — and its diagnostics have
    // already reached the host.
    let test_members = match &options.package {
        Some(PackageCompile::Tests(package)) => package.member_modules(&load_result).to_vec(),
        Some(PackageCompile::Judged(_)) | None => Vec::new(),
    };
    let liveness_scope = match &options.package {
        Some(PackageCompile::Judged(package)) => {
            let scope = package.scope(&load_result);
            logger
                .defer_to_other_compiles(scope.judged_apart.keys().map(ModuleSource::source_path));
            LivenessScope::Package(Box::new(scope))
        }
        Some(PackageCompile::Tests(_)) | None if is_test_world => LivenessScope::TestRun,
        Some(PackageCompile::Tests(_)) | None => LivenessScope::Compilation,
    };
    let mut sem = semantics::semantics_with_logger(
        load_result,
        logger,
        options.coverage,
        options
            .profile
            .as_deref()
            .filter(|_| codegen_flags.pgo.applies())
            .map(|profile| profile.applied(options.opt.profile_thresholds())),
        &liveness_scope,
        dependencies,
        &provided_import_fqs,
    );
    if let Some(views) = views.as_deref_mut() {
        views.analysis = Some(AnalysisViews {
            symbols: sem.symbols.clone(),
            entry_module_source: sem.entry_module_source.clone(),
            tir_modules: sem
                .is_complete()
                .then(|| snapshot_tir_modules(&sem.tir_modules)),
            assert_plan_text: sem.assert_plan_text(),
            coverage_plan_text: sem.coverage_plan_text(),
        });
    }
    if !sem.is_complete() {
        return Err(Bail);
    }
    let marked_regions = sem.marked_regions().to_vec();

    // Clone the WIT subset before `sem` is destructured into codegen (issue
    // #1654), so it survives the move. Its CM registry is replaced once the
    // `--lib` registrations below complete it; `is_complete()` guarantees the
    // registries are built.
    let mut wit_emit_snapshot = options.embed_wit_contract.as_ref().map(|contract| {
        wit_emit::WitEmitSnapshot::new(
            snapshot_tir_modules(&sem.tir_modules),
            sem.types.clone(),
            sem.cm_interface_registry_arc()
                .expect("cm_interface_registry present when is_complete"),
            sem.world_registry_arc()
                .expect("world_registry present when is_complete"),
            contract.clone(),
            sem.export_mappings.clone(),
            sem.published_names().clone(),
        )
    });

    let wado_host = if is_test_world {
        Some(WadoHost::Toolchain)
    } else {
        options.wado_host
    };
    let unportable = if options.analysis_only {
        unportable_import::UnportableSites::default()
    } else {
        unportable_import::unportable_import_sites(&sem, options.lints, wado_host)
    };
    // A package check compiles for the test world too, but its tests are not
    // what decides production code there: its entries are.
    let in_test_run = matches!(liveness_scope, LivenessScope::TestRun);
    for diag in lint_diagnostics(&sem, options.lints, options.unused_diagnostics, in_test_run) {
        // A lint carries the severity it words itself at, so an info is not
        // raised to a warning on the way out.
        match (diag.severity, diag.span) {
            (Severity::Info, Some(span)) => logger.info_at(diag.code, diag.message, span),
            (_, Some(span)) => logger.warn_at(diag.code, diag.message, span),
            (_, None) => logger.warn(diag.code, diag.message),
        }
    }
    let [stale_reference, lent_write] = [
        (lint::STALE_REFERENCE, Code::StaleReference),
        (lint::LENT_WRITE, Code::LentWrite),
    ]
    .map(|(name, code)| InstanceLint::collect(&sem, options.lints, name, code));

    let is_kiln_generator = match (options.target_world.as_deref(), sem.world_registry()) {
        (Some(tw), Some(reg)) => reg.is_generator_world(tw),
        _ => false,
    };

    // === Phase 6a: World conformance ===
    let entries: Vec<JudgedEntry> = match &liveness_scope {
        LivenessScope::Package(package) => (package.judged_here.iter())
            .map(|(source, reach)| JudgedEntry {
                source: source.clone(),
                given: Vec::new(),
                reach: reach.clone(),
            })
            .collect(),
        LivenessScope::Compilation | LivenessScope::TestRun => {
            let world = (options.lib_world.as_deref())
                .or(options.target_world.as_deref())
                .unwrap_or(DEFAULT_WORLD);
            vec![JudgedEntry {
                source: sem.entry_module_source.clone(),
                given: (world != TEST_WORLD)
                    .then(|| world.to_string())
                    .into_iter()
                    .collect(),
                reach: sem.tir_modules.keys().cloned().collect(),
            }]
        }
    };
    // Conformance flattens signature types, which only a representable one
    // survives.
    let conforms = match validate_boundary_signatures(&sem.tir_modules) {
        Ok(()) => world_conformance::check_world_conformance(&sem, &entries, logger),
        Err(error) => {
            bail_with_synthesis(logger, vec![error]);
            false
        }
    };

    let import_bounds = world_conformance::import_bounds(&sem, &entries);

    // === Phase 6b: Effect, Purity and Move Checks ===
    let exported_host_interfaces = check_effects_and_moves(
        &mut sem,
        if options.lib_world.is_some() && !is_kiln_generator {
            Exports::Recorded
        } else {
            Exports::Unrecorded
        },
        options.lints,
        logger,
    )?;
    if !conforms {
        return Err(Bail);
    }

    // === Phase 6c: Kiln `Options` descriptor extraction ===
    // An `Options` no descriptor describes fails here: no options table could
    // be validated against it, so the generator would trap on a missing field.
    let kiln_options_descriptor = if is_kiln_generator {
        let (descriptor, mut diags) =
            match kiln::extract_options_descriptor(&sem, &sem.entry_module_source) {
                Ok(d) => (Some(d), Vec::new()),
                Err(diags) => (None, diags),
            };
        diags.extend(kiln::check_probe(&sem, &sem.entry_module_source));
        if !diags.is_empty() {
            for d in diags {
                logger.host().emit_diagnostic(d);
            }
            return Err(Bail);
        }
        descriptor
    } else {
        None
    };

    // Synthesize a world from the entry module's `export fn` signatures — for
    // `--lib`, and for a kiln generator target, whose
    // `generate` carries its typed options via the same raw-Wado-type path.
    // Done before `sem.modules` is dropped by the destructure below.
    let synth_world_fq: Option<String> = options
        .lib_world
        .clone()
        .or_else(|| is_kiln_generator.then(|| KILN_GENERATOR_IMPL_FQ.to_string()));
    // Captured here (owned) so it outlives the `sem` destructure below and can
    // be registered into the CM interface registry. A kiln generator keeps only
    // the types: its world is `generate`, but that record's fields may name a
    // type the generator shares with its own library, in another module.
    let mut lib_surface = match (options.lib_world.is_some(), is_kiln_generator) {
        (true, _) => collect_lib_surface(&sem.entry_module_source, &sem.modules),
        (false, true) => LibSurface {
            submodule_type_decls: collect_lib_surface(&sem.entry_module_source, &sem.modules)
                .submodule_type_decls,
            ..LibSurface::default()
        },
        (false, false) => LibSurface::default(),
    };
    if synth_world_fq.is_some() {
        let resolutions = sem
            .resolutions()
            .expect("a complete analysis has resolutions");
        adopt_types(
            &mut lib_surface,
            resolutions,
            &sem.modules,
            &sem.entry_module_source,
        );
        let stdlib_newtypes = stdlib_newtypes_in_lib_surface(
            resolutions,
            &sem.modules,
            sem.modules.get(&sem.entry_module_source),
            &lib_surface,
        );
        lib_surface.foreign_types.extend(stdlib_newtypes);
    }

    let entry_type_names: Vec<String> = sem
        .modules
        .get(&sem.entry_module_source)
        .map(|m| {
            m.items
                .iter()
                .filter_map(ast::Item::publishable_type_decl)
                .map(|decl| decl.name.to_string())
                .collect()
        })
        .unwrap_or_default();

    // A data-model library exposes public types with no `export fn`; those types
    // are its component surface. `submodule_type_decls` answers a wider question
    // — what the CM interface publishes, `internal` included — so the library
    // API is asked for separately here, of every module.
    let is_public_type_decl = |item: &ast::Item| {
        item.type_decl().is_some() && item.visibility().is_some_and(ast::Visibility::is_public)
    };
    let lib_has_public_type = lib_surface
        .submodule_type_decls
        .iter()
        .any(|(_, item)| is_public_type_decl(item))
        || sem
            .modules
            .get(&sem.entry_module_source)
            .is_some_and(|m| m.items.iter().any(is_public_type_decl));

    // Every published type reaches the registry under one interface FQ, which
    // registers each name once, so the check belongs to whoever synthesizes a
    // world rather than to `--lib` alone.
    if synth_world_fq.is_some() {
        let entry_named = entry_type_names
            .iter()
            .map(|name| (name.clone(), sem.entry_module_source.to_string()));
        let all_named: Vec<(String, String)> = entry_named
            .chain(
                lib_surface
                    .published_type_decls()
                    .filter_map(|(source, item)| {
                        Some((item.type_decl()?.name.to_string(), source.to_string()))
                    }),
            )
            .collect();
        if let Some(dup) = first_duplicate(all_named.iter().map(|(name, _)| name.as_str())) {
            let mut modules: Vec<&str> = all_named
                .iter()
                .filter(|(name, _)| *name == dup)
                .map(|(_, source)| source.as_str())
                .collect();
            modules.dedup();
            return Err(bail_with(
                logger,
                Code::DuplicateDefinition,
                format!(
                    "type `{dup}` is defined in {}; the types a component \
                     publishes must have distinct names, and every type but a \
                     file-private one is published",
                    modules.join(" and "),
                ),
            ));
        }
    }

    // The synthesized world's surface, with every type it writes named by its
    // declaration; owned, so it outlives the `sem` destructure below.
    let lib_analysis = synth_world_fq
        .as_ref()
        .zip(sem.cm_interface_registry())
        .map(|(fq, registry)| {
            let resolutions = sem
                .resolutions()
                .expect("an analysis with a CM registry has resolutions");
            (fq, registry, resolutions)
        });
    let lib_entry_module = lib_analysis.and_then(|(fq, registry, resolutions)| {
        let entry = sem.modules.get(&sem.entry_module_source);
        let published = entry
            .into_iter()
            .flat_map(|module| &module.items)
            .filter(|item| item.publishable_type_decl().is_some())
            .chain(lib_surface.published_type_decls().map(|(_, item)| item));
        let binder = LibTypeBinder::new(resolutions, registry, fq, &sem.modules, published);
        let mut entry = entry.cloned();
        for item in entry.iter_mut().flat_map(|module| &mut module.items) {
            binder.bind_item(item);
        }
        for (_, item) in lib_surface.published_type_decls_mut() {
            binder.bind_item(item);
        }
        for export in &mut lib_surface.submodule_exports {
            binder.bind_export(export);
        }
        for decl in &mut lib_surface.submodule_interfaces {
            binder.bind_interface(decl);
        }
        entry
    });

    let mut lib_world_info = synth_world_fq
        .as_ref()
        .zip(lib_entry_module.as_ref())
        .map(|(fq, entry)| synthesize_lib_world_info(fq, entry, &lib_surface.submodule_exports));

    if options.lib_world.is_some()
        && let Some(world) = lib_world_info.as_ref()
        && let Some(dup) = first_duplicate(world.exports.iter().map(|e| e.name.as_str()))
    {
        return Err(bail_with(
            logger,
            Code::DuplicateDefinition,
            format!(
                "library exports two functions named `{dup}`; a library's \
                 `export fn`s must have distinct names"
            ),
        ));
    }

    if is_kiln_generator && let Some(world) = lib_world_info.as_mut() {
        // `generate` and the optional `probe` are the generator world's
        // contract; a helper `export fn` beside them is not a world export and
        // must not be force-routed through the async binding below.
        world
            .exports
            .retain(|e| e.name == "generate" || e.name == "probe");
        for export in &mut world.exports {
            // `generate` returns `Result<_, _>` and must lift via `task.return`
            // (the result binding handles nested records/lists); the canon's
            // async-ness follows `is_async` (`sync_lift = !is_async`), so force
            // it — the user writes `fn generate`, not `async fn`.
            export.is_async = true;
        }
    }

    // A `--lib` with neither an `export fn` nor a public type exports nothing —
    // almost always a facade that forgot `export`. Reject it rather than emit an
    // empty library. A data-model library (only public types) is valid and kept.
    if !options.analysis_only
        && options.lib_world.is_some()
        && let Some(world) = lib_world_info.as_ref()
        && world.exports.is_empty()
        && !lib_has_public_type
    {
        return Err(bail_with(
            logger,
            Code::CodegenError,
            "a library (`--lib`) exports nothing; mark at least one function \
             `export fn` so the component has a public API"
                .to_string(),
        ));
    }

    // A library's exported signature cannot carry a resource handle: every Wado
    // `resource` binds one another interface owns, so the library's own
    // instance type has no export for it to point at. The emitter reaches that
    // missing entry and panics, so the refusal has to land here.
    if options.lib_world.is_some()
        && let Some(world) = lib_world_info.as_ref()
    {
        let (_, registry, resolutions) =
            lib_analysis.expect("a synthesized world comes from the library analysis");
        let declared: hashmap::IndexMap<ast::AstId, &ast::Item> = sem
            .modules
            .iter()
            .flat_map(|(_, module)| &module.items)
            .filter(|item| item.type_decl().is_some())
            .map(|item| (item.id(), item))
            .collect();
        let mut refused = false;
        for export in &world.exports {
            let types = export
                .params
                .iter()
                .map(|(_, ty)| ty)
                .chain(export.return_type.as_ref());
            for ty in types {
                let mut entered = hashmap::IndexSet::default();
                if let Some(name) =
                    resource_in_lib_sig(registry, resolutions, &declared, ty, &mut entered)
                {
                    refused = true;
                    report_without_span(
                        logger,
                        Code::CodegenError,
                        format!(
                            "`export fn {}` reaches the resource `{name}`, which another \
                             interface owns; a library's public API cannot carry a resource handle",
                            export.name
                        ),
                    );
                }
            }
        }
        if refused {
            return Err(Bail);
        }
    }

    // Owned: `sem` is taken apart below.
    let destructuring_fallbacks = if remarks_logged {
        let fallbacks = sem.destructuring_fallbacks().into_iter();
        fallbacks
            .map(|(site, fallback)| (site, fallback.clone()))
            .collect()
    } else {
        IndexMap::default()
    };
    let semantics::Semantics {
        entry_module_source,
        export_mappings,
        symbols,
        state,
        tir_modules,
        interner,
        coverage,
        space_modules,
        marks,
        modules,
        types,
        fact_homes,
        liveness,
        ..
    } = sem;
    // A partly moved `sem` keeps its other fields to the end of the compile,
    // so the ASTs and the elaborator's tables would sit through the peak.
    drop((modules, types, fact_homes, liveness));

    // `is_complete()` was checked above, so the full pipeline ran and `state`
    // is populated.
    let state = state.expect("elaborator state present when is_complete");

    let (mut tysys, world_registry) = state.into_parts();

    // For `--lib`, augment the shared stdlib CM registry with the package's own
    // named types. `Arc::make_mut` copies-on-write — the stdlib snapshot still
    // holds a reference — so the shared copy is never mutated; only this
    // compilation's registry gains the local types.
    if let (Some(fq), Some(entry)) = (synth_world_fq.as_ref(), lib_entry_module.as_ref()) {
        let registry = Arc::make_mut(&mut tysys.cm_interface_registry);
        registry.register_lib_local_decls(entry, fq, entry_module_source.clone());
        // Submodule-defined types reachable through the facade's exports.
        registry.register_lib_local_items(
            lib_surface.published_type_decls(),
            fq,
            &tysys.resolutions,
        );
        // Guest effect interfaces left unhandled at the boundary become CM
        // imports the consumer satisfies — from the entry module and every
        // submodule, since a library spreads its effects (like its types).
        let mut guest_interfaces: Vec<&ast::InterfaceDecl> = entry
            .items
            .iter()
            .filter_map(|item| match item {
                ast::Item::Interface(decl) => Some(decl),
                _ => None,
            })
            .collect();
        guest_interfaces.extend(lib_surface.submodule_interfaces.iter());
        if let Err(msg) = registry.register_lib_guest_effect_imports(&guest_interfaces, fq) {
            return Err(bail_with(logger, Code::DuplicateDefinition, msg));
        }
        // The component imports and exports what these registered, so its
        // WIT reads them too.
        if let Some(snapshot) = &mut wit_emit_snapshot {
            snapshot.set_cm_interface_registry(Arc::clone(&tysys.cm_interface_registry));
        }
    }

    // `BuiltinRegistry` implements `Clone`, so where the `Rc` is shared the
    // fallback is sound but quietly deep-copies: the debug-assert catches the
    // leak before that happens.
    debug_assert_eq!(
        std::rc::Rc::strong_count(&tysys.builtin_registry),
        1,
        "Package::new must be the unique `Rc<BuiltinRegistry>` owner; a \
         leftover per-module clone would silently fall back to a deep clone"
    );
    let builtin_registry =
        std::rc::Rc::try_unwrap(tysys.builtin_registry).unwrap_or_else(|rc| (*rc).clone());
    let package = Package::new(
        entry_module_source,
        tir_modules,
        symbols,
        tysys.trait_env,
        implicit_modules,
        module_name,
        tysys.cm_interface_registry,
        world_registry,
        builtin_registry,
        interner,
    );

    // Apply options to package (must be before synthesis)
    let mut package = package;
    package.export_mappings = export_mappings;
    if let Some(world) = &options.target_world {
        package.target_world.clone_from(world);
    }
    // The synthesized world is carried owned on the package (the static
    // registry cannot hold a per-package world). `--lib` also overrides the
    // target world FQ; a kiln generator keeps `core:kiln/generator` as its
    // target (the import-refusal check, provider, and descriptor extraction
    // all key on it) while still routing `generate` through the lib
    // param-types path via `is_lib_world()`.
    if let Some(lib_world) = lib_world_info {
        if !is_kiln_generator {
            package.target_world.clone_from(&lib_world.fq_name);
        }
        package.lib_world_info = Some(lib_world);
    }
    // A library's consumer demands only what its exports hold.
    package.demanded_imports_section = exported_host_interfaces
        .map(|fqs| demanded_imports::encode(fqs.iter().map(String::as_str)));
    package.skip_validation = options.skip_validation;
    package.coverage_section = coverage.map(|map| map.encode());
    package.test_selection = options.test_selection;
    package.test_members = test_members;
    package.wasm_assets = wasm_assets;
    package.codegen_flags = codegen_flags;
    package.heat_map = marks.map(pgo::MarkMap::into_heat_map).unwrap_or_default();
    package.provided_import_fqs = provided_import_fqs;

    select_allocator(&mut package, options.allocator, logger)?;

    // Validate target world (test and library worlds are handled specially,
    // not in the static registry)
    if !package.is_test_world()
        && !package.is_lib_world()
        && package.world_registry.get(&package.target_world).is_none()
    {
        return Err(bail_with(
            logger,
            Code::UnsupportedFeature,
            format!("unknown target world: `{}`", package.target_world),
        ));
    }

    // Validate that every required `CompilerItem` was registered by the
    // elaborator. A missing required item is a stdlib bug — every Wado-side
    // declaration that anchors a compiler item must carry the matching
    // `#[compiler_item("...")]` attribute. Surfacing it here means the
    // failure happens at compile time with a clear message, not at the
    // first synthesis call that reaches for the unregistered item.
    {
        let module = package
            .tir_modules
            .values()
            .next()
            .expect("Package always has at least one TIR module after semantics");
        let missing = module
            .type_table
            .borrow()
            .compiler_items()
            .missing_required(is_kiln_generator);
        if !missing.is_empty() {
            for item in &missing {
                report_without_span(
                    logger,
                    Code::CompilerItemAttr,
                    format!(
                        "required compiler item `{name}` is not registered; \
                         the stdlib must declare a `#[compiler_item(\"{name}\")]` \
                         attribute on the matching {kind} for target world `{world}`",
                        name = item.attr_name(),
                        kind = item.expected_kind(),
                        world = package.target_world,
                    ),
                );
            }
            return Err(Bail);
        }
    }

    // === Phase 8: Synthesis (Package -> Package) ===
    let package = {
        let _span = logger.span("synthesis");
        synthesis::synthesize(package).map_err(|error| bail_with_synthesis(logger, error))?
    };

    // === Phase 8d: Link (Package → FlatPackage) ===
    let mut flat = {
        let _span = logger.span("link");
        link::link(package)
    };

    // Rejected here rather than at emit, where the split leaves a call to a
    // function the separated module never holds.
    let calls_out = calls_out_of_wasm_modules(&flat);
    for (module, diagnostic) in &calls_out {
        let _ = logger.error_in(module, diagnostic.clone());
    }
    if !calls_out.is_empty() {
        return Err(Bail);
    }
    if let Some(name) = flat.wasm_module_sources.get(&flat.entry_module_source) {
        let _ = logger.error_in(
            &flat.entry_module_source,
            compiler_host::Diagnostic {
                severity: compiler_host::Severity::Error,
                code: compiler_host::Code::UnsupportedFeature,
                message: format!(
                    "the entry module declares `#![wasm_module({name:?})]`, so its code is \
                     emitted into the separate core module `{name}` — it cannot itself be \
                     the entry point of a component"
                ),
                span: entry_ast.wasm_module_attribute().map(|attribute| {
                    compiler_host::DiagnosticSpan::from_span(&attribute.span, None)
                }),
            },
        );
        return Err(Bail);
    }

    // === Phase 8e: Resolve compile-time parameters (`#[param]`) ===
    // After symbol resolution (so types are known and all globals are
    // flattened for flat-namespace unknown-`-D` detection) and before
    // monomorphize/lower (so a rewritten scalar initializer is eligible for
    // Constant Global Promotion). See `wep-2026-04-26-compile-time-params.md`.
    {
        let _span = logger.span("param-resolution");
        param_resolution::resolve_params(&mut flat, &options.params, &entry_filename, logger)?;
    }

    // === Phase 9: Monomorphize (FlatPackage → FlatPackage) ===
    let judged_whole: IndexSet<ModuleSource> = (flat.functions.iter())
        .map(|func| func.borrow().module_source.clone())
        .filter(|source| liveness_scope.judges_whole(source, &flat.entry_module_source))
        .collect();
    let param_roles = ParamRoles::of(&flat);
    let instantiated = {
        let _span = logger.span("monomorphize");
        lower::contract_checks::check_marked_calls(&mut flat, checked_marks.only());
        synthesis::cm_binding::reject_template_payloads(&flat)
            .map_err(|error| bail_with_synthesis(logger, vec![error]))?;
        let mut mono = monomorphize(&mut flat, &options.lean_roots, judged_whole.clone());
        refuse_instances(mono.refused_templates(), logger)?;
        #[cfg(debug_assertions)]
        link::assert_no_stub_shadowing(&flat.functions, "monomorphize");
        bind_monomorphized(&mut flat, &mut mono, logger)?;
        refuse_instances(mono.outranked_disagreement(&flat), logger)?;
        let instantiated = mono.finish(&mut flat);
        synthesis::traits::synthesize_monomorphized_fn_inspect_stubs(&mut flat);
        // Once every instance of `entry_index` names the entry type it was
        // reached at, through a generic caller or not.
        synthesis::worker_entries::synthesize_worker_entries(&mut flat);
        instantiated
    };

    // The last of monomorphization: each instance's literal patterns, judged
    // before erasure would let a newtype instance pass as its base.
    lower_instance_patterns(&flat, logger)?;
    let alone = IndexMap::default();
    let judged_apart = match &liveness_scope {
        LivenessScope::Package(package) => &package.judged_apart,
        LivenessScope::Compilation | LivenessScope::TestRun => &alone,
    };
    if !world_imports::check_world_imports(
        &flat,
        &instantiated,
        &import_bounds,
        judged_apart,
        logger,
    ) {
        return Err(Bail);
    }
    let stale_references = stale_reference::stale_reference_diagnostics(&flat, &stale_reference);
    let lent_writes = lent_write::lent_write_diagnostics(&flat, &lent_write);
    for diag in stale_references.into_iter().chain(lent_writes) {
        logger.warn_at(diag.code, diag.message, diag.span.unwrap());
    }

    // === Phase 9a: Erase Newtypes and Flags ===
    // After monomorphize (which needs distinct Newtype/Flags types for trait dispatch)
    // and before lower/optimize/codegen (which expect Newtypes → base type; Flags → u32).
    flat.erase_newtypes_and_flags(param_roles);
    lend_order::order_lends(&mut flat);
    walk::expand_walks(&mut flat, logger)?;
    projection::expand_projections(&mut flat, logger)?;
    // A cell is still a `Shared<T>` here, which Lean translates apart from a
    // `&mut`; every later phase holds it as the `&mut T` it is stored as.
    if let Some(views) = views.as_deref_mut()
        && (!options.lean_roots.is_empty() || options.lean_tests)
    {
        views.lean = Some(lean::translate(
            &flat,
            &options.lean_roots,
            options.lean_tests,
        ));
    }
    flat.erase_cells();

    // === Phase 9b: Reflect bridges ===
    // A type's value bridges are named after it and its member types, and
    // lowering spells the call to one from the erased types, so they are minted
    // once erasure has run.
    synthesis::reflect_bridge::synthesize_reflect_bridges(&mut flat);
    synthesis::widen::expand_widenings(&mut flat);
    #[cfg(debug_assertions)]
    link::assert_no_stub_shadowing(&flat.functions, "reflect bridges");
    if let Some(views) = views.as_deref_mut() {
        views.monomorphized_tir_text = Some(unparse::unparse_flat_package(&flat));
    }

    // === Phase 9c: the declared-type invariant (`unresolved_types`) ===
    if unresolved_types::report_unresolved_declared_types(&flat, logger) > 0 {
        return Err(Bail);
    }

    prelower_reach::before_check(&mut flat, judged_whole);
    lower::check(&mut flat, logger, logger)?;
    lower::bare_asserts::lower(&flat);
    if options.opt_level != OptLevel::O0 {
        let _span = logger.span("merge_instances");
        lower::merge_instances::merge_instances(&mut flat);
    }
    let prelower_reached = prelower_reach::before_lower(&mut flat);
    synthesis::handler_context::pass_handlers(&mut flat);
    let marked_calls = std::mem::take(&mut flat.marked_calls);

    // === Phase 10: Lower (FlatPackage → NirPackage) ===
    let mut nir = {
        let _span = logger.span("lower");
        lower(
            flat,
            &options.opt,
            logger,
            &parallel::Executor::new(options.parallelism),
        )
    };
    if let Some(views) = views.as_deref_mut() {
        views.lowered_nir_text = Some(nir_unparse::unparse_nir_package(&nir));
        nir.inline_log = views
            .inline_decisions
            .as_deref()
            .map(optimize::InlineLog::new);
    }

    // === Phase 11: Optimize (NirPackage → NirPackage) ===
    let nir = {
        let _span = logger.span("optimize");
        optimize(
            nir,
            options.opt_level,
            options.opt.clone(),
            options.parallelism,
            logger,
        )
    };
    if let Some(views) = views {
        views.inline_decisions_text = nir
            .inline_log
            .as_ref()
            .map(|log| log.render(&space_modules));
    }

    prelower_reach::audit(prelower_reached.as_ref(), &nir);

    // A reverify has what it came for. The phases past here can still reject
    // the program, and only the compile that reports it may.
    if let CheckedMarks::Only(_) = checked_marks {
        let entry = EntryCode::new(&nir, &space_modules);
        let needless = remarks::needless_vouched_calls(&nir, &entry, &marked_calls);
        return Ok(Pipeline::Reverified(needless.into_keys().collect()));
    }

    // Emit optimizer remarks for residual value-semantic copies that survived
    // the NIR pipeline. NIR is the last IR with per-expression spans; see
    // `remarks` and WEP `wep-2026-06-03-optimizer-remarks.md`. Gated on the log
    // level so the NIR walk is skipped entirely when remarks would be filtered
    // out (the default CLI level is `warn`), unless its trace is asked for.
    if remarks_logged || trace::enabled(remarks::CONST_REGION_TRACE) {
        let entry = EntryCode::new(&nir, &space_modules);
        let needless_vouched = remarks::needless_vouched_calls(&nir, &entry, &marked_calls);
        let needless_vouched = match reverify {
            Some(reverify) if !needless_vouched.is_empty() => {
                reverify.confirm(needless_vouched, logger.host())
            }
            _ => needless_vouched,
        };
        let residual = remarks::collect_value_copy_remarks(&nir, &entry)
            .into_iter()
            .map(|mut remark| {
                // A copy a destructuring assignment makes says why it is no move.
                // The remark anchors to the statement, or to the right side's
                // element once that element's read sits in a statement of its
                // own; a statement reading no target makes no copy to explain.
                if let Some(site) = destructuring_fallbacks.get(&remark.span).or_else(|| {
                    destructuring_fallbacks.values().find(|site| {
                        site.target_reads
                            .iter()
                            .any(|read| read.encloses(&remark.span))
                    })
                }) && !site.target_reads.is_empty()
                    && let Some(cause) = &site.cause
                {
                    remark.message = format!("{}\n  note: {}", remark.message, cause.note());
                }
                remark
            })
            .chain(remarks::collect_param_gate_remarks(&nir, &entry))
            .chain(remarks::collect_const_region_remarks(&nir, &entry))
            .chain(remarks::needless_vouched_remarks(needless_vouched));
        for remark in residual {
            // `source_path` is empty for a synthetic entry name (`<stdin>`),
            // so the entry point keeps the caller's filename.
            let file = match remark.module {
                module_source::ModuleSource::EntryPoint { .. } => entry_filename.clone(),
                other => other.source_path(),
            };
            logger.remark(
                remark.message,
                compiler_host::DiagnosticSpan::from_span(&remark.span, Some(&file)),
            );
        }
    }

    // === Phase 12: Build WIR (NirPackage → WirPackage) ===
    let mut wir_package = {
        let _span = logger.span("wir_build");
        wir_build::build_wir_package(&nir)
    };

    // Programs the front end admits and WIR build cannot lower. Empty for
    // well-formed programs.
    if !wir_package.trait_bound_violations.is_empty() {
        let display_trait_name = nir
            .type_table
            .borrow()
            .compiler_items()
            .trait_name(compiler_item::CompilerItem::Display)
            .to_string();
        report_violations(
            logger,
            &entry_filename,
            compiler_host::Code::TypeMismatch,
            wir_package.trait_bound_violations.iter().map(|v| {
                (
                    v.span,
                    trait_bound_violation_message(v, &display_trait_name),
                )
            }),
        )?;
    }
    report_violations(
        logger,
        &entry_filename,
        compiler_host::Code::UnsupportedFeature,
        wir_package
            .cm_import_violations
            .iter()
            .map(|v| (v.span, v.message())),
    )?;

    for (message, span) in unportable.warnings(|package| {
        wir_package
            .import_plan
            .iter()
            .any(|entry| entry.package() == package)
    }) {
        logger.warn_at(compiler_host::Code::UnportableImport, message, span);
    }

    // === Phase 13: Optimize WIR ===
    {
        let _span = logger.span("wir_optimize");
        wir_optimize::optimize_wir(
            &mut wir_package,
            options.opt_level,
            logger,
            &parallel::Executor::new(options.parallelism),
        );
    }
    wir_package.declare_memory64();

    Ok(Pipeline::Built(Box::new(Built {
        nir,
        wir_package,
        entry_ast,
        wit_emit_snapshot,
        kiln_options_descriptor,
        marked_regions,
    })))
}

/// Where [`build_after_load`] stops.
enum Pipeline {
    /// At optimized WIR, which a compile checking every marked call reaches.
    Built(Box<Built>),
    /// Short of WIR build, with the marked calls whose check the optimizer
    /// removed: what a compile [`Reverify`] runs reaches.
    Reverified(IndexSet<Span>),
}

impl Pipeline {
    /// The program, from a compile under [`CheckedMarks::All`].
    fn built(self) -> Built {
        match self {
            Self::Built(built) => *built,
            Self::Reverified(_) => unreachable!("only a reverify stops short of WIR"),
        }
    }
}

/// Which calls `vouched` marks a compile under `-f contract-checks` checks.
#[derive(Clone, Copy)]
enum CheckedMarks<'m> {
    /// Every one: what the flag asks for.
    All,
    /// Only these, by span, the rest left unchecked as a build without the
    /// flag leaves them: what [`Reverify`] compiles.
    Only(&'m IndexSet<Span>),
}

impl<'m> CheckedMarks<'m> {
    fn only(self) -> Option<&'m IndexSet<Span>> {
        match self {
            Self::All => None,
            Self::Only(only) => Some(only),
        }
    }
}

/// What a compile under `-f contract-checks` keeps to compile its program
/// again, to confirm which marked calls are needless where a build without the
/// flag is concerned. There only the calls still in question are checked, so
/// a marked call already settled lends none of them a fact.
struct Reverify {
    load_result: loader::LoadResult,
    dependencies: Option<Rc<semantics::Semantics>>,
    options: CompilerOptions,
    provided_import_fqs: IndexSet<String>,
    filename: String,
}

impl Reverify {
    /// Narrow `needless` to the marked calls whose check is removed with only
    /// them checked, round after round until it holds: one removed by
    /// another's check is dropped in the round that leaves the other out.
    fn confirm<H: CompilerHost>(
        self,
        mut needless: IndexMap<Span, ModuleSource>,
        host: &H,
    ) -> IndexMap<Span, ModuleSource> {
        let logger = Logger::new(host, LogLevel::Off);
        loop {
            let checked = needless.keys().copied().collect();
            // A compile of its own, so it skips the runs the first one did.
            let _scope = developer::Scope::enter(&self.options.developer, &self.filename);
            let Ok(Pipeline::Reverified(removed)) = build_after_load(
                self.load_result.clone(),
                self.dependencies.clone(),
                self.options.clone(),
                self.provided_import_fqs.clone(),
                &logger,
                Some(self.filename.clone()),
                None,
                CheckedMarks::Only(&checked),
            ) else {
                panic!("a program that passed optimization failed to pass it again");
            };
            let before = needless.len();
            needless.retain(|span, _| removed.contains(span));
            if needless.len() == before || needless.is_empty() {
                return needless;
            }
        }
    }
}

/// Deep-clone TIR modules into a fully independent, frozen view.
///
/// A module's `TypeTable` and its `Rc<RefCell<TirFunction>>`s are shared with
/// later phases that mutate them in place (DCE's `TypeTable::retain` punches
/// holes; monomorphization rewrites body type ids). The `--tir-resolved` dump
/// must be immune to that, so both the table (one clone shared across the
/// snapshot's modules) and every function are cloned into fresh `Rc`s.
fn snapshot_tir_modules(
    modules: &IndexMap<ModuleSource, tir::TirModule>,
) -> IndexMap<ModuleSource, tir::TirModule> {
    let cloned_tt = modules
        .values()
        .next()
        .map(|m| Rc::new(RefCell::new(m.type_table.borrow().clone())));

    modules
        .iter()
        .map(|(k, m)| {
            let mut m = m.clone();
            if let Some(ref tt) = cloned_tt {
                m.type_table = Rc::clone(tt);
            }
            // Deep-clone the shared `Rc<RefCell<TirFunction>>`s so later
            // in-place mutation (monomorphization) can't reach this snapshot.
            m.functions = m
                .functions
                .iter()
                .map(|f| Rc::new(RefCell::new(f.borrow().clone())))
                .collect();
            (k.clone(), m)
        })
        .collect()
}

/// Dump compiler internal state (async version).
///
/// This runs the compilation pipeline up through optimization (without code generation)
/// and returns diagnostic information about the internal state.
///
/// Pipeline: lexer -> parser -> bind -> load -> analyze -> resolve -> lower -> link -> optimize
pub async fn dump_with_host<H: CompilerHost>(
    source: &str,
    host: &H,
    entry: impl Into<EntryName>,
    opt_level: OptLevel,
) -> Result<DumpResult, Bail> {
    let options = CompilerOptions {
        opt_level,
        ..CompilerOptions::default()
    };
    dump_with_options(source, host, entry, options, None).await
}

/// Dump compiler internal state under `options`, through the pipeline
/// [`compile_with_options`] runs, so each view shows the program that compile
/// emits. The caller runs the Kiln pipeline first (see `wado-cli`'s
/// `maybe_run_pipeline`) and passes its `invocations`. A provider is not
/// built: its directive alone discharges the import it supplies.
/// `inline_decisions` names the functions whose inlining decisions to record,
/// by a pattern their names hold.
pub async fn dump_with_options<H: CompilerHost>(
    source: &str,
    host: &H,
    entry: impl Into<EntryName>,
    options: CompilerOptions,
    inline_decisions: Option<&str>,
) -> Result<DumpResult, Bail> {
    let entry = entry.into();
    dump_erased(
        source,
        &ErasedHost::new(host),
        entry.text(),
        options,
        inline_decisions,
    )
    .await
}

fn dump_erased<'a>(
    source: &'a str,
    host: &'a ErasedHost<'a>,
    filename: Option<&'a str>,
    options: CompilerOptions,
    inline_decisions: Option<&'a str>,
) -> LocalBoxFuture<'a, Result<DumpResult, Bail>> {
    let developer = options.developer.clone();
    developer::scoped(
        &developer,
        filename,
        Box::pin(dump_body(source, host, filename, options, inline_decisions)),
    )
}

async fn dump_body(
    source: &str,
    host: &ErasedHost<'_>,
    filename: Option<&str>,
    options: CompilerOptions,
    inline_decisions: Option<&str>,
) -> Result<DumpResult, Bail> {
    let log_level = options.log_level.unwrap_or_default();
    let logger = Logger::new(host, log_level);
    let filename = filename.map(String::from);
    // Attribution target for the standalone bind/lex/parse phases below;
    // load_all mints the real entry source only at Phase 4.
    let entry_source = {
        let mut interner = module_source::ModuleSourceInterner::new();
        match &filename {
            Some(f) => interner.entry_point(f),
            None => ModuleSource::entry_point_stdin(),
        }
    };

    // === Phase 1: Lexer ===
    let lex_result = {
        let _span = logger.span("lex");
        lexer::lex(source)
    };
    let tokens_for_dump = lex_result.tokens.clone();
    // Batch path is fail-fast: report a recovered lex error before parsing
    // so the wire format keeps the `lexer error: …` prefix. The load below
    // reports the invalid literals.
    if let Some(e) = lex_result.errors.first() {
        let _ = logger.error_in(&entry_source, e.clone());
        return Err(Bail);
    }

    // === Phase 2: Parser ===
    let (ast, trivia) = {
        let _span = logger.span("parse");
        let mut parser = Parser::from_lex(lex_result);
        let ast = parser.parse();
        if let Some(e) = parser.take_errors().into_iter().next() {
            let _ = logger.error_in(&entry_source, e);
            return Err(Bail);
        }
        let mut trivia = parser.take_trivia();
        comment::populate_trailing(&mut trivia, &ast);
        comment::populate_inner_tail(&mut trivia, &ast);
        (ast, trivia)
    };

    // === Phase 3: Load all modules ===
    let mut load_result = {
        let module_loader = loader::ModuleLoader::new(host, log_level)
            .with_invocations(options.invocations.clone());
        module_loader
            .load_all(source, filename.as_deref())
            .await
            .map_err(|e| {
                let _ = logger.error(e);
                Bail
            })?
    };
    let provided_import_fqs = accepted_provider_directives(&mut load_result, &logger)?
        .into_iter()
        .map(|directive| directive.fq)
        .collect();
    let implicit_modules = load_result.implicit_modules.iter().cloned().collect();
    let loaded_modules = load_result.modules.keys().cloned().collect();

    let mut views = DumpViews {
        inline_decisions: inline_decisions.map(String::from),
        ..DumpViews::default()
    };
    let dependencies = dependency_seed(&load_result, host, &options).await;
    let built = build_after_load(
        load_result,
        dependencies,
        options,
        provided_import_fqs,
        &logger,
        filename,
        Some(&mut views),
        CheckedMarks::All,
    )
    .map(Pipeline::built);
    let (rejected, optimized_package, wir_package) = match built {
        Ok(built) => (false, Some(built.nir), Some(built.wir_package)),
        Err(Bail) if views.analysis.is_some() => (true, None, None),
        Err(Bail) => return Err(Bail),
    };
    let analysis = views
        .analysis
        .expect("a pipeline past the analysis recorded its views");
    Ok(DumpResult {
        source: source.to_string(),
        tokens: tokens_for_dump,
        ast,
        symbols: analysis.symbols,
        loaded_modules,
        implicit_modules,
        entry_module_source: analysis.entry_module_source,
        tir_modules: analysis.tir_modules,
        assert_plan_text: analysis.assert_plan_text,
        coverage_plan_text: analysis.coverage_plan_text,
        monomorphized_tir_text: views.monomorphized_tir_text,
        lowered_nir_text: views.lowered_nir_text,
        inline_decisions_text: views.inline_decisions_text,
        lean: views.lean,
        optimized_package,
        wir_package,
        trivia,
        rejected,
    })
}

/// Format Wado source code canonically, preserving comments and the `__DATA__`
/// section.
pub fn format(source: &str) -> Result<String, CompileError> {
    // Formatting requires a clean parse — the first recovered lex error
    // becomes a `CompileError::Lexer`. A bad escape is kept as written.
    let lex_result = lexer::lex(source);
    if let Some(e) = lex_result.errors.first() {
        return Err(CompileError::from_lex_error(e, None));
    }
    let mut parser = Parser::from_lex(lex_result);
    // Formatting requires a clean parse: reject the first recovered error.
    let ast = parser.parse();
    if let Some(e) = parser.take_errors().first() {
        return Err(CompileError::from_parse_error(e, None, parser.has_todo()));
    }
    let mut trivia = parser.take_trivia();
    comment::populate_trailing(&mut trivia, &ast);
    comment::populate_inner_tail(&mut trivia, &ast);

    // Unparse (no lowering - preserve high-level constructs)
    let unparser = unparse::Unparser::new().with_trivia(&trivia);
    let formatted = unparser.unparse(&ast);

    // The unparser places every comment or flushes it at the enclosing
    // statement, item or module, so this fires only if that guarantee breaks.
    if let Some(missing) = dropped_comment(source, &formatted) {
        return Err(CompileError::Format {
            message: format!("formatting would drop a comment (`{}`)", missing.text),
            line: missing.line,
            column: missing.column,
            filename: None,
        });
    }
    Ok(formatted)
}

/// A comment the formatter would drop, with where it sits in the source.
struct DroppedComment {
    /// The comment as written, delimiter included, cut to a readable length.
    text: String,
    line: usize,
    column: usize,
}

/// A comment present in `before` but missing from `after` (by delimiter+text
/// multiset; `emit_comment` is verbatim so relocation keeps the same key). A
/// line comment of any kind is keyed as `//`, since one that documents nothing
/// is written as one.
fn dropped_comment(before: &str, after: &str) -> Option<DroppedComment> {
    fn delim(kind: comment::CommentKind) -> &'static str {
        match kind {
            comment::CommentKind::Line
            | comment::CommentKind::DocLine
            | comment::CommentKind::ModuleDoc => "//",
            comment::CommentKind::Block => "/*",
        }
    }
    fn bag(comments: &[comment::Comment]) -> IndexMap<(&'static str, &str), usize> {
        let mut bag = IndexMap::default();
        for c in comments {
            *bag.entry((delim(c.kind), c.text.as_str())).or_default() += 1;
        }
        bag
    }
    let before_comments = lexer::comments_deep(before);
    let after_comments = lexer::comments_deep(after);
    let before_bag = bag(&before_comments);
    let after_bag = bag(&after_comments);
    for c in &before_comments {
        let key = (delim(c.kind), c.text.as_str());
        let before_count = before_bag.get(&key).copied().unwrap_or(0);
        if before_count > after_bag.get(&key).copied().unwrap_or(0) {
            // As written: a trimmed text does not match a grep for it.
            let snippet: String = c.text.chars().take(40).collect();
            return Some(DroppedComment {
                text: format!("{}{snippet}", delim(c.kind)),
                line: widen(c.span.line),
                column: widen(c.span.column),
            });
        }
    }
    None
}

/// Result of parsing a source file (AST + AstId-keyed trivia, no compilation).
///
/// Lexing and parsing are both error-recovering: `ast` always covers the
/// whole input. `lex_errors` and `errors` collect recovered problems in
/// source order; they stay separate so the wire-format diagnostic prefixes
/// (`lexer error:` / `parse error:`) stay accurate. Batch/format/doc
/// callers that need the old fail-fast behavior call
/// [`ParseResult::into_fail_fast`]; the LSP path uses the partial `ast`.
pub struct ParseResult {
    pub ast: ast::Module,
    pub trivia: comment::TriviaMap,
    /// Lexer errors recovered while tokenising, in source order. The invalid
    /// literals are `ast`'s, which a compile reports past the parse.
    pub lex_errors: Vec<lexer::LexError>,
    /// Parser errors recovered while building the AST, in source order.
    pub errors: Vec<parser::ParseError>,
}

impl ParseResult {
    /// Every error the lex and the parse recovered, attributed to `file`: the
    /// recovered lex errors, the invalid literals, then the parse errors.
    pub fn diagnostics(&self, file: Option<&str>) -> impl Iterator<Item = Diagnostic> {
        let lexed = self.lex_errors.iter().chain(self.ast.invalid_literals());
        lexed
            .map(move |e| e.diagnostic(file))
            .chain(self.errors.iter().map(move |e| e.diagnostic(file)))
    }

    /// Fail-fast adapter: if lexing or parsing recovered any syntax error,
    /// return the first as a `CompileError`; otherwise yield the result
    /// unchanged. Used by batch compilation, `wado doc`, and the formatter,
    /// which must reject malformed input.
    pub fn into_fail_fast(self) -> Result<ParseResult, CompileError> {
        if let Some(e) = self.lex_errors.first() {
            return Err(CompileError::from_lex_error(e, None));
        }
        if let Some(e) = self.errors.first() {
            return Err(CompileError::from_parse_error(e, None, self.ast.has_todo()));
        }
        Ok(self)
    }
}

/// Resolve every transitive import of `parsed` and return the loaded module set
/// — stage 2 of the frontend, between [`parse`] and [`semantics::semantics_of`];
/// [`semantics::semantics`] wraps all three. `invocations` redirects bare
/// `use { … } from "<schema>"` clauses to kiln-generated entry modules, or is
/// [`kiln::InvocationIndex::new`] with no kiln pipeline to advertise.
pub async fn load<H: CompilerHost>(
    parsed: ParseResult,
    entry: impl Into<EntryName>,
    host: &H,
    invocations: kiln::InvocationIndex,
    log_level: LogLevel,
) -> Result<LoadResult, LoadError> {
    let entry = entry.into();
    load_erased(
        parsed,
        entry.text(),
        &ErasedHost::new(host),
        invocations,
        log_level,
    )
    .await
}

pub(crate) fn load_erased<'a>(
    parsed: ParseResult,
    filename: Option<&'a str>,
    host: &'a ErasedHost<'a>,
    invocations: kiln::InvocationIndex,
    log_level: LogLevel,
) -> LocalBoxFuture<'a, Result<LoadResult, LoadError>> {
    Box::pin(load_body(parsed, filename, host, invocations, log_level))
}

async fn load_body(
    parsed: ParseResult,
    filename: Option<&str>,
    host: &ErasedHost<'_>,
    invocations: kiln::InvocationIndex,
    log_level: LogLevel,
) -> Result<LoadResult, LoadError> {
    let loader = loader::ModuleLoader::new(host, log_level).with_invocations(invocations);
    loader
        .load_all_from_parsed_entry(parsed.ast, filename)
        .await
}

/// Parse a Wado source file into AST and trivia map.
/// This is a lightweight operation that only lexes and parses; both are
/// error-recovering, so the call cannot fail. Lex / parse errors are
/// surfaced via [`ParseResult::lex_errors`] / [`ParseResult::errors`].
pub fn parse(source: &str) -> ParseResult {
    let mut lex_result = lexer::lex(source);
    let lex_errors = std::mem::take(&mut lex_result.errors);
    let invalid_literals = std::mem::take(&mut lex_result.invalid_literals);
    let mut parser = Parser::from_lex(lex_result);
    let mut ast = parser.parse();
    ast.set_invalid_literals(invalid_literals);
    let errors = parser.take_errors();
    let mut trivia = parser.take_trivia();
    comment::populate_trailing(&mut trivia, &ast);
    comment::populate_inner_tail(&mut trivia, &ast);
    ParseResult {
        ast,
        trivia,
        lex_errors,
        errors,
    }
}

/// Whether `source` is a `#![generated]` module, without parsing its items.
#[must_use]
pub fn is_generated_source(source: &str) -> bool {
    Parser::from_lex_no_trivia(lexer::lex(source)).declares_generated()
}

/// Compilation error with structured location info
#[derive(Debug)]
pub enum CompileError {
    /// I/O error reading source file
    Io { path: String, message: String },
    /// Lexer error with location
    Lexer {
        message: String,
        line: usize,
        column: usize,
        filename: Option<String>,
    },
    /// Parser error with location
    Parser {
        message: String,
        line: usize,
        column: usize,
        filename: Option<String>,
        /// True if the module had `#![TODO]` before the parse error occurred.
        is_todo_module: bool,
    },
    /// Binding error (local name resolution)
    Bind {
        message: String,
        filename: Option<String>,
    },
    /// Semantic analysis error
    Analyzer {
        message: String,
        line: usize,
        column: usize,
        filename: Option<String>,
    },
    /// The formatter would not round-trip the input (e.g. it would drop a
    /// comment). Reported instead of silently emitting lossy output.
    Format {
        message: String,
        line: usize,
        column: usize,
        filename: Option<String>,
    },
}

impl CompileError {
    /// Returns true if the error occurred in a `#![TODO]` module.
    pub fn is_todo_module(&self) -> bool {
        matches!(
            self,
            CompileError::Parser {
                is_todo_module: true,
                ..
            }
        )
    }

    /// Name the file the error is in, for a caller that has a path where the
    /// erroring API — [`format`], which takes a string — did not.
    pub fn with_filename(mut self, path: &str) -> Self {
        let slot = match &mut self {
            CompileError::Io { .. } => None,
            CompileError::Lexer { filename, .. }
            | CompileError::Parser { filename, .. }
            | CompileError::Bind { filename, .. }
            | CompileError::Analyzer { filename, .. }
            | CompileError::Format { filename, .. } => Some(filename),
        };
        if let Some(filename) = slot {
            *filename = Some(path.to_string());
        }
        self
    }

    /// Build a `CompileError::Lexer` from a recovered [`lexer::LexError`].
    /// Single projection consulted by every fail-fast site so message /
    /// line / column extraction lives in one place.
    pub fn from_lex_error(e: &lexer::LexError, filename: Option<&str>) -> Self {
        CompileError::Lexer {
            message: e.to_string(),
            line: widen(e.span.line),
            column: widen(e.span.column),
            filename: filename.map(String::from),
        }
    }

    /// Build a `CompileError::Parser` from a recovered
    /// [`parser::ParseError`]. Mirrors [`Self::from_lex_error`] for the parse
    /// fail-fast path; `is_todo_module` comes from the surrounding AST.
    pub fn from_parse_error(
        e: &parser::ParseError,
        filename: Option<&str>,
        is_todo_module: bool,
    ) -> Self {
        CompileError::Parser {
            message: e.message.clone(),
            line: widen(e.span.line),
            column: widen(e.span.column),
            filename: filename.map(String::from),
            is_todo_module,
        }
    }
}

impl std::fmt::Display for CompileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CompileError::Io { path, message } => {
                write!(f, "Error reading '{path}': {message}")
            }
            CompileError::Lexer {
                message,
                line,
                column,
                filename,
            } => {
                if let Some(file) = filename {
                    write!(f, "{file}:{line}:{column}: lexer error: {message}")
                } else {
                    write!(f, "line {line}, column {column}: lexer error: {message}")
                }
            }
            CompileError::Parser {
                message,
                line,
                column,
                filename,
                ..
            } => {
                if let Some(file) = filename {
                    write!(f, "{file}:{line}:{column}: parse error: {message}")
                } else {
                    write!(f, "line {line}, column {column}: parse error: {message}")
                }
            }
            CompileError::Bind { message, filename } => {
                if let Some(file) = filename {
                    write!(f, "{file}: {message}")
                } else {
                    write!(f, "{message}")
                }
            }
            CompileError::Analyzer {
                message,
                line,
                column,
                filename,
            } => {
                if let Some(file) = filename {
                    write!(f, "{file}:{line}:{column}: analysis error: {message}")
                } else if *line > 0 {
                    write!(f, "{line}:{column}: analysis error: {message}")
                } else {
                    write!(f, "analysis error: {message}")
                }
            }
            CompileError::Format {
                message,
                line,
                column,
                filename,
            } => {
                if let Some(file) = filename {
                    write!(f, "{file}:{line}:{column}: format error: {message}")
                } else {
                    write!(f, "{line}:{column}: format error: {message}")
                }
            }
        }
    }
}

impl std::error::Error for CompileError {}

#[cfg(test)]
mod lib_world_tests {
    use super::synthesize_lib_world_info;
    use crate::parse;

    #[test]
    fn synthesizes_one_export_per_export_fn() {
        let src = r#"
export fn id_u32(v: u32) -> u32 { return v; }
fn helper(x: u32) -> u32 { return x; }
export fn id_bool(v: bool) -> bool { return v; }
"#;
        let module = parse(src).ast;
        let world = synthesize_lib_world_info("wado:mylib/mylib@0.1.0", &module, &[]);

        assert_eq!(world.fq_name, "wado:mylib/mylib@0.1.0");
        assert!(world.imports.is_empty());
        // Only the two `export fn`s become world exports; `helper` is excluded.
        let names: Vec<&str> = world.exports.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["id_u32", "id_bool"]);

        let id_u32 = &world.exports[0];
        assert!(!id_u32.is_async);
        assert_eq!(id_u32.params.len(), 1);
        assert_eq!(id_u32.params[0].0, "v");
        assert!(id_u32.return_type.is_some());
    }

    #[test]
    fn groups_into_default_interface_whatever_the_signatures() {
        // Primitives alone or a named type: the exports land in the default
        // interface either way, so adding a type never moves them.
        for src in [
            "export fn id_string(v: String) -> String { return v; }",
            "pub struct Point { x: f64, y: f64 }\n\
             export fn id_point(v: Point) -> Point { return v; }",
        ] {
            let module = parse(src).ast;
            let world = synthesize_lib_world_info("wado:geo/geo@0.1.0", &module, &[]);
            assert!(
                world
                    .exports
                    .iter()
                    .all(|e| e.from_interface_fq.as_deref() == Some("wado:geo/geo@0.1.0")),
                "every export groups into the default interface:\n{src}",
            );
        }
    }
}
