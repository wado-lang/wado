use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use wado_manifest::dependency::{admits, git_lock_id};
use wado_manifest::{
    DependencySource, DevDependencies, MANIFEST_FILENAME, MetadataSection, Package,
};

use lexopt::Arg::Value;
use wado_compiler::WadoHost;
use wado_compiler::ast::{ImportAttributes, UseDecl};
use wado_compiler::codegen_flags::Pgo;
use wado_compiler::hashmap::IndexSet;
use wado_compiler::kiln::{
    ClausePackage, DeclaringModule, InvocationIndex, PackageUse, PackageUseSite,
};
use wado_compiler::pgo::{self, Profile};
use wado_compiler::remote::is_remote;
use wado_compiler::world_registry::{DEFAULT_WORLD, TEST_WORLD};
use wado_compiler::{
    CodegenFlags, CompilerHost as _, Diagnostic, EntryName, LogLevel, Logger, wit_bundle,
};
use wado_lsp::host::discovery::{
    Disk, PackageFiles, RootLock, keyed_lib_entry, normalize_path, relative_path,
};
use wado_lsp::host::{PackageWalk, dependency_key};

use crate::args::{self, CliExit};
use crate::build_dep::{GENERATOR_WORLD_FQ, clause_generator, spec_key};
use crate::cache::BuildOwner;
use crate::compiler_host::{Binding, FilesystemCompilerHost, StaleOutputs, bind};
use crate::coverage_report::profile_file;
use crate::dep_component::resolve_afresh;
use crate::dep_component::{
    Acquisition, Resolution, fetch_component_dependencies, inline_path,
    resolve_inline_component_dependencies, resolve_inline_git_dependencies,
};
use crate::git::materialize_pinned;
use crate::kiln_provider::CliGeneratorProvider;
use crate::knobs::{
    CompileKnobOpt, CompileKnobs, DeveloperKnobOpt, EmbedOpt, EmbedOptions, GraphKnobOpt,
    GraphKnobs, HostKnobOpt, HostKnobs,
};
use crate::manifest;
use crate::manifest::{DiscoveryError, absolute, manifest_in, openable_dir};
use crate::memory_gate::MemoryGate;
use crate::metadata_embed::{clean_git_revision, embed_metadata_sections};
use crate::run_cache::RunCache;
use crate::update::{keep_generator_pins, record_resolved, refresh_lock};
use crate::wit::default_interface_name;
use wado_compiler::kiln::primary_from;
use wado_compiler::world_registry::WorldSurface;

use wado_host::fingerprint::Input;
use wado_host::kiln::driver::{
    Harvested, PipelineError, PipelineOutcome, ProviderError, RanSites, emit_counting_errors,
    harvest_invocations, merge_across_packages, run_generators, unrun,
};
use wado_path_pattern::WadoPath;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum OutputFormat {
    Wasm,
    Wat,
}

impl OutputFormat {
    fn from_str(s: &str) -> Option<Self> {
        match s {
            "wasm" => Some(Self::Wasm),
            "wat" => Some(Self::Wat),
            _ => None,
        }
    }

    fn from_extension(path: &Path) -> Option<Self> {
        path.extension()
            .and_then(|ext| ext.to_str())
            .and_then(Self::from_str)
    }
}

pub struct CompileOptions {
    pub input: String,
    pub output: Option<String>,
    pub format: Option<OutputFormat>,
    pub wat_to_stdout: bool,
    /// The build knobs, shared with every other compiling subcommand.
    pub knobs: CompileKnobs,
    pub host: HostKnobs,
    pub graph: GraphKnobs,
    /// Whether the WIT and `[package]` metadata sections are embedded. The
    /// embedded WIT section is always the self-contained full closure (a
    /// `local`, registry-referencing section is not encodable; see WEP
    /// §"Text and section are different deliverables").
    pub embed: EmbedOptions,
    pub target_world: Option<String>,
    /// Library world FQ (`namespace:name/name@version`) for `--lib`. When set,
    /// the compiler synthesizes a library world from the entry module's
    /// `export fn`s and exports them in the package's default interface.
    pub lib_world: Option<String>,
    /// The entry came from a manifest (no path argument, or a directory
    /// argument), so the build is the package's declared artifact and carries
    /// its metadata. False for an explicit `.wado` file argument.
    pub manifest_driven: bool,
    /// The `wado` host that runs the component. Forwarded to
    /// `CompilerOptions::wado_host`.
    pub wado_host: Option<WadoHost>,
}

impl CompileOptions {
    /// A manifest-driven build of one world: metadata embedded, output at
    /// `output`. Exactly one of `lib_world` / `target_world` is `Some`, selecting
    /// the world as `--lib` / `--world` do. Shared by `wado build` and
    /// `wado publish`; callers override `knobs` / `embed` as needed before
    /// calling [`run`].
    #[must_use]
    pub fn for_world_build(
        input: String,
        output: PathBuf,
        lib_world: Option<String>,
        target_world: Option<String>,
    ) -> Self {
        Self {
            input,
            output: Some(output.to_string_lossy().into_owned()),
            format: Some(OutputFormat::Wasm),
            wat_to_stdout: false,
            knobs: CompileKnobs::default(),
            host: HostKnobs::default(),
            graph: GraphKnobs::default(),
            embed: EmbedOptions::default(),
            target_world,
            lib_world,
            manifest_driven: true,
            wado_host: None,
        }
    }

    /// The Component Model world FQ this build targets: the `--lib` world, else
    /// the target world.
    fn target_world_fq(&self) -> &str {
        self.lib_world
            .as_deref()
            .or(self.target_world.as_deref())
            .expect("a compile names its world")
    }

    #[must_use]
    pub fn flags(&self) -> CompileFlags {
        CompileFlags {
            knobs: self.knobs.clone(),
            target_world: self.target_world.clone(),
            lib_world: self.lib_world.clone(),
            wado_host: self.wado_host,
            ..CompileFlags::default()
        }
    }
}

/// The build-output directory at the manifest root, shared with kiln's
/// `build/kiln/...` layout (see `kiln_provider`).
const BUILD_DIR: &str = "build";

/// What one compile needs beyond the shared [`CompileKnobs`]: which world it
/// targets and what the caller wants retained from the result.
///
/// Each subcommand names the world it builds (`run` → cli/command, `serve` →
/// http/service, `test` → test, `compile` → `--world`): exactly one of
/// `target_world` and `lib_world` is `Some`, and the compiler infers none.
#[derive(Clone, Debug, Default)]
pub struct CompileFlags {
    pub knobs: CompileKnobs,
    pub target_world: Option<String>,
    /// The tests the test world keeps. Forwarded to
    /// `CompilerOptions::test_selection`.
    pub test_selection: wado_compiler::TestSelection,
    /// Library world FQ for `--lib`. Forwarded to `CompilerOptions::lib_world`.
    pub lib_world: Option<String>,
    /// Retain the WIR module in the result. `wado compile` sets it when
    /// embedding WIT, to read the world surface without a second compile.
    pub retain_wir: bool,
    /// When `Some`, the compile retains the WIT subset
    /// (`CompileResult::wit_emit_snapshot`) for encoding the `component-type`
    /// section (issue #1654). Set by `wado compile` when embedding.
    pub embed_wit_contract: Option<wado_compiler::wit_emit::WitContract>,
    /// `wado test --coverage` or `--pgo`. Forwarded to
    /// `CompilerOptions::coverage`.
    pub coverage: Option<wado_compiler::coverage::CoverageScope>,
    /// The `wado` host that runs the component. Forwarded to
    /// `CompilerOptions::wado_host`.
    pub wado_host: Option<WadoHost>,
    /// Whether the build imports the package's `[dev-dependencies]`.
    pub dev_dependencies: DevDependencies,
    /// The package the build belongs to, where not the entry's own: the one
    /// declaring the dependency `wado tool` builds.
    pub owner: Option<BuildOwner>,
    /// Which manifest governs the entry.
    pub package: EntryPackage,
}

#[derive(Clone, Copy)]
enum Opt {
    Output,
    Format,
    WatToStdout,
    World,
    Help,
}

impl Opt {
    const ALL: &[Self] = &[
        Self::Output,
        Self::Format,
        Self::WatToStdout,
        Self::World,
        Self::Help,
    ];

    const KNOBS: &[CompileKnobOpt] = &[
        CompileKnobOpt::OptLevel,
        CompileKnobOpt::InlineThreshold,
        CompileKnobOpt::InlineHotCallsiteThreshold,
        CompileKnobOpt::InlineColdCallsiteThreshold,
        CompileKnobOpt::InlineGrowth,
        CompileKnobOpt::OptIterations,
        CompileKnobOpt::Specializations,
        CompileKnobOpt::ClosureSpecializations,
        CompileKnobOpt::OptThreads,
        CompileKnobOpt::PredictableBranchThreshold,
        CompileKnobOpt::ProfileSummaryCutoffHot,
        CompileKnobOpt::ProfileSummaryCutoffCold,
        CompileKnobOpt::LogLevel,
        CompileKnobOpt::NoValidate,
        CompileKnobOpt::NoCache,
        CompileKnobOpt::MaxGeneratorRounds,
        CompileKnobOpt::Allocator,
        CompileKnobOpt::Feature,
        CompileKnobOpt::NoLint,
        CompileKnobOpt::Lint,
        CompileKnobOpt::LintGenerated,
    ];

    const fn spec(self) -> args::OptSpec {
        match self {
            Self::Output => args::OptSpec {
                long: None,
                short: Some('o'),
                value: Some("<file>"),
                desc: "Output file path (default: <input>.wasm)",
            },
            Self::Format => args::OptSpec {
                long: Some("format"),
                short: None,
                value: Some("<fmt>"),
                desc: "Output format: wasm, wat (default: guessed from -o extension)",
            },
            Self::WatToStdout => args::OptSpec {
                long: Some("wat-to-stdout"),
                short: None,
                value: None,
                desc: "Output WAT to stdout (shorthand for --format wat -o /dev/stdout)",
            },
            Self::World => args::WORLD_SPEC,
            Self::Help => args::HELP_SPEC,
        }
    }
}

fn format_usage() -> String {
    let mut buf = String::new();
    writeln!(buf, "Usage: wado compile [options] <file.wado>").unwrap();
    writeln!(buf).unwrap();
    writeln!(buf, "Compile a Wado source file to WebAssembly.").unwrap();
    writeln!(buf).unwrap();
    writeln!(buf, "Options:").unwrap();
    write!(
        buf,
        "{}",
        args::OptsHelp::default()
            .add(Opt::ALL, |o| o.spec())
            .add(Opt::KNOBS, |o| o.spec())
            .add(HostKnobOpt::ALL, |o| o.spec())
            .add(GraphKnobOpt::ALL, |o| o.spec())
            .add(EmbedOpt::WIT_ONLY, |o| o.spec())
            .add(args::ParamOpt::ALL, |o| o.spec())
            .with_developer_knobs()
            .render()
    )
    .unwrap();
    buf
}

pub fn parse_args(mut parser: lexopt::Parser) -> Result<CompileOptions, CliExit> {
    let usage = format_usage();
    let mut output: Option<String> = None;
    let mut format: Option<OutputFormat> = None;
    let mut input: Option<String> = None;
    let mut wat_to_stdout = false;
    let mut target_world: Option<String> = None;
    let mut knobs = CompileKnobs::default();
    let mut host = HostKnobs::default();
    let mut graph = GraphKnobs::default();
    let mut embed = EmbedOptions::default();
    while let Some(arg) = args::next_arg(&mut parser)? {
        if let Some(k) = args::match_opt(&arg, Opt::KNOBS, |k| k.spec()) {
            knobs.apply(k, &mut parser)?;
        } else if let Some(h) = args::match_opt(&arg, HostKnobOpt::ALL, |h| h.spec()) {
            host.apply(h);
        } else if let Some(d) = args::match_opt(&arg, DeveloperKnobOpt::ALL, |d| d.spec()) {
            knobs.apply_developer(d, &mut parser)?;
        } else if let Some(g) = args::match_opt(&arg, GraphKnobOpt::ALL, |g| g.spec()) {
            graph.apply(g);
        } else if let Some(p) = args::match_opt(&arg, args::ParamOpt::ALL, |p| p.spec()) {
            args::apply_param_opt(&mut knobs.params, p, &mut parser)?;
        } else if let Some(e) = args::match_opt(&arg, EmbedOpt::WIT_ONLY, |e| e.spec()) {
            embed.apply(e)?;
        } else if let Some(opt) = args::match_opt(&arg, Opt::ALL, |o| o.spec()) {
            match opt {
                Opt::Output => output = Some(args::require_string(&mut parser)?),
                Opt::Format => {
                    let fmt_str = args::require_string(&mut parser)?;
                    format = Some(OutputFormat::from_str(&fmt_str).ok_or_else(|| {
                        CliExit::error(format!("unknown format '{fmt_str}'. Use 'wasm' or 'wat'"))
                    })?);
                }
                Opt::WatToStdout => wat_to_stdout = true,
                Opt::World => target_world = Some(args::require_string(&mut parser)?),
                Opt::Help => return Err(CliExit::help(usage)),
            }
        } else if let Value(val) = arg {
            args::reject_multiple_inputs(&input)?;
            input = Some(val.to_string_lossy().into_owned());
        } else {
            return Err(args::unexpected_arg(arg, &usage));
        }
    }

    // `compile` is the file-scoped primitive: it takes one explicit `.wado`
    // file and never reads `wado.toml` to discover an entry or embed metadata.
    // Project builds (worlds, metadata, `build/<world>.wasm`) are `wado build`.
    let Some(input) = input else {
        return Err(CliExit::error_with_usage(
            "no input file specified; `wado compile` takes a single .wado file \
             (use `wado build` to build a project from wado.toml)",
            &usage,
        ));
    };
    if Path::new(&input).is_dir() {
        return Err(CliExit::error_with_usage(
            "`wado compile` takes a single .wado file, not a directory \
             (use `wado build` to build a project from wado.toml)",
            &usage,
        ));
    }

    Ok(CompileOptions {
        input,
        output,
        format,
        wat_to_stdout,
        knobs,
        host,
        graph,
        embed,
        target_world: Some(target_world.unwrap_or_else(|| DEFAULT_WORLD.to_string())),
        lib_world: None,
        manifest_driven: false,
        wado_host: None,
    })
}

pub struct TryCompileError {
    pub is_todo_module: bool,
    pub message: Option<String>,
}

impl TryCompileError {
    /// A failure before the compiler ran, printed as it is recorded.
    fn reported(message: String) -> Self {
        eprintln!("{message}");
        Self {
            is_todo_module: false,
            message: Some(message),
        }
    }
}

/// Compile without bailing. Used by the test runner so `#![TODO]` modules
/// can be observed (via `CompileFailure::is_todo_module`) rather than
/// aborting the whole batch.
pub async fn try_compile(
    filename: &str,
    flags: &CompileFlags,
) -> Result<wado_compiler::CompileResult, wado_compiler::CompileFailure> {
    try_compile_with_run_cache(filename, flags, None, None)
        .await
        .map_err(|e| wado_compiler::CompileFailure {
            is_todo_module: e.is_todo_module,
        })
}

/// `try_compile` with an optional [`RunCache`]. `wado test` passes one shared
/// across every fixture, so the run resolves each generator once and reads one
/// view of the tree; `None` keeps the per-host cache for single-file builds.
/// `memory` is what the compile shares with those running beside it.
pub(crate) async fn try_compile_with_run_cache(
    filename: &str,
    flags: &CompileFlags,
    run_cache: Option<Arc<RunCache>>,
    memory: Option<&Arc<MemoryGate>>,
) -> Result<wado_compiler::CompileResult, TryCompileError> {
    let path = Path::new(filename);
    let entry = entry_name(path).map_err(TryCompileError::reported)?;

    let source = Disk.read(path).map_err(|e| {
        TryCompileError::reported(format!("Error reading '{}': {e}", path.display()))
    })?;

    let base_path = path.parent().map(Path::to_path_buf).unwrap_or_default();
    let base_host = base_host(base_path.clone(), flags, run_cache);
    // The entry file never goes through `load_source`, so the watch would
    // otherwise miss the one file the caller named.
    base_host.run_cache().observe(path, None, source.as_bytes());
    // Load the entry's manifest once: it seeds both the host's index of the
    // dependencies the build imports and the Kiln pipeline's `[build-dependencies]` resolution.
    let manifest_pair = flags
        .package
        .manifest(path, &*base_host.run_cache())
        .map_err(|e| TryCompileError::reported(e.to_string()))?;
    let host = attach_manifest_and_component_deps(
        base_host,
        manifest_pair.as_ref(),
        &base_path,
        Acquisition::Build,
    )
    .await
    .map_err(|e| {
        TryCompileError::reported(format!("Error fetching component dependencies: {e}"))
    })?;

    let pipeline_outcome = maybe_run_pipeline(path, &host, flags.knobs.no_cache, manifest_pair)
        .await
        .map_err(|e| TryCompileError::reported(e.to_string()))?;
    let host = match memory {
        Some(gate) => host.placed_in(gate.enter()),
        None => host,
    };

    let options = compiler_options(path, flags, pipeline_outcome.invocations, &host)
        .map_err(TryCompileError::reported)?;

    wado_compiler::compile_with_options(&source, &host, entry, options)
        .await
        .map_err(|failure| TryCompileError {
            is_todo_module: failure.is_todo_module,
            message: render_error_diagnostics(&host.diagnostics()),
        })
}

/// The host a compile under `flags` loads its sources through, from
/// `base_path`.
fn base_host(
    base_path: PathBuf,
    flags: &CompileFlags,
    run_cache: Option<Arc<RunCache>>,
) -> FilesystemCompilerHost {
    let host = flags
        .knobs
        .host(base_path)
        .with_dev_dependencies(flags.dev_dependencies);
    let host = match &flags.owner {
        Some(owner) => host.owned_by(owner.clone()),
        None => host,
    };
    match run_cache {
        Some(cache) => host.with_shared_run_cache(cache),
        None => host,
    }
}

/// What the compiler is told under `flags` of a compile of `path`, whose
/// generators recorded `invocations`.
fn compiler_options(
    path: &Path,
    flags: &CompileFlags,
    invocations: InvocationIndex,
    host: &FilesystemCompilerHost,
) -> Result<wado_compiler::CompilerOptions, String> {
    let knobs = &flags.knobs;
    // A run recording the profile reads none: it would depend on the file it
    // rewrites, and no count depends on the markers a profile places.
    let profile = if flags.test_selection.workloads_only {
        None
    } else {
        entry_profile(path, knobs, flags.target_world.as_deref(), host)?
    };
    Ok(wado_compiler::CompilerOptions {
        target_world: flags.target_world.clone(),
        invocations,
        test_selection: flags.test_selection.clone(),
        lib_world: flags.lib_world.clone(),
        retain_wir: flags.retain_wir,
        embed_wit_contract: flags.embed_wit_contract.clone(),
        coverage: flags.coverage,
        profile,
        wado_host: flags.wado_host,
        ..knobs.compiler_options()
    })
}

/// The tests of one file or several, compiled into one component.
pub(crate) struct CompiledTests {
    pub(crate) wasm: Vec<u8>,
    /// It is the one file's, a `#![TODO]` module.
    pub(crate) is_todo_module: bool,
    /// What each file's outcome depends on, where none of it is untracked.
    pub(crate) reads: Option<Vec<Vec<Input>>>,
}

/// Compile the tests of `files`, all of one package, into one component
/// ([`wado_compiler::compile_tests`]), recording reads in `run_cache`, a view
/// of this compile's own. `None` where that fails, with nothing reported:
/// compiling each file alone says which is at fault.
pub(crate) async fn try_compile_tests(
    files: &[&Path],
    flags: &CompileFlags,
    run_cache: Arc<RunCache>,
    memory: &Arc<MemoryGate>,
) -> Option<CompiledTests> {
    let project = flags.package.manifest(files[0], &*run_cache).ok()??;
    let root = &project.root;
    let members = files
        .iter()
        .map(|file| {
            let inside = absolute(file).strip_prefix(absolute(root)).ok()?.to_owned();
            Some(WadoPath::of_host(&inside).ok()?.into_string())
        })
        .collect::<Option<Vec<String>>>()?;
    let package = wado_compiler::PackageSources {
        root: WadoPath::of_host(root).ok()?,
        members,
        given_worlds: BTreeMap::new(),
    };
    let host = attach_manifest_and_component_deps(
        base_host(root.clone(), flags, Some(Arc::clone(&run_cache))).holding_diagnostics(),
        Some(&project),
        root,
        Acquisition::Build,
    )
    .await
    .ok()?;
    let mut invocations = InvocationIndex::default();
    let mut settled = Settled::default();
    for (file, member) in files.iter().zip(&package.members) {
        run_member_pipeline(
            &package,
            member,
            file,
            &host,
            flags.knobs.no_cache,
            &project,
            &mut settled,
            &mut invocations,
        )
        .await
        .ok()?;
    }
    host.settle_pins();
    let host = host.placed_in(memory.enter());
    let options = compiler_options(files[0], flags, invocations, &host).ok()?;
    let result = wado_compiler::compile_tests(&host, package, options)
        .await
        .ok()?;
    host.print_held();
    let modules: Vec<IndexSet<PathBuf>> = result
        .member_modules
        .iter()
        .map(|loaded| {
            loaded
                .iter()
                .map(|path| absolute(&root.join(path)))
                .collect()
        })
        .collect();
    Some(CompiledTests {
        wasm: result.wasm,
        is_todo_module: false,
        reads: run_cache.reads_by_member(&modules),
    })
}

/// The profile a compile of the entry `path` applies: the one `wado test --pgo`
/// records its workloads into, where `-f pgo` is in force. The compile depends
/// on that file, there or not, so a cached build follows it.
pub(crate) fn entry_profile(
    path: &Path,
    knobs: &CompileKnobs,
    target_world: Option<&str>,
    host: &FilesystemCompilerHost,
) -> Result<Option<Arc<Profile>>, String> {
    let test_world = target_world == Some(TEST_WORLD);
    let parsed = CodegenFlags::parse(&knobs.codegen_flags, knobs.compiler_opt_level(), test_world);
    // An unknown flag is the compile's to report.
    let Ok(CodegenFlags { pgo, .. }) = parsed else {
        return Ok(None);
    };
    if !pgo.applies() {
        return Ok(None);
    }
    let Some(file) = profile_file(path) else {
        return Ok(None);
    };
    let text = match fs::read_to_string(&file) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            host.run_cache().observe_absent(&file);
            if pgo == Pgo::Requested {
                Logger::new(host, knobs.log_level).info(format!(
                    "-f pgo: no profile at {}, so none is applied",
                    file.display()
                ));
            }
            return Ok(None);
        }
        Err(e) => return Err(format!("Error reading '{}': {e}", file.display())),
    };
    // The bytes compiled, so an edit mid-run is reported as a source's is.
    host.run_cache().observe(&file, None, text.as_bytes());
    pgo::parse(&text)
        .map(|profile| Some(Arc::new(profile)))
        .map_err(|e| format!("{}: {e}", file.display()))
}

/// The errors among `diagnostics`, one per line as `wado compile` prints them.
pub(crate) fn render_error_diagnostics(diagnostics: &[Diagnostic]) -> Option<String> {
    let rendered: Vec<String> = diagnostics
        .iter()
        .filter(|d| d.severity.is_error())
        .map(Diagnostic::located_message)
        .collect();
    (!rendered.is_empty()).then(|| rendered.join("\n"))
}

/// Compile a Wado source file and return the produced wasm bytes. On
/// failure, the host has already printed diagnostics — the returned
/// `CliExit::silent_failure` only carries the exit code.
pub async fn compile(filename: &str, flags: &CompileFlags) -> Result<Vec<u8>, CliExit> {
    try_compile(filename, flags)
        .await
        .map(|result| result.wasm)
        .map_err(|_| CliExit::silent_failure(1))
}

/// Compile `filename`, and say what the compile read where none of it is
/// untracked.
pub(crate) async fn compile_recording_reads(
    filename: &str,
    flags: &CompileFlags,
) -> Result<(wado_compiler::CompileResult, Option<Vec<Input>>), CliExit> {
    let scope = RunCache::new().scoped();
    let result = try_compile_with_run_cache(filename, flags, Some(Arc::clone(&scope)), None)
        .await
        .map_err(|_| CliExit::silent_failure(1))?;
    Ok((result, scope.reads()))
}

/// Seed `host` with the index of the dependencies it imports, derived from `manifest_pair`
/// (anchored at `base_path`), or return it unchanged when there is no
/// manifest. Shared by `compile`, `check`, and the `query` adapter so every
/// entry point attaches dependency resolution identically.
pub(crate) fn attach_manifest_deps(
    host: FilesystemCompilerHost,
    project: Option<&manifest::ProjectManifest>,
    base_path: &Path,
) -> FilesystemCompilerHost {
    let host = host.in_project(project);
    match project {
        Some(project) => {
            let index = wado_lsp::host::dependency_index_from(
                &project.manifest,
                host.dev_dependencies(),
                &project.root,
                base_path,
                &host.build_lock(),
                &*host.run_cache(),
            );
            host.with_dependency_index(index)
        }
        None => host,
    }
}

/// Like [`attach_manifest_deps`], plus resolving registry dependencies as
/// prebuilt components so `use { X } from "ns:pkg"` resolves across the CM
/// boundary. The inline sources of the modules a build reaches are acquired
/// as the Kiln walk finds them ([`prepare_kiln`]).
///
/// Either `tier` pulls whatever is missing and resolves an unpinned version
/// afresh, recording it in the lock; [`Acquisition::Analysis`] degrades a
/// failure to an `unresolved` hint. A warm, pinned project touches no network.
pub(crate) async fn attach_manifest_and_component_deps(
    base_host: FilesystemCompilerHost,
    project: Option<&manifest::ProjectManifest>,
    base_path: &Path,
    tier: Acquisition,
) -> Result<FilesystemCompilerHost, String> {
    let base_host = base_host.in_project(project);
    let (lock, index) = manifest_and_component_index(&base_host, project, base_path, tier).await?;
    Ok(base_host.with_dependency_index(index).acquiring(tier, lock))
}

/// Build the [`DependencyIndex`] for `project` (path deps + offline registry
/// resolution via the shared `dependency_index_from`), under the lock of the
/// package `host` builds for, then acquire the cold entries per `tier`.
async fn manifest_and_component_index(
    host: &FilesystemCompilerHost,
    project: Option<&manifest::ProjectManifest>,
    base_path: &Path,
    tier: Acquisition,
) -> Result<(RootLock, wado_compiler::DependencyIndex), String> {
    let run = host.run_cache();
    let files: &dyn PackageFiles = &*run;
    // Acquire for every package of the build, the consumer's and each source
    // dependency's at any depth, before indexing it, so the offline pass finds
    // their git worktrees warm.
    let owner = host.owner();
    keep_lock(
        tier,
        refresh_lock(owner.root().unwrap_or(base_path), &run).await,
    )?;
    let lock = host.build_lock();
    let index = match project {
        Some(project) => {
            acquired_index(
                &project.manifest,
                host.dev_dependencies(),
                &project.root,
                base_path,
                &lock,
                tier,
                files,
            )
            .await?
        }
        None => wado_compiler::DependencyIndex::default(),
    };

    keep_lock(tier, record_resolved(&lock, &run))?;
    Ok((lock, index))
}

/// Acquire the inline sources among `uses`, the package imports a walk through
/// `host` found, that the build has not: each pulled or materialized as its
/// lock pins it, and answered in the index of the package whose module writes
/// it. True when that resolved one, so a walk again reaches what it could not.
async fn acquire_inline_sources(
    host: &FilesystemCompilerHost,
    harvested: &Harvested,
) -> Result<bool, String> {
    let Some((tier, lock)) = host.acquisition() else {
        return Ok(false);
    };
    let mut by_site = wado_compiler::hashmap::IndexMap::<_, Vec<(String, &PackageUse)>>::default();
    for package_use in &harvested.package_uses {
        let clause = written_clause(package_use, harvested);
        if !host.acquired_inline(&package_use.site, &clause) {
            by_site
                .entry(&package_use.site)
                .or_default()
                .push((clause, package_use));
        }
    }
    let run = host.run_cache();
    let files: &dyn PackageFiles = &*run;
    let base = host.index_base();
    let mut resolved_more = false;
    for (site, clauses) in by_site {
        let manifest_path = match site {
            PackageUseSite::Root => host.dependency_index().manifest.map(|m| m.path),
            PackageUseSite::Manifest(path) => Some(path.clone()),
            PackageUseSite::Lib(_) | PackageUseSite::Unpackaged => None,
        };
        let manifest = match manifest_path {
            Some(path) => manifest_in(
                Path::new(&path)
                    .parent()
                    .expect("a manifest is in a directory"),
                files,
            )
            .map_err(|e| e.to_string())?,
            None => None,
        };
        let (clauses, uses): (Vec<String>, Vec<&PackageUse>) = clauses.into_iter().unzip();
        let acquired = inline_index(
            &uses,
            harvested,
            manifest.as_ref(),
            base,
            &lock,
            tier,
            files,
        )
        .await?;
        resolved_more |= !acquired.resolved.is_empty() || !acquired.components.is_empty();
        host.adopt_inline(site.clone(), clauses, acquired)?;
    }
    keep_lock(tier, record_resolved(&lock, &run))?;
    Ok(resolved_more)
}

/// `package_use` as written: its specifier and its `with` clause, whose values
/// a source dependency's are strings, and for a `path` source the directory of
/// the module writing it, which the path is relative to.
fn written_clause(package_use: &PackageUse, harvested: &Harvested) -> String {
    let use_decl = &package_use.use_decl;
    let mut clause = use_decl.source.value.clone();
    for (key, entry) in use_decl.attributes.iter().flat_map(|a| &a.entries) {
        clause.push_str(&format!(" {key}={:?}", entry.value.as_str()));
    }
    if use_decl
        .attributes
        .as_ref()
        .and_then(ImportAttributes::path)
        .is_some()
    {
        clause.push_str(&format!(
            " in {}",
            harvested.module_dir(&package_use.module).display()
        ));
    }
    clause
}

/// What the inline sources among `uses`, imports of the modules of the package
/// whose manifest is `manifest`, resolve to, keyed from `base_path`: each
/// registry component pulled, and each git or path package materialized and
/// indexed with what it depends on.
async fn inline_index(
    uses: &[&PackageUse],
    harvested: &Harvested,
    manifest: Option<&wado_manifest::Manifest>,
    base_path: &Path,
    lock: &RootLock,
    tier: Acquisition,
    files: &dyn PackageFiles,
) -> Result<wado_compiler::DependencyIndex, String> {
    let mut index = wado_compiler::DependencyIndex::default();
    let mut entries = Vec::new();
    for package_use in uses {
        let Some(inline) = inline_path(&package_use.use_decl, manifest)? else {
            continue;
        };
        if let DeclaringModule::Reached(identity) = &package_use.module
            && is_remote(identity)
        {
            return Err(format!(
                "dependency {:?}: a remote module names no local `path`",
                inline.name
            ));
        }
        // Folded as text: `..` after a symlinked directory climbs its spelling.
        let dir = absolute(&harvested.module_dir(&package_use.module).join(&inline.path));
        let entry = keyed_lib_entry(&inline.name, None, &dir, files)?;
        bind(
            &mut index,
            Binding::Source,
            inline.name,
            dependency_key(&entry, base_path),
        )?;
        entries.push(entry);
    }
    let uses: Vec<&UseDecl> = uses.iter().map(|u| &u.use_decl).collect();
    let components = resolve_inline_component_dependencies(&uses, manifest, lock, tier).await?;
    adopt_components(&mut index, components)?;
    // A git source is source: its materialized entry compiles in.
    let git = resolve_inline_git_dependencies(&uses, manifest, lock, tier).await?;
    for (name, path) in git.resolved {
        let entry = PathBuf::from(path);
        bind(
            &mut index,
            Binding::Source,
            name,
            dependency_key(&entry, base_path),
        )?;
        entries.push(entry);
    }
    index.unresolved.extend(git.unresolved);
    acquire_and_index(&mut index, entries, base_path, lock, tier, files).await?;
    Ok(index)
}

/// What keeping the lock came to, per `tier`. An analysis reads the lock in
/// memory, so one it cannot write warns rather than stops, and a refusal under
/// `--locked` fails the run at its end; one it cannot read is reported against
/// each dependency it pins.
///
/// # Errors
///
/// Why the lock could not be kept, on [`Acquisition::Build`].
fn keep_lock(tier: Acquisition, kept: Result<(), String>) -> Result<(), String> {
    match kept {
        Err(e) if tier == Acquisition::Analysis => {
            eprintln!("warning: wado.lock not kept: {e}");
            Ok(())
        }
        kept => kept,
    }
}

/// The index of the package at `root`, whose manifest is `manifest`, importing
/// what `dev` says, keyed from `base_path` and pinned by `lock`, with what it
/// and each source dependency it reaches depend on acquired per `tier`.
pub(crate) async fn acquired_index(
    manifest: &wado_manifest::Manifest,
    dev: DevDependencies,
    root: &Path,
    base_path: &Path,
    lock: &RootLock,
    tier: Acquisition,
    files: &dyn PackageFiles,
) -> Result<wado_compiler::DependencyIndex, String> {
    let own = acquire_package(manifest, dev, root, lock, tier, files).await?;
    let (mut index, entries) =
        wado_lsp::host::package_index(manifest, dev, root, base_path, lock, files);
    adopt_components(&mut index, own)?;
    acquire_and_index(&mut index, entries, base_path, lock, tier, files).await?;
    Ok(index)
}

/// Acquire what each package a walk through `host` reached, and no manifest
/// declares, depends on, as the declared ones were before the walk. True when
/// that resolved a dependency the walk found unresolved, so the walk saw less
/// than is there.
async fn acquire_undeclared_packages(host: &FilesystemCompilerHost) -> Result<bool, String> {
    let Some((tier, lock, unacquired)) = host.unacquired_packages() else {
        return Ok(false);
    };
    let run = host.run_cache();
    let mut resolved_more = false;
    for (read, offline) in unacquired {
        let root = Path::new(&read.root);
        // A manifest that cannot be read names nothing to acquire, and its
        // offline index already says why.
        let acquired = if let Ok(Some(manifest)) = manifest_in(root, &*run) {
            let acquired = acquired_index(
                &manifest,
                DevDependencies::Excluded,
                root,
                &read.base,
                &lock,
                tier,
                &*run,
            )
            .await?;
            keep_lock(tier, record_resolved(&lock, &run))?;
            acquired
        } else {
            host.adopt_acquired(read, offline);
            continue;
        };
        resolved_more |= resolves_more(&offline, &acquired);
        host.adopt_acquired(read, acquired);
    }
    Ok(resolved_more)
}

/// Whether `acquired` resolves a dependency `offline` does not. Acquisition
/// only adds resolutions, so the count says it, whatever a newly reached
/// package leaves unresolved of its own.
fn resolves_more(
    offline: &wado_compiler::DependencyIndex,
    acquired: &wado_compiler::DependencyIndex,
) -> bool {
    resolved_count(acquired) > resolved_count(offline)
}

/// How many dependencies `index` and the packages it reaches resolve.
fn resolved_count(index: &wado_compiler::DependencyIndex) -> usize {
    let own = index.resolved.len() + index.components.len();
    own + index.packages.values().map(resolved_count).sum::<usize>()
}

/// Add to `index.packages` the package of each entry module in `entries`, and
/// of each source dependency those reach, at any depth, each acquired before
/// its own dependencies are listed, since a git one only resolves once
/// materialized.
async fn acquire_and_index(
    index: &mut wado_compiler::DependencyIndex,
    entries: Vec<PathBuf>,
    base_path: &Path,
    lock: &RootLock,
    tier: Acquisition,
    files: &dyn PackageFiles,
) -> Result<(), String> {
    let mut walk = PackageWalk::new(entries, base_path, lock, files);
    while let Some(package) = walk.next(index) {
        let fetched = acquire_package(
            &package.manifest,
            DevDependencies::Excluded,
            &package.root,
            lock,
            tier,
            files,
        )
        .await?;
        adopt_components(walk.index(index, package), fetched)?;
    }
    Ok(())
}

/// Acquire per `tier` what the package at `root`, whose manifest is
/// `manifest`, depends on among what its build imports, as `dev` says, as
/// `lock` pins it: its git worktrees materialized, so the offline git arm
/// resolves them without a separate `wado fetch`, and its registry components
/// pulled. On the analysis tier a failure leaves each git dependency
/// unresolved, with the reason.
async fn acquire_package(
    manifest: &wado_manifest::Manifest,
    dev: DevDependencies,
    root: &Path,
    lock: &RootLock,
    tier: Acquisition,
    files: &dyn PackageFiles,
) -> Result<Resolution, String> {
    let git_unresolved: Vec<(String, String)> =
        match materialize_git_dependencies(manifest, dev, root, lock, files).await {
            Ok(()) => Vec::new(),
            Err(e) if tier == Acquisition::Analysis => manifest
                .imported(dev)
                .filter(|(_, dep)| matches!(dep.source, DependencySource::Git { .. }))
                .map(|(name, _)| (name.clone(), e.clone()))
                .collect(),
            Err(e) => return Err(e),
        };
    let has_registry_dep = manifest
        .imported(dev)
        .any(|(_, d)| matches!(d.source, DependencySource::Registry { .. }));
    let mut out = if has_registry_dep {
        fetch_component_dependencies(manifest, dev, root, tier, lock, files).await?
    } else {
        Resolution::default()
    };
    out.unresolved.extend(git_unresolved);
    Ok(out)
}

/// Upgrade the registry dependencies the offline pass left cold in `index`
/// with the components `fetched` pulled, clearing their stale hints.
///
/// # Errors
///
/// A specifier `fetched` binds to another package than `index` does.
fn adopt_components(
    index: &mut wado_compiler::DependencyIndex,
    fetched: Resolution,
) -> Result<(), String> {
    for (name, path) in fetched.resolved {
        bind(index, Binding::Component, name, path)?;
    }
    index.unresolved.extend(fetched.unresolved);
    Ok(())
}

/// Materialize the worktree of every git dependency the build of the package
/// at `root`, whose manifest is `manifest`, imports, as `dev` says, so the
/// build path reads a git dep straight from the warm cache — no separate
/// `wado fetch`; a warm package is a fast no-op inside [`materialize_pinned`].
/// Where `lock` pins one of them not, the package's dependencies are resolved
/// afresh, for [`record_resolved`] to write down.
async fn materialize_git_dependencies(
    manifest: &wado_manifest::Manifest,
    dev: DevDependencies,
    root: &Path,
    lock: &RootLock,
    files: &dyn PackageFiles,
) -> Result<(), String> {
    lock.declare_git(root, manifest, dev)?;
    let git: Vec<_> = manifest
        .imported(dev)
        .filter_map(|(name, dep)| match &dep.source {
            DependencySource::Git { url, directory, .. } => {
                Some((name, dep, git_lock_id(url, directory.as_deref())))
            }
            DependencySource::Path { .. }
            | DependencySource::Registry { .. }
            | DependencySource::Workspace => None,
        })
        .collect();
    let mut locked = lock.git_pins()?;
    // Two keys may name one package, so each reads its pin without taking it.
    let unpinned = git
        .iter()
        .any(|(_, dep, id)| locked.get(id).is_none_or(|pin| !admits(&dep.source, pin)));
    if unpinned {
        resolve_afresh(manifest, dev, root, lock, &[], files).await?;
        locked = lock.git_pins()?;
    }
    let taken: Vec<_> = git
        .into_iter()
        .map(|(name, _, id)| {
            (
                name,
                locked
                    .get(&id)
                    .cloned()
                    .expect("every git dependency is pinned"),
            )
        })
        .collect();
    lock.take(taken.iter().map(|(_, pin)| pin.clone()).collect())
        .map_err(|e| format!("{}: {e}", root.display()))?;
    for (name, pin) in taken {
        materialize_pinned(&pin)
            .await
            .map_err(|e| format!("materializing git dependency {name:?}: {e}"))?;
    }
    Ok(())
}

/// Everything one entry's Kiln generators need to run: the invocations, the
/// manifest they are anchored in, the provider that resolves their generators,
/// and a host rebased on the manifest root.
pub(crate) struct KilnSetup {
    pub manifest_root: PathBuf,
    pub invocations: Vec<wado_compiler::kiln::Invocation>,
    pub provider: CliGeneratorProvider,
    /// Kiln paths (`from`, `inputs`, `output_dir`) are anchored at the manifest
    /// root, so schemas must be loaded relative to it — not the entry file's
    /// directory, where the main compile host is based.
    pub host: FilesystemCompilerHost,
    /// Loader identities the harvested index is remapped onto.
    identities: wado_compiler::hashmap::IndexMap<String, String>,
    no_cache: bool,
}

/// What a Kiln pipeline inherits from the run it belongs to: the project it
/// resolves against, and the generator chain it continues.
#[derive(Debug, Clone)]
pub(crate) struct KilnRun {
    pub project: Option<manifest::ProjectManifest>,
    pub no_cache: bool,
    /// How many rounds of generation each pipeline of the run may take.
    pub generator_rounds: u32,
    pub stale_outputs: StaleOutputs,
    /// The generators being compiled, outermost first. A generator whose source
    /// reaches itself has no order to run in, so finding it here is the cycle.
    pub active: Arc<Mutex<Vec<String>>>,
    /// The root every clause of the run is anchored at and writes under: the
    /// one the build starts from, so a generator's own clauses write into the
    /// build's tree, never the generator's: its [`BuildOwner`]'s. `None` for a
    /// build in no package, anchored at its entry's directory.
    pub output_root: Option<PathBuf>,
    /// The build's lock, which every generator of the run, and every package
    /// one depends on, is taken through, so the build takes one pin of each.
    pub lock: RootLock,
    /// How far the run acquires what a generator's source depends on.
    pub tier: Acquisition,
}

impl KilnRun {
    /// The run of the generators a build of `project` reaches through `host`,
    /// under its [`FilesystemCompilerHost::build_lock`].
    pub(crate) fn entry(
        project: Option<manifest::ProjectManifest>,
        no_cache: bool,
        host: &FilesystemCompilerHost,
    ) -> Self {
        let (tier, lock) = host
            .acquisition()
            .unwrap_or_else(|| (Acquisition::Build, host.build_lock()));
        Self {
            output_root: host.owner().root().map(Path::to_path_buf),
            project,
            no_cache,
            generator_rounds: host.generator_rounds(),
            stale_outputs: host.stale_outputs(),
            active: Arc::new(Mutex::new(Vec::new())),
            lock,
            tier,
        }
    }
}

/// The modules Kiln walks have harvested, by their path from the package root.
/// A walk passes over them: their clauses ran with the walk that reached them.
pub(crate) type Settled = IndexSet<String>;

/// Walk from `entry_file` past the modules in `settled`, which then holds
/// those the walk reached, and into the outputs `redirects` names, acquiring
/// what each package and inline source it reaches depends on. Acquiring may
/// reach modules the walk could not, so it walks again until it reaches
/// nothing new. `own` is the entry's package.
pub(crate) async fn walk_acquiring(
    entry_file: &Path,
    entry_identity: Option<&EntryName>,
    manifest_root: &Path,
    own: &ClausePackage,
    host: &FilesystemCompilerHost,
    settled: &mut Settled,
    redirects: &wado_compiler::kiln::InvocationIndex,
) -> Result<Harvested, PipelineError> {
    let unwalked = settled.clone();
    loop {
        let harvested = collect_inline_invocations_for_entry_with_identities(
            entry_file,
            entry_identity,
            manifest_root,
            own,
            host,
            settled,
            redirects,
        )
        .await;
        let undeclared = acquire_undeclared_packages(host)
            .await
            .map_err(PipelineError::Acquisition)?;
        let inline = acquire_inline_sources(host, &harvested)
            .await
            .map_err(PipelineError::Acquisition)?;
        if !undeclared && !inline {
            host.record_walk_failures(&harvested.unread);
            return Ok(harvested);
        }
        settled.clone_from(&unwalked);
    }
}

/// Collect the inline `with { generator: { ... } }` clauses `entry_file`
/// declares, and those of the outputs `redirects` names, and assemble
/// everything the Kiln pipeline needs to run the ones declared at a site `ran`
/// does not hold, past the modules in `settled`, which then holds those the
/// walk reached. `ran` gains the sites run. `Ok(None)` when no clause is left
/// to run.
///
/// Shared by every round of [`generate`], so every tier resolves generators
/// through one identical setup.
async fn prepare_kiln(
    entry_file: &Path,
    entry_identity: Option<&EntryName>,
    host: &FilesystemCompilerHost,
    run: &KilnRun,
    settled: &mut Settled,
    redirects: &wado_compiler::kiln::InvocationIndex,
    ran: &mut RanSites,
) -> Result<Option<KilnSetup>, PipelineError> {
    let KilnRun {
        project,
        no_cache,
        generator_rounds: _,
        stale_outputs: _,
        active,
        output_root,
        lock,
        tier: _,
    } = run.clone();
    let entry_dir = entry_file
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    // A file outside any package has only its entry's directory to stand on.
    let package_root = project
        .as_ref()
        .map(|p| p.root.clone())
        .unwrap_or(entry_dir);
    // Every invocation is anchored at the root the build starts from, so one
    // schema keeps one identity however the pipeline was reached, and what a
    // generator's own clause makes lands in that build's tree.
    let manifest_root = output_root.unwrap_or_else(|| package_root.clone());
    let foreign = absolute(&manifest_root) != absolute(&package_root);
    // A generator in no package names its files from the build's root.
    let own = match &project {
        Some(project) if foreign => ClausePackage::new(
            relative_path(&absolute(&manifest_root), &absolute(&project.root)),
            project.manifest.package.as_ref().map(Package::coordinate),
        ),
        Some(_) | None => ClausePackage::default(),
    };
    let Harvested {
        invocations,
        identities,
        packages,
        diagnostics: inline_diagnostics,
        ..
    } = walk_acquiring(
        entry_file,
        entry_identity,
        &manifest_root,
        &own,
        host,
        settled,
        redirects,
    )
    .await?;

    // Fail on a malformed clause here, with its own diagnostics, so the clear
    // error is not buried under the downstream failure of the unredirected
    // `use` falling through to the lexer.
    let inline_errors = emit_counting_errors(host, inline_diagnostics);
    if inline_errors > 0 {
        return Err(PipelineError::InlineClause(inline_errors));
    }

    let invocations = unrun(invocations, &identities, ran);
    if invocations.is_empty() {
        return Ok(None);
    }
    // A nested generator's package is a dependency of the package whose lock
    // pins the run, as a path dependency is.
    let has_project = project.is_some();
    let nested_package = has_project && foreign;
    let manifest = project.map_or_else(empty_manifest, |p| p.manifest);
    let files = host.run_cache();
    let mut package_manifests = wado_compiler::hashmap::IndexMap::default();
    for invocation in &invocations {
        let Some(path) = packages.get(&invocation.decl_site().module) else {
            continue;
        };
        let path = path.as_deref();
        if !package_manifests.contains_key(&path) {
            let root = path.and_then(|path| Path::new(path).parent());
            let manifest = match root {
                Some(root) => manifest_in(root, &*files)
                    .map_err(manifest_error)?
                    .map(|m| (root.to_path_buf(), m)),
                None => None,
            };
            package_manifests.insert(path, manifest);
        }
    }
    let own_package = has_project.then_some((package_root.as_path(), &manifest));
    // Each invocation beside the package governing its file, whose manifest
    // names its generator. One another package declares writes into the
    // build's tree, since that package's tree is not this run's to write.
    let mut sited = Vec::with_capacity(invocations.len());
    for mut invocation in invocations {
        let package = if let Some(path) = packages.get(&invocation.decl_site().module) {
            invocation.write_into_consumer();
            let package = package_manifests[&path.as_deref()].as_ref();
            package.map(|(root, m)| (root.as_path(), m))
        } else {
            if foreign {
                invocation.write_into_consumer();
            }
            own_package
        };
        compile_path_generator(&mut invocation, package, &manifest_root, &*files)
            .map_err(manifest_error)?;
        sited.push((invocation, package));
    }
    // Every other generator a clause names is resolved here, through the
    // manifest governing its file, so what runs is the pin the lock holds.
    let mut clauses = Vec::new();
    for (at, (invocation, package)) in sited.iter().enumerate() {
        let wado_compiler::kiln::GeneratorModule::Spec(spec) = &invocation.module else {
            continue;
        };
        let module = &invocation.decl_site().module;
        let clause = clause_generator(
            spec,
            package.map(|(_, m)| m),
            &declared_in(module, *package),
        )
        .map_err(|message| PipelineError::Provider {
            invocation: invocation.decl_site().synthetic_id.clone(),
            source: ProviderError::Unsupported {
                message: format!("kiln: {message}"),
            },
        })?;
        clauses.push((at, clause));
    }
    let generators = {
        let beyond: Vec<&wado_manifest::Manifest> = package_manifests
            .values()
            .flatten()
            .map(|(_, m)| m)
            .chain(nested_package.then_some(&manifest))
            .collect();
        let named: Vec<_> = clauses.iter().map(|(_, clause)| clause.clone()).collect();
        keep_generator_pins(&lock, &manifest_root, &host.run_cache(), &named, &beyond)
            .await
            .map_err(PipelineError::Acquisition)?
    };
    for (at, clause) in clauses {
        let invocation = &mut sited[at].0;
        let wado_compiler::kiln::GeneratorModule::Spec(spec) = &invocation.module else {
            unreachable!("a clause names a generator by its spec");
        };
        invocation.module = pinned_spec(&spec.spec, clause.id(), &generators);
    }
    let mut invocations: Vec<_> = sited
        .into_iter()
        .map(|(invocation, _)| invocation)
        .collect();
    rewrite_local_dir_modules(&mut invocations, &manifest_root, &*files).map_err(manifest_error)?;
    let invocations = merge_across_packages(invocations).map_err(|disagreements| {
        PipelineError::InlineClause(emit_counting_errors(host, disagreements))
    })?;
    // A generator's outputs are products of this run, not a tree moving under
    // it. Declared here but applied when the watch is asked, so the order
    // fixtures compile in does not matter.
    for invocation in &invocations {
        host.run_cache()
            .inputs()
            .mark_generated_dir(manifest_root.join(invocation.output_dir.as_str()));
    }
    let provider = CliGeneratorProvider::new(manifest_root.clone())
        .with_run_cache(host.run_cache())
        .with_no_cache(no_cache)
        .with_active(active)
        .with_run(KilnRun {
            output_root: Some(manifest_root.clone()),
            ..run.clone()
        })
        .with_log_level(host.log_level())
        .with_developer_options(host.developer_options().clone())
        .with_generators(generators);
    let kiln_host = host.rebased(manifest_root.clone());
    Ok(Some(KilnSetup {
        manifest_root,
        invocations,
        provider,
        host: kiln_host,
        identities,
        no_cache,
    }))
}

impl KilnSetup {
    /// Run the harvested invocations, writing what they produce. What they
    /// leave stale is the caller's to reconcile once every round has run.
    pub(crate) async fn run(&mut self) -> Result<PipelineOutcome, PipelineError> {
        run_generators(
            &self.manifest_root,
            &self.host,
            &self.provider,
            std::mem::take(&mut self.invocations),
            self.no_cache,
        )
        .await
    }

    /// Remap a pipeline's harvested index onto the loader identities collected
    /// with the invocations, reporting any redirect that two declarations
    /// disagree on through `host`.
    pub(crate) fn remap_conflicts(
        &self,
        invocations: &mut wado_compiler::kiln::InvocationIndex,
        host: &FilesystemCompilerHost,
    ) -> Result<(), PipelineError> {
        let conflicts = remap_and_report_conflicts(invocations, &self.identities, host);
        if conflicts > 0 {
            return Err(PipelineError::RedirectConflict(conflicts));
        }
        Ok(())
    }
}

/// Collect inline `with { generator: { ... } }` clauses from `entry_file`
/// (and any sibling manifest's directory if one is found), then drive the
/// Kiln pipeline via [`run_pipeline`]. Returns `Ok(PipelineOutcome::default())`
/// when no inline clauses were collected.
///
/// Errors from [`run_pipeline`] are surfaced unchanged; the caller decides
/// whether to abort or continue (e.g. for consume-only mode, a stale-cache
/// warning is not fatal).
pub(crate) async fn maybe_run_pipeline(
    entry_file: &Path,
    host: &FilesystemCompilerHost,
    no_cache: bool,
    project: Option<manifest::ProjectManifest>,
) -> Result<PipelineOutcome, PipelineError> {
    Box::pin(maybe_run_pipeline_for(
        entry_file,
        None,
        host,
        no_cache,
        project,
        &mut Settled::default(),
    ))
    .await
}

/// [`maybe_run_pipeline`] for an entry the compile that follows names
/// `entry_identity` rather than by its path, past the modules in `settled`.
pub(crate) async fn maybe_run_pipeline_for(
    entry_file: &Path,
    entry_identity: Option<&EntryName>,
    host: &FilesystemCompilerHost,
    no_cache: bool,
    project: Option<manifest::ProjectManifest>,
    settled: &mut Settled,
) -> Result<PipelineOutcome, PipelineError> {
    let run = KilnRun::entry(project, no_cache, host);
    let outcome = Box::pin(generate(entry_file, entry_identity, host, &run, settled)).await?;
    host.settle_pins();
    Ok(outcome)
}

/// Run the generators `member` of `package`, the file at `file`, reaches past
/// the modules in `settled`, and fold what they recorded into `invocations`.
/// `host` stands at the package's root.
pub(crate) async fn run_member_pipeline(
    package: &wado_compiler::PackageSources,
    member: &str,
    file: &Path,
    host: &FilesystemCompilerHost,
    no_cache: bool,
    project: &manifest::ProjectManifest,
    settled: &mut Settled,
    invocations: &mut InvocationIndex,
) -> Result<(), PipelineError> {
    // The walk names what the member imports from the member's directory, so
    // the host placing those modules in packages must stand there too.
    let member_dir = file.parent().expect("a member names a file");
    let identity = package.member_entry(member);
    let outcome = Box::pin(maybe_run_pipeline_for(
        file,
        Some(&identity),
        &host.rebased(member_dir.to_path_buf()),
        no_cache,
        Some(project.clone()),
        settled,
    ))
    .await?;
    package.adopt_member_invocations(member, &identity, &outcome.invocations, invocations);
    Ok(())
}

/// Run the generators `entry_file` reaches, round after round: each walks what
/// the rounds before it wrote and runs the clauses none of them ran, until a
/// walk finds none. `settled` ends holding the modules the last walk reached.
async fn generate(
    entry_file: &Path,
    entry_identity: Option<&EntryName>,
    host: &FilesystemCompilerHost,
    run: &KilnRun,
    settled: &mut Settled,
) -> Result<PipelineOutcome, PipelineError> {
    let unwalked = settled.clone();
    let mut outcome = PipelineOutcome::default();
    let mut ran = RanSites::default();
    // Every round writes under the one root its run anchors.
    let mut root: Option<PathBuf> = None;
    let mut rounds = 0;
    loop {
        settled.clone_from(&unwalked);
        let redirects = &outcome.invocations;
        let Some(mut kiln) = prepare_kiln(
            entry_file,
            entry_identity,
            host,
            run,
            settled,
            redirects,
            &mut ran,
        )
        .await?
        else {
            if let Some(root) = root
                && run.stale_outputs == StaleOutputs::Deleted
            {
                outcome.reconcile(&root)?;
            }
            return Ok(outcome);
        };
        root = Some(kiln.manifest_root.clone());
        if rounds == run.generator_rounds {
            return Err(PipelineError::Unsettled {
                limit: rounds,
                pending: kiln.invocations.iter().map(primary_from).collect(),
            });
        }
        rounds += 1;
        let mut round = kiln.run().await?;
        kiln.remap_conflicts(&mut round.invocations, host)?;
        outcome.absorb(round);
    }
}

/// `base_host` with what a build of `path` loads through: the dependencies of
/// `project`, the manifest nearest it, and the Kiln invocations the entry's
/// generators produce. `subcommand` names the failure it reports. `settled`
/// gains the modules the Kiln walk reached.
pub(crate) async fn build_load(
    path: &Path,
    project: Option<manifest::ProjectManifest>,
    base_host: FilesystemCompilerHost,
    no_cache: bool,
    subcommand: &str,
    settled: &mut Settled,
) -> Result<(FilesystemCompilerHost, wado_compiler::kiln::InvocationIndex), CliExit> {
    let base_path = path.parent().map(Path::to_path_buf).unwrap_or_default();
    let host = attach_manifest_and_component_deps(
        base_host,
        project.as_ref(),
        &base_path,
        Acquisition::Build,
    )
    .await
    .map_err(CliExit::error)?;
    let outcome = Box::pin(maybe_run_pipeline_for(
        path, None, &host, no_cache, project, settled,
    ))
    .await
    .map_err(|e| pipeline_exit(e, subcommand))?;
    Ok((host, outcome.invocations))
}

/// What a compile calls the entry module at `path`.
///
/// # Errors
///
/// `path` spells no Wado path.
pub(crate) fn entry_name(path: &Path) -> Result<EntryName, String> {
    EntryName::of_host(path).map_err(|reason| format!("{}: {reason}", path.display()))
}

/// The source of the entry module `path` names.
///
/// # Errors
///
/// The file cannot be read.
pub(crate) fn read_entry(path: &Path) -> Result<String, CliExit> {
    Disk.read(path)
        .map_err(|e| CliExit::error(format!("reading '{}': {e}", path.display())))
}

/// The source of `path`, and [`build_load`] over it on a filesystem host at
/// `knobs`' log level. The analysis commands load through it, and they read
/// tests as readily as the body, so it imports the dev-dependencies.
pub(crate) async fn load_source(
    path: &Path,
    project: Option<manifest::ProjectManifest>,
    knobs: &CompileKnobs,
    subcommand: &str,
    settled: &mut Settled,
) -> Result<
    (
        String,
        FilesystemCompilerHost,
        wado_compiler::kiln::InvocationIndex,
    ),
    CliExit,
> {
    let source = read_entry(path)?;
    let base_path = path.parent().map(Path::to_path_buf).unwrap_or_default();
    let (host, invocations) = Box::pin(build_load(
        path,
        project,
        knobs
            .host(base_path)
            .with_dev_dependencies(DevDependencies::Imported),
        knobs.no_cache,
        subcommand,
        settled,
    ))
    .await?;
    Ok((source, host, invocations))
}

fn manifest_error(error: DiscoveryError) -> PipelineError {
    PipelineError::Manifest(Box::new(error))
}

/// How `wado <subcommand>` exits on a Kiln pipeline failure.
pub(crate) fn pipeline_exit(error: PipelineError, subcommand: &str) -> CliExit {
    if error.is_reported() {
        CliExit::silent_failure(1)
    } else {
        CliExit::error(format!("wado {subcommand}: {error}"))
    }
}

/// Resolve the Kiln invocations a generator's own source carries, so the
/// compile that follows sees generated modules where it wrote schemas. Answers
/// an empty index when the generator declares none.
pub(crate) async fn run_nested_pipeline(
    entry_file: &Path,
    entry_identity: &EntryName,
    host: &FilesystemCompilerHost,
    outer: &KilnRun,
) -> Result<wado_compiler::kiln::InvocationIndex, PipelineError> {
    // A generator shipped as a package names its dependencies in its own
    // manifest, so that is the project. The rest is the outer run's.
    let run = &KilnRun {
        project: load_nearest_manifest(entry_file, &*host.run_cache()).map_err(manifest_error)?,
        ..outer.clone()
    };
    // Its own root, so nothing the outer walk settled.
    let settled = &mut Settled::default();
    let outcome = Box::pin(generate(
        entry_file,
        Some(entry_identity),
        host,
        run,
        settled,
    ))
    .await?;
    Ok(outcome.invocations)
}

/// Rewrite an invocation whose `module` is a `[build-dependencies]` specifier
/// (`module: "wado-lang:gale"`, `module: "lib:gale"`) that `package`, the root
/// and manifest governing its file, declares as a *path* dependency into a
/// `LocalPath` pointing at that package's `[world]."core:kiln/generator"`
/// entry. A path build-dependency compiles from source (like any path dep), so
/// the rest of the pipeline (cache key, generator identity, provider) sees a
/// path-addressed module; a registry or git build-dependency is left as `Spec`
/// for the build to pin.
fn compile_path_generator(
    invocation: &mut wado_compiler::kiln::Invocation,
    package: Option<(&Path, &wado_manifest::Manifest)>,
    manifest_root: &Path,
    files: &dyn PackageFiles,
) -> Result<(), DiscoveryError> {
    let wado_compiler::kiln::GeneratorModule::Spec(spec) = &invocation.module else {
        return Ok(());
    };
    let Some((package_root, manifest)) = package else {
        return Ok(());
    };
    let key = spec_key(&spec.spec);
    if let Some(local) =
        build_dep_generator_local_path(key, manifest, package_root, manifest_root, files)?
    {
        invocation.module = wado_compiler::kiln::GeneratorModule::LocalPath(local);
    }
    Ok(())
}

/// The clause naming `spec` run at the generator `generators` pins as `id`,
/// whose version or commit is part of the clause's identity.
fn pinned_spec(
    spec: &str,
    id: String,
    generators: &indexmap::IndexMap<String, wado_manifest::LockedPackage>,
) -> wado_compiler::kiln::GeneratorModule {
    let exact = generators[&id].source.exact().to_string();
    wado_compiler::kiln::GeneratorModule::Spec(wado_compiler::kiln::GeneratorSpec {
        spec: spec.to_string(),
        version: Some(exact),
        registry: None,
        pin: Some(id),
    })
}

/// How a diagnostic names the manifest governing `module`, in `package` (its
/// root and manifest) if any.
fn declared_in(module: &str, package: Option<(&Path, &wado_manifest::Manifest)>) -> String {
    package.map_or_else(
        || format!("`{module}`, which no wado.toml governs"),
        |(root, _)| root.join(MANIFEST_FILENAME).display().to_string(),
    )
}

/// Rewrite each inline invocation whose `module` is a `LocalPath` pointing
/// at a *directory* (a generator package) into a `LocalPath` pointing at
/// that package's `[world]."core:kiln/generator"` entry file. This collapses
/// `module: "../pkg"` onto the same path-addressed identity — and therefore
/// the same cache key — as `module: "../pkg/src/generator.wado"` and a path
/// `[build-dependencies]` specifier, all of which resolve to one entry file.
/// Resolved off the filesystem before the pipeline runs, mirroring
/// [`compile_path_generator`]. A directory without a resolvable generator
/// world entry is left untouched for the provider to report.
pub(crate) fn rewrite_local_dir_modules(
    inline: &mut [wado_compiler::kiln::Invocation],
    manifest_root: &Path,
    files: &dyn PackageFiles,
) -> Result<(), DiscoveryError> {
    use wado_compiler::kiln::{GeneratorModule, InvocationPath};
    for inv in inline.iter_mut() {
        let GeneratorModule::LocalPath(path) = &inv.module else {
            continue;
        };
        let abs = manifest_root.join(path.as_str());
        if !abs.is_dir() {
            continue;
        }
        if let Some(entry) = package_generator_entry(&abs, files)? {
            inv.module = GeneratorModule::LocalPath(InvocationPath::normalize(&format!(
                "{}/{entry}",
                path.as_str()
            )));
        }
    }
    Ok(())
}

/// The generator entry of a path `[build-dependencies]` package of the
/// manifest at `package_root`, relative to `manifest_root`, so an absolute
/// `path` names the generator as a relative one does and the identity does not
/// carry the checkout's location. `None` when the dependency is absent, not a
/// path dep, or declares no `core:kiln/generator` world.
fn build_dep_generator_local_path(
    key: &str,
    manifest: &wado_manifest::Manifest,
    package_root: &Path,
    manifest_root: &Path,
    files: &dyn PackageFiles,
) -> Result<Option<wado_compiler::kiln::InvocationPath>, DiscoveryError> {
    let Some(dep) = manifest.build_dependencies.get(key) else {
        return Ok(None);
    };
    let DependencySource::Path { path, .. } = &dep.source else {
        return Ok(None);
    };
    let package_dir = absolute(package_root).join(path);
    let Some(generator) = manifest_in(&package_dir, files)? else {
        return Ok(None);
    };
    wado_manifest::dependency::check_source_package(
        key,
        Some(&dep.source),
        generator.package.as_ref(),
    )
    .map_err(DiscoveryError::Source)?;
    let Some(entry) = generator.world_entry(GENERATOR_WORLD_FQ) else {
        return Ok(None);
    };
    let entry = normalize_path(&package_dir.join(entry));
    let rebased = relative_path(&absolute(manifest_root), &entry);
    Ok(Some(wado_compiler::kiln::InvocationPath::normalize(
        &rebased,
    )))
}

/// Resolve a generator *package directory* (absolute) to its
/// `[world]."core:kiln/generator"` entry, as a path relative to that
/// directory. `None` when the directory has no `wado.toml` or the manifest
/// declares no such world entry; an error when its `wado.toml` is invalid. The
/// single source of truth for mapping a package to its generator entry, shared
/// by the `[build-dependencies]`-name and directory-`module:` resolution paths
/// so both spellings land on the same entry file.
fn package_generator_entry(
    pkg_dir: &Path,
    files: &dyn PackageFiles,
) -> Result<Option<String>, DiscoveryError> {
    let Some(manifest) = manifest_in(pkg_dir, files)? else {
        return Ok(None);
    };
    Ok(manifest
        .world_entry(GENERATOR_WORLD_FQ)
        .map(ToString::to_string))
}

/// Empty in-memory `wado.toml` manifest used as a fallback when the
/// compiled file has no nearby manifest. Shared with [`crate::check`].
#[must_use]
pub fn empty_manifest() -> wado_manifest::Manifest {
    wado_manifest::Manifest {
        package: None,
        world: indexmap::IndexMap::new(),
        registries: indexmap::IndexMap::new(),
        dependencies: indexmap::IndexMap::new(),
        dev_dependencies: indexmap::IndexMap::new(),
        build_dependencies: indexmap::IndexMap::new(),
        test: wado_manifest::TestSettings::default(),
        format: wado_manifest::FormatSettings::default(),
        unknown_sections: Vec::new(),
        inherited_unknown_fields: Vec::new(),
    }
}

/// Harvest inline Kiln invocations from `entry_file` and every Wado module it
/// reaches through `host`, its own and its source dependencies'.
///
/// Keys are spelled from `manifest_root`, so an invocation keeps one identity
/// whether the entry is compiled on its own behalf or as a generator.
async fn collect_inline_invocations_for_entry_with_identities(
    entry_file: &Path,
    entry_identity: Option<&EntryName>,
    manifest_root: &Path,
    own: &ClausePackage,
    host: &FilesystemCompilerHost,
    settled: &mut Settled,
    redirects: &wado_compiler::kiln::InvocationIndex,
) -> Harvested {
    // The identity must be the name the compile that follows gives its entry,
    // since that is what the loader interns the redirect under.
    let entry_identity = match entry_identity
        .cloned()
        .map_or_else(|| entry_name(entry_file), Ok)
    {
        Ok(identity) => identity,
        Err(refused) => {
            return Harvested {
                unread: vec![refused],
                ..Harvested::default()
            };
        }
    };
    let entry_key = relative_path(&absolute(manifest_root), &absolute(entry_file));
    // An unreadable entry harvests nothing; the compile that follows reports it.
    let Ok(entry_source) = Disk.read(entry_file) else {
        return Harvested {
            unread: vec![format!("cannot read '{}'", entry_file.display())],
            ..Harvested::default()
        };
    };
    harvest_invocations(
        entry_file,
        &entry_source,
        &entry_identity,
        &entry_key,
        manifest_root,
        own,
        settled,
        redirects,
        &host.dependency_index(),
        host,
    )
    .await
}

/// Remap `index` to loader identities via [`wado_compiler::kiln::remap_decl_files`], emit any
/// conflict diagnostics through `host`, and return the count of `Error`-severity
/// conflicts. Reached through [`KilnSetup::remap_conflicts`], which both
/// `compile` and `check` use.
fn remap_and_report_conflicts(
    index: &mut wado_compiler::kiln::InvocationIndex,
    identities: &wado_compiler::hashmap::IndexMap<String, String>,
    host: &FilesystemCompilerHost,
) -> usize {
    emit_counting_errors(
        host,
        wado_compiler::kiln::remap_decl_files(index, identities),
    )
}

/// Which package's manifest governs a build's entry.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub enum EntryPackage {
    /// The one nearest the entry.
    #[default]
    Nearest,
    /// The one at this root, whose `[world]` declares the entry wherever the
    /// entry lies.
    Declared(PathBuf),
    /// None: the entry is a single-file dependency, which no manifest governs
    /// wherever it lies.
    Detached,
}

impl EntryPackage {
    /// The manifest governing `entry_file`, read through `files`.
    ///
    /// # Errors
    ///
    /// The manifest cannot be read or parsed.
    pub fn manifest(
        &self,
        entry_file: &Path,
        files: &dyn PackageFiles,
    ) -> Result<Option<manifest::ProjectManifest>, DiscoveryError> {
        match self {
            Self::Nearest => load_nearest_manifest(entry_file, files),
            Self::Declared(root) => {
                let manifest = manifest::manifest_in(root, files)?
                    .expect("a declared package's root holds its wado.toml");
                Ok(Some(manifest::ProjectManifest {
                    manifest,
                    root: root.clone(),
                }))
            }
            Self::Detached => Ok(None),
        }
    }
}

/// Walk up from `entry_file` looking for the nearest `wado.toml`: `None` when
/// there is none, an error when the one found cannot be read or parsed.
pub fn load_nearest_manifest(
    entry_file: &Path,
    files: &dyn PackageFiles,
) -> Result<Option<manifest::ProjectManifest>, DiscoveryError> {
    let dir = entry_file.parent().unwrap_or(Path::new("."));
    manifest::discover(openable_dir(dir), files)
}

fn wasm_to_wat(wasm: &[u8]) -> Result<String, CliExit> {
    let mut config = wasmprinter::Config::new();
    config.fold_instructions(true);
    let mut wat = String::new();
    config
        .print(wasm, &mut wasmprinter::PrintFmtWrite(&mut wat))
        .map_err(|e| CliExit::error(format!("generating WAT: {e}")))?;
    Ok(wat)
}

/// Fatal under `--embed-wit`, otherwise a warning that yields the un-embedded
/// (still valid, self-describing) component.
fn skip_embed(explicit: bool, wasm: Vec<u8>, msg: &str) -> Result<Vec<u8>, CliExit> {
    if explicit {
        return Err(CliExit::error(format!("--embed-wit: {msg}")));
    }
    eprintln!("warning: skipped embedding WIT component-type section: {msg}");
    Ok(wasm)
}

/// Append the WIT `component-type` section to `wasm`, encoded from the retained
/// WIT `snapshot` and the world `surface` from the retained WIR.
/// `explicit` is true for `--embed-wit`: it makes a failure fatal, where the
/// default-on path only warns and yields the un-embedded component.
fn embed_wit_section(
    snapshot: Option<wado_compiler::wit_emit::WitEmitSnapshot>,
    wasm: Vec<u8>,
    surface: WorldSurface,
    explicit: bool,
) -> Result<Vec<u8>, CliExit> {
    let Some(snapshot) = snapshot else {
        return skip_embed(explicit, wasm, "WIT analysis subset was not retained");
    };
    match wit_bundle::embed_component_type_from(&wasm, snapshot.input(), &surface) {
        Ok(embedded) => Ok(embedded),
        Err(e) => skip_embed(explicit, wasm, &e.to_string()),
    }
}

/// Embed the `[package]` metadata into the component when building the package's
/// declared artifact (manifest-driven mode) and `--no-embed-metadata` was not
/// given. Returns `wasm` unchanged otherwise — an explicit file argument, no
/// `wado.toml`, or a manifest without `[package]`. Under `-Os` (strip symbols
/// for minimal frontend delivery) the metadata is dropped as dead weight unless
/// `--embed-metadata` forces it on, matching the WIT section's policy. The git
/// `revision` is included only on a clean tree (omitted silently here; `wado
/// publish` warns).
///
/// `project` is the manifest already discovered by [`run`], reused here rather
/// than re-parsed.
fn embed_package_metadata(
    opts: &CompileOptions,
    project: Option<&manifest::ProjectManifest>,
    wasm: Vec<u8>,
) -> Vec<u8> {
    match project.filter(|_| opts.manifest_driven) {
        Some(project) => {
            embed_metadata_sections(wasm, &package_metadata(project, opts.embed, &opts.knobs))
        }
        None => wasm,
    }
}

/// The `[package]` metadata a build of `project` embeds: none without a
/// `[package]`, or where `embed` turns it off at this `-O` level. It reads the
/// git tree and the `license-file`, which no compile records, so a cached
/// component is compared against it.
pub(crate) fn package_metadata(
    project: &manifest::ProjectManifest,
    embed: EmbedOptions,
    knobs: &CompileKnobs,
) -> Vec<MetadataSection> {
    if embed.metadata.resolve(knobs.opt_level).is_none() {
        return Vec::new();
    }
    let Some(pkg) = project.manifest.package.as_ref() else {
        return Vec::new();
    };
    let revision = clean_git_revision(&project.root);
    let license_text = match read_license_text(project, pkg) {
        Ok(text) => text,
        Err(e) => {
            eprintln!("warning: skipped embedding license text: {e}");
            None
        }
    };
    wado_manifest::metadata_sections(pkg, revision.as_deref(), license_text.as_deref())
}

/// Read the `license-file` text to embed, resolving the path against the
/// manifest that declared it (see [`manifest::license_file_base_dir`]). Returns
/// `Ok(None)` when the package has no `license-file`; an `Err` when the declared
/// file cannot be read (the caller downgrades this to a warning, matching the
/// other embed steps).
fn read_license_text(
    project: &manifest::ProjectManifest,
    pkg: &wado_manifest::Package,
) -> Result<Option<String>, String> {
    let Some(license_file) = pkg.license_file.as_deref() else {
        return Ok(None);
    };
    let path = manifest::license_file_base_dir(&project.root).join(license_file);
    Disk.read(&path)
        .map(Some)
        .map_err(|e| format!("cannot read license-file {}: {e}", path.display()))
}

/// A finished build: the emitted component.
pub struct Artifact {
    pub bytes: Vec<u8>,
    /// What the compile read, where none of it is untracked.
    pub(crate) reads: Option<Vec<Input>>,
}

pub async fn run(opts: CompileOptions) -> Result<(), CliExit> {
    compile_to_artifact(opts).await.map(|_| ())
}

/// Like [`run`], but handing back the [`Artifact`]. A run / serve
/// driver uses its own compilation directly instead of reading the artifact
/// back from `build/`, where a concurrent build could leave it torn or serve a
/// different world's bytes.
pub async fn compile_to_artifact(opts: CompileOptions) -> Result<Artifact, CliExit> {
    // Output format is independent of the compiled bytes; resolve it first so we
    // know whether to retain WIR (only the wasm-output embedding path needs it).
    let format = opts
        .format
        .or_else(|| {
            opts.output
                .as_ref()
                .and_then(|p| OutputFormat::from_extension(Path::new(p)))
        })
        .unwrap_or(OutputFormat::Wasm);
    // WAT is a debug/inspection format, so it is left un-embedded.
    let embed = (!opts.wat_to_stdout && format == OutputFormat::Wasm)
        .then(|| opts.embed.wit.resolve(opts.knobs.opt_level))
        .flatten();

    // Up front, since the WIT contract names its interface after the package
    // before the compile; the output path and metadata embedding reuse it.
    let nearest = load_nearest_manifest(Path::new(&opts.input), &Disk).map_err(CliExit::error)?;

    let mut flags = opts.flags();
    flags.retain_wir = embed.is_some();
    // When embedding, retain the WIT subset so the section is encoded from this
    // compile, not a second frontend run (#1654).
    if embed.is_some() {
        flags.embed_wit_contract = Some(wado_compiler::wit_emit::wit_contract(
            opts.target_world.as_deref(),
            opts.lib_world.as_deref(),
            Some(&default_interface_name(&opts.input, nearest.as_ref())),
        ));
    }
    // Boxed so the manifest held across it keeps every caller's future small.
    let (result, reads) = Box::pin(compile_recording_reads(&opts.input, &flags)).await?;
    let wasm = result.wasm;

    if opts.wat_to_stdout {
        let wat = wasm_to_wat(&wasm)?;
        print!("{wat}");
        return Ok(Artifact {
            bytes: Vec::new(),
            reads: None,
        });
    }

    let project = nearest.filter(|_| opts.manifest_driven);

    let output_path = if let Some(path) = &opts.output {
        Path::new(path).to_path_buf()
    } else {
        default_output_path(&opts, project.as_ref(), format)
    };

    let bytes = match format {
        OutputFormat::Wat => wasm_to_wat(&wasm)?.into_bytes(),
        OutputFormat::Wasm => {
            // WIT first (if enabled), then the package metadata — both additive
            // custom sections on the component.
            let wasm = if let Some(explicit) = embed {
                let surface = result
                    .wir_package
                    .map(|p| p.world_surface)
                    .unwrap_or_default();
                embed_wit_section(result.wit_emit_snapshot, wasm, surface, explicit)?
            } else {
                wasm
            };
            embed_package_metadata(&opts, project.as_ref(), wasm)
        }
    };
    if let Some(parent) = output_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)
            .map_err(|e| CliExit::error(format!("creating output directory: {e}")))?;
    }
    fs::write(&output_path, &bytes)
        .map_err(|e| CliExit::error(format!("writing output file: {e}")))?;
    if opts.knobs.log_level == LogLevel::Debug {
        eprintln!("Generated: {}", output_path.display());
    }
    Ok(Artifact { bytes, reads })
}

/// The `<root>/build/<segment>.wasm` artifact path for a publish build, where
/// `<segment>` is `"lib"` or a [`world_path_segment`].
#[must_use]
pub fn build_output_path(root: &Path, segment: &str) -> PathBuf {
    build_dir(root).join(format!("{segment}.wasm"))
}

/// The build-output directory of the package rooted at `root`.
pub fn build_dir(root: &Path) -> PathBuf {
    root.join(BUILD_DIR)
}

/// The default output path when `-o` is absent. A manifest-driven build writes
/// `<manifest_root>/build/<world>.<ext>` — keeping artifacts out of the source
/// tree and giving each world its own file, mirroring kiln's `build/` layout.
/// A standalone file argument writes `<input>.<ext>` beside the source.
fn default_output_path(
    opts: &CompileOptions,
    project: Option<&manifest::ProjectManifest>,
    format: OutputFormat,
) -> PathBuf {
    let ext = match format {
        OutputFormat::Wasm => "wasm",
        OutputFormat::Wat => "wat",
    };
    match project {
        Some(project) => {
            // `--lib` builds the library world, which has no external FQ name.
            let world = if opts.lib_world.is_some() {
                "lib".to_string()
            } else {
                world_path_segment(opts.target_world_fq())
            };
            build_dir(&project.root).join(format!("{world}.{ext}"))
        }
        None => Path::new(&opts.input).with_extension(ext),
    }
}

/// Sanitize a Component Model world FQ name into a single path segment: drop the
/// `@version`, then replace every character outside `[A-Za-z0-9._-]` with `-`
/// (e.g. `wasi:cli/command` → `wasi-cli-command`).
pub fn world_path_segment(world_fq: &str) -> String {
    let base = world_fq.split('@').next().unwrap_or(world_fq);
    base.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '-'
            }
        })
        .collect()
}

#[cfg(test)]
mod bundle_tests {
    use super::*;
    use wado_compiler::test_names::read_from_component;

    /// The names of the tests `a.wado` and `b.wado`, whose sources are given,
    /// export as one component, or `None` where they do not compile as one.
    async fn exported(a: &str, b: &str) -> Option<Vec<String>> {
        let dir = tempfile::tempdir().unwrap();
        let manifest = "[package]\nnamespace = \"acme\"\nname = \"p\"\nversion = \"0.1.0\"\n";
        fs::write(dir.path().join("wado.toml"), manifest).unwrap();
        let files = [("a.wado", a), ("b.wado", b)].map(|(name, source)| {
            let path = dir.path().join(name);
            fs::write(&path, source).unwrap();
            path
        });
        let flags = CompileFlags {
            target_world: Some(TEST_WORLD.to_string()),
            ..CompileFlags::default()
        };
        let compiled = try_compile_tests(
            &files.each_ref().map(PathBuf::as_path),
            &flags,
            Arc::new(RunCache::new()),
            &Arc::new(MemoryGate::new(None)),
        )
        .await?;
        let tests = read_from_component(&compiled.wasm).expect("a test world names its tests");
        Some(tests.into_iter().map(|test| test.export_name).collect())
    }

    /// `wado test` compiles each file alone where this fails, so no run of it
    /// would show that it always did.
    #[tokio::test]
    async fn files_export_their_tests_from_one_component() {
        let test = "test \"one\" { assert 1 + 1 == 2; }";
        assert_eq!(
            exported(test, test).await.unwrap(),
            ["test-f0m-0-one", "test-f1m-0-one"]
        );
    }

    #[tokio::test]
    async fn an_impl_that_would_answer_a_file_not_loading_it_fails_them_all() {
        let declaring = "pub trait T with () { fn t(&self); } pub struct S {} test {}";
        let importing = "use { T, S } from \"./b.wado\"; test {}";
        assert!(exported(importing, declaring).await.is_some());
        let extending = format!("{importing} impl T for S {{ fn t(&self) {{}} }}");
        assert_eq!(exported(&extending, declaring).await, None);
    }

    #[tokio::test]
    async fn a_file_that_does_not_compile_fails_them_all() {
        let failing = "test \"one\" { assert 1 + true == 2; }";
        assert_eq!(exported("test { assert true; }", failing).await, None);
    }
}

#[cfg(test)]
mod world_segment_tests {
    use super::world_path_segment;

    #[test]
    fn sanitizes_and_drops_version() {
        assert_eq!(world_path_segment("wasi:cli/command"), "wasi-cli-command");
        assert_eq!(world_path_segment("wasi:http/service"), "wasi-http-service");
        assert_eq!(world_path_segment("foo:bar/baz@1.2.3"), "foo-bar-baz");
    }
}

#[cfg(test)]
mod acquisition_tests {
    use super::{Resolution, adopt_components, resolves_more};
    use wado_compiler::DependencyIndex;

    /// Acquiring a package can resolve one dependency and reach another that
    /// is unresolved: the walk still has modules it did not see.
    #[test]
    fn a_resolved_dependency_counts_though_its_package_leaves_one_unresolved() {
        let mut offline = DependencyIndex::default();
        offline
            .unresolved
            .insert("lib:greet".to_string(), "not cached".to_string());
        let mut greet = DependencyIndex::default();
        greet
            .unresolved
            .insert("lib:far".to_string(), "not cached".to_string());
        let mut acquired = DependencyIndex::default();
        acquired
            .resolved
            .insert("lib:greet".to_string(), "greet/src/lib.wado".to_string());
        acquired
            .packages
            .insert("greet/src/lib.wado".to_string(), greet);
        assert!(resolves_more(&offline, &acquired));
        assert!(!resolves_more(&offline, &offline));
    }

    /// A component a package's walk pulls may not rebind a specifier the
    /// package already binds to another.
    #[test]
    fn an_adopted_component_rebinding_a_specifier_is_an_error() {
        let mut index = DependencyIndex::default();
        index
            .components
            .insert("ns:shared".to_string(), "a.wasm".to_string());
        let mut fetched = Resolution::default();
        fetched
            .resolved
            .insert("ns:shared".to_string(), "b.wasm".to_string());
        let err = adopt_components(&mut index, fetched).unwrap_err();
        assert!(
            err.contains("names two sources: a.wasm and b.wasm"),
            "{err}"
        );
        assert_eq!(index.components["ns:shared"], "a.wasm");
    }
}

#[cfg(test)]
mod kiln_dir_module_tests {
    use super::*;
    use wado_compiler::kiln::{DeclSite, GeneratorModule, Invocation, InvocationPath};

    fn local_invocation(module_path: &str) -> Invocation {
        Invocation {
            decl_sites: vec![DeclSite {
                module: "consumer.wado".to_string(),
                source: InvocationPath::normalize("./grammar.g4"),
                synthetic_id: "kiln-test".to_string(),
            }],
            module: GeneratorModule::LocalPath(InvocationPath::normalize(module_path)),
            invoked_as: module_path.to_string(),
            package: String::new(),
            use_type: None,
            from: InvocationPath::normalize("grammar.g4"),
            integrity: None,
            inputs: Vec::new(),
            located: wado_compiler::hashmap::IndexMap::default(),
            output_dir: InvocationPath::normalize("build"),
            options: wado_compiler::kiln::CanonicalOptions::default(),
            raw_options: None,
            options_span: wado_compiler::Span::default(),
        }
    }

    fn write_pkg(root: &Path, name: &str, world_entry: Option<&str>) -> PathBuf {
        let pkg = root.join(name);
        std::fs::create_dir_all(pkg.join("src")).unwrap();
        let mut manifest =
            format!("[package]\nnamespace = \"acme\"\nname = \"{name}\"\nversion = \"0.1.0\"\n");
        if let Some(entry) = world_entry {
            manifest.push_str(&format!(
                "\n[world]\n\"core:kiln/generator\" = \"{entry}\"\n"
            ));
        }
        std::fs::write(pkg.join("wado.toml"), manifest).unwrap();
        std::fs::write(pkg.join("src/generator.wado"), "// generator\n").unwrap();
        pkg
    }

    fn unique_tmp(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!("wado-kiln-dir-{tag}-{}", std::process::id()))
    }

    /// The harvest, driven to completion: its reads are filesystem-immediate,
    /// so a test needs no runtime around them.
    fn harvest(
        entry: &Path,
        root: &Path,
    ) -> (
        Vec<wado_compiler::kiln::Invocation>,
        wado_compiler::hashmap::IndexMap<String, String>,
        Vec<wado_compiler::Diagnostic>,
    ) {
        let host = FilesystemCompilerHost::new(entry.parent().unwrap().to_path_buf());
        let harvested =
            futures::executor::block_on(collect_inline_invocations_for_entry_with_identities(
                entry,
                None,
                root,
                &ClausePackage::default(),
                &host,
                &mut Settled::default(),
                &wado_compiler::kiln::InvocationIndex::default(),
            ));
        (
            harvested.invocations,
            harvested.identities,
            harvested.diagnostics,
        )
    }

    #[test]
    fn package_generator_entry_reads_world_entry() {
        let root = unique_tmp("entry");
        let _ = std::fs::remove_dir_all(&root);
        let pkg = write_pkg(&root, "gen-pkg", Some("src/generator.wado"));
        assert_eq!(
            package_generator_entry(&pkg, &Disk).unwrap().as_deref(),
            Some("src/generator.wado")
        );
        let plain = write_pkg(&root, "plain-pkg", None);
        assert_eq!(package_generator_entry(&plain, &Disk).unwrap(), None);
        assert_eq!(
            package_generator_entry(&root.join("absent"), &Disk).unwrap(),
            None
        );
        // An invalid manifest is reported, not read as one declaring no entry.
        let broken = write_pkg(&root, "broken-pkg", None);
        std::fs::write(broken.join("wado.toml"), "[package\n").unwrap();
        assert!(package_generator_entry(&broken, &Disk).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn rewrite_local_dir_modules_resolves_directory_to_entry_file() {
        let root = unique_tmp("rewrite");
        let _ = std::fs::remove_dir_all(&root);
        write_pkg(&root, "gen-pkg", Some("src/generator.wado"));

        // A directory module is rewritten to its package generator entry,
        // landing on the same path identity as a direct entry-file module.
        let mut inline = vec![local_invocation("./gen-pkg")];
        rewrite_local_dir_modules(&mut inline, &root, &Disk).unwrap();
        match &inline[0].module {
            GeneratorModule::LocalPath(p) => {
                assert_eq!(p.as_str(), "./gen-pkg/src/generator.wado");
            }
            other => panic!("expected LocalPath, got {other:?}"),
        }

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn compile_path_generator_rebases_an_absolute_path_onto_the_manifest_root() {
        let root = absolute(&unique_tmp("abs-dep"));
        let _ = std::fs::remove_dir_all(&root);
        let gen_pkg = write_pkg(&root, "gen-pkg", Some("src/generator.wado"));
        let app = write_pkg(&root, "app", None);
        let spellings = [gen_pkg.display().to_string(), "../gen-pkg".to_string()];
        for path in spellings {
            std::fs::write(
                app.join("wado.toml"),
                format!(
                    "[package]\nnamespace = \"acme\"\nname = \"app\"\nversion = \"0.1.0\"\n\n\
                     [build-dependencies]\n\"lib:gen\" = {{ path = {path:?} }}\n"
                ),
            )
            .unwrap();
            let manifest = manifest_in(&app, &Disk).unwrap().unwrap();
            let mut invocation = local_invocation("./unused.wado");
            invocation.module = GeneratorModule::Spec("lib:gen".into());
            compile_path_generator(&mut invocation, Some((&app, &manifest)), &app, &Disk).unwrap();
            match &invocation.module {
                GeneratorModule::LocalPath(p) => {
                    assert_eq!(p.as_str(), "../gen-pkg/src/generator.wado", "path {path}");
                }
                other => panic!("expected LocalPath, got {other:?}"),
            }
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn rewrite_local_dir_modules_leaves_files_and_unresolvable_dirs() {
        let root = unique_tmp("leave");
        let _ = std::fs::remove_dir_all(&root);
        // A package directory without a generator world entry is left alone
        // (the provider reports the misconfiguration).
        write_pkg(&root, "plain-pkg", None);
        // A plain `.wado` file module must never be touched.
        std::fs::write(root.join("gen.wado"), "// gen\n").unwrap();

        let mut inline = vec![
            local_invocation("./plain-pkg"),
            local_invocation("./gen.wado"),
        ];
        rewrite_local_dir_modules(&mut inline, &root, &Disk).unwrap();
        match &inline[0].module {
            GeneratorModule::LocalPath(p) => assert_eq!(p.as_str(), "./plain-pkg"),
            other => panic!("expected untouched LocalPath, got {other:?}"),
        }
        match &inline[1].module {
            GeneratorModule::LocalPath(p) => assert_eq!(p.as_str(), "./gen.wado"),
            other => panic!("expected untouched LocalPath, got {other:?}"),
        }

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn transitive_import_harvests_kiln_clause_and_maps_loader_identity() {
        // The Kiln `with` clause lives in an *imported* module, not the entry.
        // The harvester must still discover it, key it by its full path
        // (`decl_site.module`), and map that to the loader identity
        // (`./eval.wado`) the loader will present for the redirect.
        let root = unique_tmp("transitive");
        let _ = std::fs::remove_dir_all(&root);
        let example = root.join("example");
        std::fs::create_dir_all(&example).unwrap();
        std::fs::write(
            example.join("main.wado"),
            "use { evaluate } from \"./eval.wado\";\nexport fn run() { let _ = evaluate(); }\n",
        )
        .unwrap();
        std::fs::write(
            example.join("eval.wado"),
            "use arith from \"./Arith.g4\"\n    with { generator: { module: \"../src/generator.wado\" } };\n\
             pub fn evaluate() -> bool { return false; }\n",
        )
        .unwrap();

        let entry = example.join("main.wado");
        let (invs, identities, _diags) = harvest(&entry, &root);

        assert_eq!(invs.len(), 1, "should harvest the imported module's clause");
        let inv = &invs[0];
        assert!(
            inv.from.as_str().ends_with("Arith.g4"),
            "from: {}",
            inv.from.as_str()
        );
        assert!(
            inv.decl_site().module.ends_with("example/eval.wado"),
            "decl_site.module should be eval.wado's full path, got {}",
            inv.decl_site().module
        );
        assert_eq!(
            identities.get(&inv.decl_site().module).map(String::as_str),
            Some("./eval.wado"),
            "harvest key must map to the loader identity"
        );
        // The entry is keyed from the package root and maps to the name the
        // loader will present, its `EntryPoint.filename`.
        assert_eq!(
            identities.get("./example/main.wado").map(String::as_str),
            Some(entry.to_string_lossy().as_ref())
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    // #1423: a module reached directly and via a `../`-chained sibling above the
    // entry dir must collapse to one canonical identity.
    #[test]
    fn escape_diamond_canonicalizes_to_one_loader_identity() {
        let root = unique_tmp("escape-diamond");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("src/gen")).unwrap();
        std::fs::create_dir_all(root.join("shared")).unwrap();
        std::fs::write(
            root.join("src/main.wado"),
            "use { p } from \"./gen/parser.wado\";\nuse { h } from \"../shared/helper.wado\";\nexport fn run() {}\n",
        )
        .unwrap();
        std::fs::write(
            root.join("src/gen/parser.wado"),
            "use x from \"./G.g4\" with { generator: { module: \"../../tool/gen.wado\" } };\npub fn p() {}\n",
        )
        .unwrap();
        std::fs::write(
            root.join("shared/helper.wado"),
            "use { p } from \"../src/gen/parser.wado\";\npub fn h() {}\n",
        )
        .unwrap();

        let entry = root.join("src/main.wado");
        let (invs, identities, _d) = harvest(&entry, &root);
        assert_eq!(invs.len(), 1);
        let parser_key = &invs[0].decl_site().module;
        assert_eq!(
            identities.get(parser_key).map(String::as_str),
            Some("./gen/parser.wado"),
            "escape-reentry must canonicalize to the direct spelling",
        );

        let mut idx = wado_compiler::kiln::InvocationIndex::new();
        idx.insert(parser_key, "./G.g4", "kiln:file:///g/parser.wado");
        let conflicts = wado_compiler::kiln::remap_decl_files(&mut idx, &identities);
        assert!(conflicts.is_empty());
        assert_eq!(
            idx.redirect("./gen/parser.wado", "./G.g4"),
            Some("kiln:file:///g/parser.wado"),
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    // A `../`-chained back-reference to the entry folds onto `EntryPoint`, so
    // the entry keeps a single identity.
    #[test]
    fn entry_backref_folds_to_single_identity() {
        let root = unique_tmp("entry-backref");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::create_dir_all(root.join("shared")).unwrap();
        std::fs::write(
            root.join("src/main.wado"),
            "use g from \"./G.g4\" with { generator: { module: \"../tool/gen.wado\" } };\nuse { h } from \"../shared/helper.wado\";\nexport fn run() {}\n",
        )
        .unwrap();
        std::fs::write(
            root.join("shared/helper.wado"),
            "use { run } from \"../src/main.wado\";\npub fn h() {}\n",
        )
        .unwrap();

        let entry = root.join("src/main.wado");
        let (_invs, identities, _d) = harvest(&entry, &root);
        assert_eq!(
            identities.get("./src/main.wado").map(String::as_str),
            Some(entry.to_string_lossy().as_ref()),
            "the entry maps to its loader name only",
        );
        assert!(
            !identities.values().any(|v| v == "./main.wado"),
            "a back-reference must not introduce a relative entry identity: {identities:?}",
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    // An in-directory diamond already collapses to one canonical identity.
    #[test]
    fn diamond_import_yields_single_canonical_identity() {
        let root = unique_tmp("diamond");
        let _ = std::fs::remove_dir_all(&root);
        let ex = root.join("example");
        std::fs::create_dir_all(ex.join("a")).unwrap();
        std::fs::create_dir_all(ex.join("b")).unwrap();
        // `b/bar.wado` re-imports `a/foo.wado` via `../a/foo.wado`.
        std::fs::write(
            ex.join("main.wado"),
            "use { f } from \"./a/foo.wado\";\nuse { g } from \"./b/bar.wado\";\nexport fn run() {}\n",
        )
        .unwrap();
        std::fs::write(
            ex.join("a/foo.wado"),
            "use x from \"./G.g4\" with { generator: { module: \"../../src/gen.wado\" } };\npub fn f() {}\n",
        )
        .unwrap();
        std::fs::write(
            ex.join("b/bar.wado"),
            "use { f } from \"../a/foo.wado\";\npub fn g() {}\n",
        )
        .unwrap();

        let entry = ex.join("main.wado");
        let (invs, identities, _d) = harvest(&entry, &root);

        assert_eq!(invs.len(), 1, "the generator clause is harvested once");
        let foo_key = &invs[0].decl_site().module;
        assert_eq!(
            identities.get(foo_key).map(String::as_str),
            Some("./a/foo.wado"),
            "diamond must collapse to one canonical loader identity",
        );

        let mut idx = wado_compiler::kiln::InvocationIndex::new();
        idx.insert(foo_key, "./G.g4", "kiln:file:///g/foo.wado");
        let conflicts = wado_compiler::kiln::remap_decl_files(&mut idx, &identities);
        assert!(conflicts.is_empty());
        assert_eq!(
            idx.redirect("./a/foo.wado", "./G.g4"),
            Some("kiln:file:///g/foo.wado"),
        );

        let _ = std::fs::remove_dir_all(&root);
    }
}
