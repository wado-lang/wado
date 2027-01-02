use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Result;
use futures::stream::{self, StreamExt};
use lexopt::Arg::Value;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc};
use tokio::task::JoinHandle;
use wado_compiler::TestSelection;
use wado_compiler::ast::TodoMark;
use wado_compiler::coverage::{CoverageScope, read_from_component};
use wado_compiler::hashmap::{IndexMap, IndexSet};
use wado_compiler::name::test_export_member;
use wado_compiler::test_names::{self, TestEntry};
use wado_lsp::host::discovery::{Disk, absolute, absolute_existing};
use wado_manifest::DevDependencies;
use wasmtime::component::{Component, Linker};
use wasmtime::{Engine, GuestProfiler};

use crate::affected::Affected;
use crate::args::{self, CliExit};
use crate::compile::{self, CompileFlags, CompiledTests};
use crate::compile_threads::CompileThreads;
use crate::coverage_report::{
    CoverageFormats, CoverageOptions, CoverageRun, Measurement, Registration,
    parse_coverage_include, profile_file,
};
use crate::discover;
use crate::eval_host::{EvalHost, EvalSession};
use crate::fuel_report;
use crate::host_memory::FreedMemory;
use crate::knobs::{
    CompileKnobOpt, CompileKnobs, DeveloperKnobOpt, GraphKnobOpt, GraphKnobs, HostKnobOpt,
    HostKnobs, RuntimeKnobOpt, RuntimeKnobs, cores,
};
use crate::manifest::{self, package_root};
use crate::markdown_examples;
use crate::memory_gate::{MEMORY_OF_LARGE_FILE, MemoryGate};
use crate::rss::{memory_limit, summary_line};
use crate::run_cache::RunCache;
use crate::runtime::{self, ProfileMode, WasiState};
use crate::test_cache::{Tally, TestCache, Uncached};
use crate::test_report::{
    CompileEvent, HeartbeatReporter, LoadEvent, PackageDoneArgs, TapReporter, TestReporter,
    VerboseReporter,
};
use crate::test_runner::{RemoteModule, Runner};
use crate::test_selection::{Bundle, Sources, bundle, take_imported};
use wado_host::fingerprint::Input;
use wado_host::input_cache::outcome_deciding_import;
use wado_host::net::{GrantedBy, NetGrant, NetPolicy};
use wado_host::process_host::ProcessGrant;
use wado_host::runner::write_guest_profile;
use wado_host::sync::{current_thread_runtime, joined, lock};
use wado_host::test_host::FuelRegion;
use wado_host::test_protocol::{FileGrants, Interface, RanTest};
use wado_host::test_run::{
    Deadline, EPOCH_INTERVAL, Ended, EpochTicker, GuestProfilerSlot, TestClock, run_test,
    test_engine,
};
use wado_host::worker_host::WorkersCtx;

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(5);
/// What `--coverage` and `--pgo` multiply every test's timeout by: their
/// counters slow the test itself, so a limit stated for a plain run would fail
/// a test that is not slow. `benchmark/gale_gen`'s workload runs at least 2.3x
/// as long under `--pgo` as plainly.
const MEASURED_TIMEOUT_SCALE: u32 = 4;

pub struct TestOptions {
    /// First entry is the root package (label `"."` outside a `wado.toml`
    /// project); later entries are sub-packages discovered recursively.
    pub package_runs: Vec<PackageRun>,
    pub jobs: usize,
    /// `knobs.allocator` stays `None` so the compiler auto-selects the debug
    /// allocator for the `test` world; `--allocator` overrides.
    pub knobs: CompileKnobs,
    pub host: HostKnobs,
    pub graph: GraphKnobs,
    pub runtime: RuntimeKnobs,
    pub grants: TestGrants,
    /// `--no-run`: compile every file (which still refreshes
    /// `<primary>.kiln.json` as a side-effect) but skip wasmtime execution.
    pub no_run: bool,
    /// `--test-name <pattern>` substring filters (repeatable). When non-empty,
    /// only `test "name"` blocks whose name contains one of these strings are
    /// compiled and run; the rest are dropped before codegen so early DCE
    /// removes them. Empty means "run every test".
    pub test_name_filters: Vec<String>,
    pub format: TestFormat,
    /// `--profile`: sample the guest across the one file's tests, serially and
    /// without the per-test timeout, which is counted in the epoch it samples on.
    pub profile: ProfileMode,
    /// `--coverage`: instrument the package and report what the tests ran.
    /// `--pgo`: run only the workloads, and record what they ran.
    pub measurement: Option<Measurement>,
    /// `--explain-cache`.
    pub explain_cache: bool,
    /// `--on`: the command that starts the runner the tests run on.
    pub on: Option<String>,
}

/// What the command line grants the tests.
#[derive(Default)]
pub struct TestGrants {
    /// What `--dir` and `--no-dir` spell, for every file. Where neither is
    /// given, a file gets the root of its package, as `.`, so a path in a test
    /// means one place wherever `wado test` was started. A file in no package
    /// gets the directory `wado test` was started in.
    pub dirs: Option<Vec<(String, String)>>,
    /// What `--net` and `--no-net` spell, for every file. Where neither is
    /// given, a file gets what its package's manifest states.
    pub net: Option<NetGrant>,
}

impl TestGrants {
    /// Settle what each of `files` is granted, whether or not its tests come to
    /// run, so a manifest's mistake is an error in every run.
    fn settle<'a>(&self, files: impl Iterator<Item = &'a String>) -> Result<SettledGrants, String> {
        let mut by_dir = IndexMap::default();
        for file in files {
            let dir = directory_of(file);
            if !by_dir.contains_key(dir) {
                by_dir.insert(dir.to_path_buf(), self.for_dir(dir)?);
            }
        }
        Ok(SettledGrants(by_dir))
    }

    fn for_dir(&self, dir: &Path) -> Result<FileGrants, String> {
        let project = manifest::discover(dir, &Disk).map_err(|e| e.to_string())?;
        let dirs = self.dirs.clone().unwrap_or_else(|| {
            let root = project
                .as_ref()
                .map_or(Path::new("."), |project| &project.root);
            vec![(root.display().to_string(), ".".to_owned())]
        });
        let stated = project
            .and_then(|project| project.manifest.test.net)
            .map(|targets| NetGrant::of(&targets))
            .transpose()
            .map_err(|e| format!("invalid wado.toml: [test] net: {e}"))?;
        let net = self.net.clone().or(stated).unwrap_or_default();
        Ok(FileGrants { dirs, net })
    }
}

/// What the tests of the files of each directory are granted.
struct SettledGrants(IndexMap<PathBuf, FileGrants>);

impl SettledGrants {
    fn for_file(&self, path: &str) -> FileGrants {
        self.0[directory_of(path)].clone()
    }
}

fn directory_of(file: &str) -> &Path {
    Path::new(file).parent().unwrap_or(Path::new(""))
}

/// `--format` selects how a run's progress is rendered.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum TestFormat {
    /// Per-file compile/load lines streamed live; per-test results and
    /// summary sections printed as one batch per package.
    Verbose,
    /// Immediate one-line notices for failures/resolved TODOs, a 5s
    /// heartbeat digest otherwise, and a final summary — meant to be
    /// tailed. The default.
    Heartbeat,
    /// TAP14 document: one Test Point per file (a `# Subtest:` block for
    /// files with `test` blocks), for CI/tooling consumption.
    Tap,
}

impl TestFormat {
    fn parse(s: &str) -> Option<Self> {
        match s {
            "verbose" => Some(Self::Verbose),
            "heartbeat" => Some(Self::Heartbeat),
            "tap" => Some(Self::Tap),
            _ => None,
        }
    }
}

/// The world `wado test` compiles every file for.
pub(crate) const TEST_WORLD: &str = "test";

impl TestOptions {
    /// A cached file reports its tally and nothing else, so a run measuring the
    /// tests (a profile, coverage, pgo, fuel) runs them all, and `--no-run` has
    /// no pass to record. A pass on one host says nothing of another, so a run
    /// `--on` a runner runs them all too.
    fn caches_results(&self) -> bool {
        !self.no_run && self.bundles_files()
    }

    /// Whether files may compile together: what a run measures is each file's
    /// own compile, and a runner is handed one file's module at a time.
    fn bundles_files(&self) -> bool {
        self.measurement.is_none()
            && matches!(self.profile, ProfileMode::None)
            && !self.runtime.report_fuel
            && self.on.is_none()
    }

    // Pin `target_world` to `test` so test functions become exports and
    // DCE prunes everything else.
    fn compile_flags(&self) -> CompileFlags {
        CompileFlags {
            knobs: self.knobs.clone(),
            target_world: Some(TEST_WORLD.to_string()),
            test_selection: TestSelection {
                names: self.test_name_filters.clone(),
                workloads_only: matches!(self.measurement, Some(Measurement::Pgo { .. })),
                ..TestSelection::default()
            },
            coverage: self.measurement.as_ref().map(Measurement::scope),
            dev_dependencies: DevDependencies::Imported,
            ..CompileFlags::default()
        }
    }
}

pub struct PackageRun {
    /// `"."` for the root, `"subpkg"` for a nested sub-package.
    pub label: String,
    pub paths: Vec<String>,
    /// Those of `paths` the command line named, which compile on their own
    /// whatever imports them.
    pub named: IndexSet<String>,
    /// The `*.md` files whose examples the run holds to `paths`, selected as
    /// `paths` are.
    pub markdown: Vec<String>,
}

#[derive(Clone, Copy)]
enum Opt {
    Filter,
    TestName,
    Exclude,
    Since,
    Parallel,
    Format,
    Dir,
    NoDir,
    NoRun,
    Profile,
    Coverage,
    CoverageInclude,
    CoverageBaseline,
    Pgo,
    ExplainCache,
    On,
    Help,
}

impl Opt {
    const ALL: &[Self] = &[
        Self::Filter,
        Self::TestName,
        Self::Exclude,
        Self::Since,
        Self::Parallel,
        Self::Format,
        Self::Dir,
        Self::NoDir,
        Self::NoRun,
        Self::Profile,
        Self::Coverage,
        Self::CoverageInclude,
        Self::CoverageBaseline,
        Self::Pgo,
        Self::ExplainCache,
        Self::On,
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
        CompileKnobOpt::Allocator,
        CompileKnobOpt::NoCache,
        CompileKnobOpt::MaxGeneratorRounds,
        CompileKnobOpt::Feature,
        CompileKnobOpt::NoLint,
        CompileKnobOpt::Lint,
        CompileKnobOpt::LintGenerated,
    ];

    const fn spec(self) -> args::OptSpec {
        match self {
            // No short form: `-f` is the codegen feature flag everywhere.
            Self::Filter => args::OptSpec {
                long: Some("filter"),
                short: None,
                value: Some("<pattern>"),
                desc: "Keep only files whose path from the working directory matches the path pattern (`*` within a component, `**` across them)",
            },
            Self::TestName => args::OptSpec {
                long: Some("test-name"),
                short: None,
                value: Some("<pattern>"),
                desc: "Run only `test \"name\"` blocks whose name contains this substring (repeatable; case-sensitive)",
            },
            Self::Exclude => args::OptSpec {
                long: Some("exclude"),
                short: None,
                value: Some("<pattern>"),
                desc: "Drop files whose path from the working directory matches the path pattern (repeatable)",
            },
            Self::Since => args::OptSpec {
                long: Some("since"),
                short: None,
                value: Some("<revision>"),
                desc: "Keep only files of the workspace's packages that a change since the\n\
                       branch parted from the git <revision> reaches, through path\n\
                       dependencies too; a change to wado itself is not followed",
            },
            Self::Parallel => args::OptSpec {
                long: Some("parallel"),
                short: Some('p'),
                value: Some("<N>"),
                desc: "Number of parallel workers (default: num CPUs; on Linux, fewer where four fifths of the machine's memory, or its cgroup's limit, holds less than 2 GiB each beside up to 4 GiB for the run)",
            },
            Self::Format => args::OptSpec {
                long: Some("format"),
                short: None,
                value: Some("<name>"),
                desc: "Output format: heartbeat (default), verbose, tap",
            },
            Self::Dir => args::DIR_SPEC,
            Self::NoDir => args::NO_DIR_SPEC,
            Self::NoRun => args::OptSpec {
                long: Some("no-run"),
                short: None,
                value: None,
                desc: "Compile (and refresh Kiln caches) but skip the wasmtime execution phase",
            },
            Self::Profile => args::OptSpec {
                long: Some("profile"),
                short: None,
                value: Some("<mode>"),
                desc: "Profile the guest across one file's tests: guest[,path[,interval_ms]]\n\
                       (default: profile.json, 10ms). Runs serially, and nothing\n\
                       bounds a test that hangs — the profiler samples on the epoch\n\
                       deadline the per-test timeout was counted in",
            },
            Self::Coverage => args::OptSpec {
                long: Some("coverage"),
                short: None,
                value: None,
                desc: "Report the lines, branches and functions the tests ran; \
                       `--coverage=lcov,json,baseline`\n\
                       picks the files written to build/coverage/ (default: lcov)",
            },
            Self::CoverageInclude => args::OptSpec {
                long: Some("coverage-include"),
                short: None,
                value: Some("deps,stdlib"),
                desc: "Measure the dependencies' modules too, or the `core:` modules\n\
                       when the package under test is the standard library",
            },
            Self::CoverageBaseline => args::OptSpec {
                long: Some("coverage-baseline"),
                short: None,
                value: Some("FILE"),
                desc: "Fail unless the regions left unrun are exactly those FILE lists\n\
                       (`--coverage=baseline` writes one)",
            },
            Self::Pgo => args::OptSpec {
                long: Some("pgo"),
                short: None,
                value: None,
                desc: "Run only the `#[workload]` tests and record what they ran into\n\
                       pgo/default.pgo, or pgo/<stem>.pgo for a program in no package",
            },
            Self::ExplainCache => args::OptSpec {
                long: Some("explain-cache"),
                short: None,
                value: None,
                desc: "Say on stderr why each file missed the result cache or was not stored\n\
                       in it, after the binary and options its entries are made under",
            },
            Self::On => args::OptSpec {
                long: Some("on"),
                short: None,
                value: Some("<command>"),
                desc: "Run the tests on the runner <command> starts, such as\n\
                       \"wado run-pjrt\", one at a time; wado compiles them and what\n\
                       they evaluate, and caches no test's result",
            },
            Self::Help => args::HELP_SPEC,
        }
    }
}

fn format_usage() -> String {
    let mut buf = String::new();
    writeln!(buf, "Usage: wado test [options] [files or directories...]").unwrap();
    writeln!(buf).unwrap();
    writeln!(
        buf,
        "Discovers **/*.wado and **/*.md under the project root (skipping what git ignores,"
    )
    .unwrap();
    writeln!(
        buf,
        "submodules, dot-prefixed entries, nested wado.toml, and [test].exclude in wado.toml)."
    )
    .unwrap();
    writeln!(buf).unwrap();
    writeln!(
        buf,
        "A `wado` block in a package's Markdown that names a file in a"
    )
    .unwrap();
    writeln!(
        buf,
        "<!-- {{\"source\": \"./path.wado\"}} --> directly before it, blank lines allowed between,"
    )
    .unwrap();
    writeln!(
        buf,
        "must appear verbatim in that file, and the run must compile the file. Every `wado`"
    )
    .unwrap();
    writeln!(buf, "block of a package's README.md names one.").unwrap();
    writeln!(buf).unwrap();
    writeln!(buf, "Options:").unwrap();
    write!(
        buf,
        "{}",
        args::OptsHelp::default()
            .add(Opt::ALL, |o| o.spec())
            .add(Opt::KNOBS, |o| o.spec())
            .add(RuntimeKnobOpt::ALL, |o| o.spec())
            .add(HostKnobOpt::ALL, |o| o.spec())
            .add(GraphKnobOpt::ALL, |o| o.spec())
            .add(args::ParamOpt::ALL, |o| o.spec())
            .with_developer_knobs()
            .render()
    )
    .unwrap();
    buf
}

/// The package's `[test].exclude`, read from its root. `[test].include`
/// overrides it, which is how a stdlib-style package keeps `*_test.wado`
/// visible inside an excluded directory. `--exclude` is not among them: it
/// reads from the working directory, so [`discover::CommandLinePatterns`]
/// applies it.
pub(crate) fn test_filters(
    pkg_root: &Path,
) -> Result<(discover::ExcludeSet, discover::IncludeSet), CliExit> {
    discover::filters_at::<&str>(pkg_root, |m| (&m.test.exclude, &m.test.include), &[])
}

fn relative_label(invocation_root: &Path, pkg_root: &Path) -> String {
    if pkg_root == invocation_root {
        return ".".to_string();
    }
    pkg_root.strip_prefix(invocation_root).map_or_else(
        |_| pkg_root.display().to_string(),
        |rel| rel.display().to_string(),
    )
}

/// One run of the `*.wado` files and the `*.md` files `paths` name, a directory
/// expanded to what it holds.
fn resolve_paths(paths: Vec<String>) -> Result<PackageRun, CliExit> {
    // A file named twice, or named and also under a named directory, runs once.
    let mut resolved = IndexSet::default();
    let mut named = IndexSet::default();
    let mut markdown = IndexSet::default();
    for path in paths {
        let path = discover::resolve_arg_path(&path)?;
        let p = Path::new(&path);
        if p.is_dir() {
            let (files, docs) = discover::sources_in_dir(p, &test_filters)?;
            resolved.extend(files.iter().map(|f| discover::display_path(f)));
            markdown.extend(docs.iter().map(|f| discover::display_path(f)));
        } else if p.extension().is_some_and(|ext| ext == "md") {
            markdown.insert(path);
        } else {
            named.insert(path.clone());
            resolved.insert(path);
        }
    }
    Ok(PackageRun {
        label: ".".to_string(),
        paths: resolved.into_iter().collect(),
        named,
        markdown: markdown.into_iter().collect(),
    })
}

/// The ceiling on `--parallel`. A worker holds a stdlib snapshot and the memory
/// under it.
pub const MAX_JOBS: usize = 128;

/// What a run of `files` files holds beside its workers: the generators, and
/// the modules loaded and waiting. `mise run test-wado --no-cache`, of 518
/// files, outgrew 14 GiB with 6 workers.
fn memory_of_run(files: usize) -> u64 {
    const PER_FILE: u64 = 64 << 20;
    const MOST: u64 = 4 << 30;
    MOST.min(files as u64 * PER_FILE)
}

/// What a worker holds while it compiles a test file, as the worker count takes
/// it. A file may take [`MEMORY_OF_LARGE_FILE`], and [`MemoryGate`] keeps those
/// from meeting.
const MEMORY_PER_JOB: u64 = 2 << 30;

/// One worker per core, to saturate compile and execute, and no more than
/// `memory_limit` carries, so the kernel does not kill the run. Load derives a
/// lower cap internally (Cranelift JIT is multi-threaded; see `run`). Two at
/// least on a single-core machine, and one where memory holds no more.
fn default_jobs(files: usize) -> usize {
    let by_memory =
        memory_limit().map_or(usize::MAX, |memory| jobs_in(memory, files, MEMORY_PER_JOB));
    jobs_within(cores(), by_memory)
}

/// What a run of `files` files on `jobs` workers does with the memory it frees:
/// kept for reuse where `memory` holds the compiles under way at once even so,
/// and otherwise handed back, since a page kept is room another file lacks.
fn default_freed_memory(memory: Option<u64>, files: usize, jobs: usize) -> FreedMemory {
    /// A compile whose freed pages are kept holds about twice what it uses.
    const RETAINED: u64 = 2 * MEMORY_OF_LARGE_FILE;
    if memory.is_none_or(|memory| jobs_in(memory, files, RETAINED) >= jobs.min(files)) {
        FreedMemory::Retain
    } else {
        FreedMemory::ReturnAtOnce
    }
}

/// What the run's compiles are held within. Pages kept for reuse stay in the
/// resident set the gate reads, so a run keeping them has only its worker count.
fn memory_gate(freed_memory: FreedMemory) -> MemoryGate {
    MemoryGate::new(match freed_memory {
        FreedMemory::Retain => None,
        FreedMemory::Return | FreedMemory::ReturnAtOnce => memory_limit(),
    })
}

/// How many workers of `per_job` bytes `memory` holds beside what a run of
/// `files` files does.
fn jobs_in(memory: u64, files: usize, per_job: u64) -> usize {
    usize::try_from(memory.saturating_sub(memory_of_run(files)) / per_job)
        .expect("a worker count fits in a usize")
}

/// How many workers `cores` runs, at most `by_memory` and at least one.
fn jobs_within(cores: usize, by_memory: usize) -> usize {
    cores.max(2).min(by_memory.max(1))
}

pub fn parse_args(mut parser: lexopt::Parser) -> Result<TestOptions, CliExit> {
    let usage = format_usage();
    let mut paths: Vec<String> = Vec::new();
    let mut filters: Vec<String> = Vec::new();
    let mut test_name_filters: Vec<String> = Vec::new();
    let mut cli_excludes: Vec<String> = Vec::new();
    let mut since: Option<String> = None;
    let mut jobs: Option<usize> = None;
    let mut dirs = args::DirGrants::default();
    let mut no_run = false;
    let mut format = TestFormat::Heartbeat;
    let mut profile = ProfileMode::None;
    let mut coverage: Option<CoverageOptions> = None;
    let mut pgo = false;
    let mut explain_cache = false;
    let mut on: Option<String> = None;
    let mut include: Option<CoverageScope> = None;
    let mut baseline: Option<PathBuf> = None;
    let mut runtime_knobs = RuntimeKnobs::default();
    let mut host: Option<HostKnobs> = None;
    let mut graph = GraphKnobs::default();
    // Each file's optimizer runs on one thread, since `--parallel` already
    // spreads the files across the cores.
    let mut knobs = CompileKnobs {
        opt_threads: Some(1),
        ..CompileKnobs::compile_and_run()
    };
    // `core:log`'s own default is `trace`, which buries a run in the events a
    // library emits while working. `-D log.level=` wins over this.
    knobs
        .params
        .defaults
        .insert("log.level".to_string(), "warn".to_string());
    while let Some(arg) = args::next_arg(&mut parser)? {
        if let Some(k) = args::match_opt(&arg, Opt::KNOBS, |k| k.spec()) {
            knobs.apply(k, &mut parser)?;
        } else if let Some(r) = args::match_opt(&arg, RuntimeKnobOpt::ALL, |r| r.spec()) {
            runtime_knobs.apply(r, &mut parser)?;
        } else if let Some(h) = args::match_opt(&arg, HostKnobOpt::ALL, |h| h.spec()) {
            host.get_or_insert_default().apply(h);
        } else if let Some(d) = args::match_opt(&arg, DeveloperKnobOpt::ALL, |d| d.spec()) {
            knobs.apply_developer(d, &mut parser)?;
        } else if let Some(g) = args::match_opt(&arg, GraphKnobOpt::ALL, |g| g.spec()) {
            graph.apply(g);
        } else if let Some(p) = args::match_opt(&arg, args::ParamOpt::ALL, |p| p.spec()) {
            args::apply_param_opt(&mut knobs.params, p, &mut parser)?;
        } else if let Some(opt) = args::match_opt(&arg, Opt::ALL, |o| o.spec()) {
            match opt {
                Opt::Filter => {
                    filters.push(args::require_string(&mut parser)?);
                }
                Opt::TestName => {
                    test_name_filters.push(args::require_string(&mut parser)?);
                }
                Opt::Exclude => {
                    cli_excludes.push(args::require_string(&mut parser)?);
                }
                Opt::Since => since = Some(args::require_string(&mut parser)?),
                Opt::Parallel => {
                    let val = args::require_string(&mut parser)?;
                    match val.parse::<usize>() {
                        Ok(n) if n > 0 => jobs = Some(n),
                        _ => {
                            return Err(CliExit::error("--parallel requires a positive integer"));
                        }
                    }
                }
                Opt::Format => {
                    let val = args::require_string(&mut parser)?;
                    format = TestFormat::parse(&val).ok_or_else(|| {
                        CliExit::error(format!(
                            "--format requires heartbeat, verbose, or tap, got '{val}'"
                        ))
                    })?;
                }
                Opt::Dir => dirs.add(&mut parser)?,
                Opt::NoDir => dirs.suppress_default(),
                Opt::NoRun => no_run = true,
                Opt::Profile => {
                    profile = runtime::parse_profile(&args::require_string(&mut parser)?)?;
                }
                Opt::Coverage => {
                    let formats = match parser.optional_value() {
                        Some(list) => CoverageFormats::parse(&list.to_string_lossy())?,
                        None => CoverageFormats::default(),
                    };
                    coverage = Some(CoverageOptions {
                        formats,
                        ..CoverageOptions::default()
                    });
                }
                Opt::CoverageInclude => {
                    include = Some(parse_coverage_include(&args::require_string(&mut parser)?)?);
                }
                Opt::CoverageBaseline => {
                    baseline = Some(PathBuf::from(args::require_string(&mut parser)?));
                }
                Opt::Pgo => pgo = true,
                Opt::ExplainCache => explain_cache = true,
                Opt::On => on = Some(args::require_string(&mut parser)?),
                Opt::Help => return Err(CliExit::help(usage)),
            }
        } else if let Value(val) = arg {
            paths.push(val.to_string_lossy().into_owned());
        } else {
            return Err(args::unexpected_arg(arg, &usage));
        }
    }

    if pgo {
        // A profile is one package's whole set of workloads, so a run that
        // leaves some out would overwrite it with part of them.
        if !filters.is_empty()
            || !test_name_filters.is_empty()
            || !cli_excludes.is_empty()
            || since.is_some()
        {
            return Err(CliExit::error(
                "--pgo records every workload, so it takes no --filter, --test-name, --exclude \
                 or --since",
            ));
        }
        if coverage.is_some() {
            return Err(CliExit::error(
                "--pgo and --coverage each measure the run; pick one",
            ));
        }
        if no_run {
            return Err(CliExit::error("--pgo has nothing to record under --no-run"));
        }
    }

    // No args ⇒ project-wide recursion through every nested `wado.toml`.
    // With explicit args, collapse everything into one synthetic root run.
    let mut package_runs: Vec<PackageRun> = if paths.is_empty() {
        let root = Path::new(".");
        discover::discover_tree(root, &test_filters)?
            .into_iter()
            .map(|pkg| PackageRun {
                label: relative_label(root, &pkg.root),
                paths: pkg
                    .files
                    .iter()
                    .map(|p| discover::display_path(p))
                    .collect(),
                named: IndexSet::default(),
                markdown: pkg
                    .markdown
                    .iter()
                    .map(|p| discover::display_path(p))
                    .collect(),
            })
            .collect()
    } else {
        vec![resolve_paths(paths)?]
    };

    // `--filter` and `--exclude` are path patterns, as `[test].exclude` is, and
    // are repeatable: a path is kept if any filter and no exclude matches it.
    if let Some(patterns) = discover::CommandLinePatterns::parse(&filters, &cli_excludes)? {
        for run in &mut package_runs {
            patterns.retain(&mut run.paths)?;
            patterns.retain(&mut run.markdown)?;
        }
    }
    if let Some(revision) = &since {
        let mut affected = Affected::since(revision)?;
        for run in &mut package_runs {
            affected.retain(&mut run.paths)?;
            affected.retain(&mut run.markdown)?;
        }
    }
    package_runs.retain(|run| !run.paths.is_empty() || !run.markdown.is_empty());
    let pgo_profiles = if pgo {
        Some(pgo_profiles(&package_runs)?)
    } else {
        None
    };

    if package_runs.is_empty() {
        let message = if let Some(revision) = since {
            format!("No file is affected since {revision}\n")
        } else if filters.is_empty() {
            "No .wado files found under the project root\n".to_owned()
        } else {
            format!("No .wado files match --filter {filters:?}\n")
        };
        return Err(CliExit {
            message,
            exit_code: 0,
        });
    }

    let files: usize = package_runs.iter().map(|r| r.paths.len()).sum();
    let mut jobs = jobs.unwrap_or_else(|| default_jobs(files)).min(MAX_JOBS);

    if on.is_some() && !matches!(profile, ProfileMode::None) {
        return Err(CliExit::error(
            "--profile samples a guest wado runs, and --on hands the guests to a runner",
        ));
    }
    if on.is_some() && no_run {
        return Err(CliExit::error("--on has nothing to run under --no-run"));
    }

    if matches!(profile, ProfileMode::Guest(_)) {
        if no_run {
            return Err(CliExit::error(
                "--profile has nothing to sample under --no-run",
            ));
        }
        // One profile, so one module: samples from two components would land in
        // one output with no way to tell them apart, and parallel workers would
        // interleave their stacks.
        if files != 1 {
            return Err(CliExit::error(format!(
                "--profile needs exactly one file to profile, found {files} — \
                 narrow it with a path or --filter"
            )));
        }
        jobs = 1;
    }

    if let Some(coverage) = &mut coverage {
        if no_run {
            return Err(CliExit::error(
                "--coverage has nothing to measure under --no-run",
            ));
        }
        coverage.scope = include.unwrap_or_default();
        coverage.baseline = baseline;
    } else if include.is_some() {
        return Err(CliExit::error("--coverage-include needs --coverage"));
    } else if baseline.is_some() {
        return Err(CliExit::error("--coverage-baseline needs --coverage"));
    }
    let measurement = match coverage {
        Some(coverage) => Some(Measurement::Coverage(coverage)),
        None => pgo_profiles.map(|profiles| Measurement::Pgo { profiles }),
    };

    Ok(TestOptions {
        package_runs,
        jobs,
        knobs,
        host: host.unwrap_or_else(|| HostKnobs {
            freed_memory: default_freed_memory(memory_limit(), files, jobs),
        }),
        graph,
        grants: TestGrants {
            dirs: dirs.given(),
            net: runtime_knobs.net.clone(),
        },
        runtime: runtime_knobs,
        no_run,
        test_name_filters,
        format,
        profile,
        measurement,
        explain_cache,
        on,
    })
}

/// The profiles `--pgo` records `runs` into, one for each package they reach
/// into. Fails unless `runs` hold every test file of each such package: a
/// profile is recorded from all of its package's workloads.
fn pgo_profiles(runs: &[PackageRun]) -> Result<BTreeSet<PathBuf>, CliExit> {
    let mut files = BTreeSet::new();
    for path in runs.iter().flat_map(|run| &run.paths) {
        files.insert(
            absolute_existing(Path::new(path))
                .map_err(|e| CliExit::error(format!("reading {path}: {e}")))?,
        );
    }
    let roots: BTreeSet<PathBuf> = files
        .iter()
        .filter_map(|file| package_root(file.parent().expect("a test file has a directory"), &Disk))
        .collect();
    for root in roots {
        for file in discover::package_files(&root, &test_filters)? {
            if !files.contains(&absolute(&file)) {
                return Err(CliExit::error(format!(
                    "--pgo records all of a package's workloads into one profile, but this \
                     run leaves out {} of the package at {}",
                    discover::display_path(
                        file.strip_prefix(&root)
                            .expect("a package's files lie under its root")
                    ),
                    root.display()
                )));
            }
        }
    }
    Ok(files.iter().filter_map(|file| profile_file(file)).collect())
}

/// Compile-stage output. Flows into the load stage, or — under `--no-run`
/// — is dropped after kiln-cache side-effects have been written.
struct CompiledArtifact {
    /// The files whose tests it exports.
    bundle: Bundle,
    /// Shared with the load that reads it.
    wasm: Arc<[u8]>,
    is_todo_module: bool,
    /// What each file's outcome depends on, where none of it is untracked.
    reads: Option<Vec<Vec<Input>>>,
    /// Its place in `PipelineBudget::files`, held until its load ends.
    _file_permit: OwnedSemaphorePermit,
}

/// Load-stage output: a module fully resident in wasmtime. Wrapped in
/// `Arc` so the execute stage can fan out test jobs without re-cloning
/// the heavy wasmtime objects.
///
/// The `Linker` is built once per engine; every test in the module
/// instantiates against it so the four `p3::add_to_linker` calls are
/// amortised across all tests in the module.
///
/// `_module_permit` caps simultaneously-live `Component`s — the heaviest
/// in-flight resource — independent of how channels between stages buffer.
struct LoadedModule {
    /// Where the tests run.
    host: ModuleHost,
    tests: Vec<ParsedTest>,
    is_todo_module: bool,
    /// `--coverage` or `--pgo`: the run's reports, and where this component's
    /// hits land.
    coverage: Option<(Arc<CoverageRun>, Registration)>,
    _module_permit: OwnedSemaphorePermit,
}

/// Where a module's tests run.
enum ModuleHost {
    /// In this process.
    Wado(WadoModule),
    /// On the runner `--on` started, which holds the module.
    Runner(RemoteModule),
}

/// A module loaded into this process's wasmtime.
struct WadoModule {
    engine: Arc<Engine>,
    component: Arc<Component>,
    linker: Arc<Linker<WasiState>>,
    /// What each test's workers run.
    workers: WorkersCtx,
    /// `--profile`: the run's one sampler and its sampling period, shared with
    /// `run` so it can write the profile once every test has fed it.
    profiler: Option<(GuestProfilerSlot, Duration)>,
    /// What each test's store preopens.
    dirs: Vec<(String, String)>,
    /// Whether this module's tests may spawn.
    process: ProcessGrant,
    /// One for every test of the module, so it reports a refusal once.
    net: NetPolicy,
    /// `--max-memory`: how far each memory of a test may grow.
    max_memory: Option<u64>,
}

/// Non-TODO module that failed `Component::new`/`create_linker`. Counted on the
/// `load` axis; does not abort the run.
pub(crate) struct LoadFailure {
    pub(crate) path: String,
}

/// The run's resource caps, shared by every package's pipeline, since the
/// packages run at once.
///
/// `cpu` caps total CPU-bound tasks across all three stages — every worker
/// acquires one permit. This makes `--parallel N` a truthful global cap
/// that per-stage buffer sizes and the number of packages can't multiply.
/// `core:eval`, whose compiles can outlive a package, shares it too.
///
/// `files` caps the bundles between the start of their compile and the end of
/// their load. `cpu` serves in turn, so without it every package's queued
/// compiles would run ahead of the first load, their output held meanwhile.
/// `memory` stops those that would outgrow it together.
///
/// `modules` caps live wasmtime `Component`s independently of channel
/// buffering, bounding peak memory. The permit is held via
/// `LoadedModule::_module_permit` until execute-stage `Arc`s drop.
struct PipelineBudget {
    cpu: Arc<Semaphore>,
    files: Arc<Semaphore>,
    memory: Arc<MemoryGate>,
    modules: Arc<Semaphore>,
    /// What the run's files compile on.
    threads: CompileThreads,
}

impl PipelineBudget {
    fn new(
        cpu: Arc<Semaphore>,
        memory: MemoryGate,
        compile_jobs: usize,
        execute_jobs: usize,
    ) -> Self {
        // A zero-permit semaphore is a stage that never runs.
        assert!(compile_jobs > 0 && execute_jobs > 0);
        Self {
            cpu,
            files: Arc::new(Semaphore::new(compile_jobs)),
            memory: Arc::new(memory),
            modules: Arc::new(Semaphore::new(compile_jobs + execute_jobs)),
            threads: CompileThreads::default(),
        }
    }
}

/// `record_input`/`record_output` mark the stage's output wall-clock span;
/// `add_work` accumulates per-worker durations — the latter is what reveals
/// bottlenecks in a well-overlapped pipeline (the streaming span is
/// indistinguishable from total wall-clock).
struct StageObserver {
    first_input_at: Mutex<Option<Instant>>,
    last_output_at: Mutex<Option<Instant>>,
    work_time: Mutex<Duration>,
}

impl StageObserver {
    fn new() -> Self {
        Self {
            first_input_at: Mutex::new(None),
            last_output_at: Mutex::new(None),
            work_time: Mutex::new(Duration::ZERO),
        }
    }

    fn record_input(&self) {
        let mut guard = lock(&self.first_input_at);
        if guard.is_none() {
            *guard = Some(Instant::now());
        }
    }

    fn record_output(&self) {
        *lock(&self.last_output_at) = Some(Instant::now());
    }

    fn add_work(&self, d: Duration) {
        *lock(&self.work_time) += d;
    }

    fn work_time(&self) -> Duration {
        *lock(&self.work_time)
    }
}

struct TestJob {
    module: Arc<LoadedModule>,
    eval_host: Arc<EvalHost>,
    /// The file declaring the test.
    path: String,
    test_name: String,
    display_name: String,
    expect_trap: bool,
    todo: Option<TodoMark>,
    timeout: Duration,
}

/// Regular tests are Pass/Fail. TODO tests live on a separate axis:
/// `TodoPending` trapped as expected, `TodoResolved` passed unexpectedly.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum TestOutcome {
    Pass,
    Fail,
    TodoPending,
    TodoResolved,
}

pub(crate) struct TestResult {
    pub(crate) file_path: String,
    pub(crate) test_name: String,
    pub(crate) display_name: String,
    pub(crate) outcome: TestOutcome,
    pub(crate) error: Option<String>,
    pub(crate) duration: Duration,
    /// Fuel the test's store spent, instantiation included, under
    /// `--report-fuel`.
    pub(crate) fuel: Option<u64>,
    /// The regions the test measured through `core:fuel`, empty unless metered.
    pub(crate) fuel_regions: Vec<FuelRegion>,
    /// Captured guest stdout/stderr (see `runtime::create_test_store`).
    /// Empty when nothing was printed, or when the test never got as far
    /// as calling its test function (`fail_result`'s setup-time failures).
    pub(crate) stdout: String,
    pub(crate) stderr: String,
}

impl TestResult {
    /// The advice a resolved TODO test carries.
    pub(crate) fn resolved_advice(&self) -> &str {
        assert!(self.outcome == TestOutcome::TodoResolved);
        self.error
            .as_deref()
            .expect("a resolved TODO carries its advice")
    }

    /// What the test cost: its duration, and its fuel and that of each region
    /// it measured where it was metered.
    pub(crate) fn cost(&self) -> String {
        let duration = format_duration(self.duration);
        let Some(fuel) = self.fuel else {
            return duration;
        };
        let mut cost = format!("{duration}, fuel {fuel}");
        for region in &self.fuel_regions {
            cost.push_str(&format!("; {} {}", region.label, region.fuel));
        }
        cost
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum TestKind {
    Normal,
    ExpectTrap,
    Todo,
}

/// Parser for `test-(trap-|todo-)?(tm{N}s-)?{index}(-{name})?` exports.
/// Tolerant of two edges so a stray name doesn't drop a test from the
/// run: malformed `tm…-` (e.g. `tmfoo-…`) falls into the index/name
/// branch, and trailing-dash names (`test-0-`) render as `<test {index}>`.
#[derive(Debug, PartialEq, Eq)]
struct TestExportName {
    kind: TestKind,
    /// What `#[timeout(seconds = N)]` wrote.
    timeout: Option<Duration>,
    /// Human-readable display: the `name` segment with `-` → `_`,
    /// or `<test {index}>` when no name was provided.
    display: String,
}

/// Parse a `test-…` component export into its kind, timeout, and display name.
///
/// Returns `None` if the name doesn't begin with the `test-` family of prefixes,
/// so callers can use it both as a filter and as a parser.
fn parse_test_export(name: &str) -> Option<TestExportName> {
    let (kind, rest) = if let Some(rest) = name.strip_prefix("test-trap-") {
        (TestKind::ExpectTrap, rest)
    } else if let Some(rest) = name.strip_prefix("test-todo-") {
        (TestKind::Todo, rest)
    } else {
        let rest = name.strip_prefix("test-")?;
        (TestKind::Normal, rest)
    };

    let (timeout, rest) = parse_timeout_segment(rest);

    let display = match rest.find('-') {
        Some(idx) if idx + 1 < rest.len() => rest[idx + 1..].replace('-', "_"),
        // No `-` at all, or a trailing `-` with no name segment: fall
        // back to the bare-index display so we never produce an empty
        // string.
        Some(idx) => format!("<test {}>", &rest[..idx]),
        None => format!("<test {rest}>"),
    };

    Some(TestExportName {
        kind,
        timeout,
        display,
    })
}

/// Strip an optional `tm{N}s-` segment, returning the timeout of `N` seconds
/// (if any) and the remainder. A malformed `tm…` (no trailing `s-`, non-numeric
/// N) is treated as part of the name rather than a timeout.
fn parse_timeout_segment(rest: &str) -> (Option<Duration>, &str) {
    let split = rest
        .strip_prefix("tm")
        .and_then(|after| after.split_once("s-"));
    match split.map(|(seconds, after)| (seconds.parse(), after)) {
        Some((Ok(seconds), after)) => (Some(Duration::from_secs(seconds)), after),
        Some((Err(_), _)) | None => (None, rest),
    }
}

/// A `#![TODO]` module that failed to compile.
/// Treated as a passing result since the module is expected to have errors.
pub(crate) struct TodoCompileError {
    pub(crate) path: String,
}

/// A non-TODO module that failed to compile.
/// Counted on the `compile` axis of the summary; does not abort the run so
/// other files still get a chance to compile and report.
pub(crate) struct CompileFailure {
    pub(crate) path: String,
    pub(crate) message: Option<String>,
}

/// Per-bundle outcome from the **compile** stage.
enum CompileOutcome {
    Compiled(CompiledArtifact),
    /// Several files failed to compile as one, which says nothing of any of
    /// them: each compiles alone next.
    Apart(Bundle),
    TodoCompileError(TodoCompileError),
    CompileFailure(CompileFailure),
}

/// Per-bundle outcome from the **load** stage.
enum LoadOutcome {
    Loaded {
        module: Arc<LoadedModule>,
        /// One for each file. The load stage's alone: the execute stage never
        /// reads them.
        files: Vec<LoadedFile>,
    },
    /// One for each file.
    LoadFailures(Vec<LoadFailure>),
}

/// A file whose tests a loaded module holds.
struct LoadedFile {
    path: String,
    tests: usize,
    /// What the compile read, where those reads decide every test's outcome,
    /// so a pass can be cached, or why they do not.
    cache_reads: Result<Vec<Input>, Uncached>,
}

/// One discovered test export, paired with its raw export name.
struct ParsedTest {
    /// The file declaring it.
    path: String,
    export_name: String,
    parsed: TestExportName,
    /// Original `test "name"` string recovered from the `org.wado-lang.test-names`
    /// custom section (`None` for unnamed tests). Preferred over
    /// `parsed.display` for output because it is lossless.
    original_name: Option<String>,
    /// The component imports it may call, from the same section.
    imports: Vec<String>,
}

impl ParsedTest {
    /// Label shown in test output: the lossless source name when available,
    /// otherwise the kebab-derived fallback (`simple`, `<test 3>`, …).
    fn display_name(&self) -> String {
        self.original_name
            .clone()
            .unwrap_or_else(|| self.parsed.display.clone())
    }
}

/// What the task working on the file at `path` returned. A panic in it names
/// the file before it ends the run: the panic's own message names only the
/// code that raised it.
async fn joined_testing<T>(task: JoinHandle<T>, path: String) -> T {
    let result = task.await;
    if result.is_err() {
        eprintln!("error: a panic ended the run while testing {path}");
    }
    joined(result)
}

/// **Stage 1 worker** — run the wado compiler over one bundle and
/// emit the wasm bytes. No wasmtime touched here, so `--no-run` can cut
/// the pipeline immediately after this stage and pay zero Cranelift cost.
///
/// Per-file log lines are emitted as compilation finishes; under parallel
/// scheduling they interleave across workers, but the leading `[elapsed]`
/// prefix records actual completion time.
async fn compile_artifact(
    bundle: Bundle,
    flags: Arc<CompileFlags>,
    observer: Arc<StageObserver>,
    run_cache: Arc<RunCache>,
    reporter: Arc<dyn TestReporter>,
    file_permit: OwnedSemaphorePermit,
    memory: Arc<MemoryGate>,
) -> CompileOutcome {
    let compile_start = Instant::now();
    let scope = run_cache.scoped();
    let compile_result = if let [path] = &*bundle.members {
        let cache = Some(Arc::clone(&scope));
        compile::try_compile_with_run_cache(path, &flags, cache, Some(&memory))
            .await
            .map(|result| CompiledTests {
                wasm: result.wasm,
                is_todo_module: result.is_todo_module,
                reads: scope.reads().map(|reads| vec![reads]),
            })
    } else {
        let files: Vec<&Path> = bundle.members.iter().map(Path::new).collect();
        let compiled = compile::try_compile_tests(&files, &flags, scope, &memory);
        let Some(compiled) = compiled.await else {
            observer.add_work(compile_start.elapsed());
            return CompileOutcome::Apart(bundle);
        };
        Ok(compiled)
    };
    let compile_duration = compile_start.elapsed();
    observer.add_work(compile_duration);

    let path = bundle.label().to_string();
    match compile_result {
        Ok(compiled) => {
            for member in &bundle.members {
                reporter.on_compile(member, CompileEvent::Ok, compile_duration);
            }
            CompileOutcome::Compiled(CompiledArtifact {
                bundle,
                wasm: Arc::from(compiled.wasm),
                is_todo_module: compiled.is_todo_module,
                reads: compiled.reads,
                _file_permit: file_permit,
            })
        }
        Err(failure) if failure.is_todo_module => {
            reporter.on_compile(&path, CompileEvent::TodoModule, compile_duration);
            CompileOutcome::TodoCompileError(TodoCompileError { path })
        }
        Err(failure) => {
            reporter.on_compile(
                &path,
                CompileEvent::Failed {
                    detail: failure.message.clone(),
                },
                compile_duration,
            );
            CompileOutcome::CompileFailure(CompileFailure {
                path,
                message: failure.message,
            })
        }
    }
}

/// **Stage 2 worker**, in this process — hand the wasm bytes to wasmtime:
/// create an `Engine`, AOT-compile the `Component` and build the WASI P3
/// `Linker`. This is the expensive Cranelift step — kept off the critical path
/// of `--no-run` and of stage 1.
fn load_into_wado(
    wasm: &[u8],
    opt_level: wasmtime::OptLevel,
    profile: &ProfileMode,
    runtime_knobs: RuntimeKnobs,
    grants: FileGrants,
    profiler_slot: Option<&GuestProfilerSlot>,
) -> Result<(WadoModule, Interface)> {
    let engine = Arc::new(test_engine(opt_level, profile, &runtime_knobs)?);
    let component = Arc::new(Component::new(&engine, wasm)?);
    let linker = Arc::new(runtime::create_test_linker(&component)?);
    let workers = WorkersCtx::new(&linker, &component, runtime_knobs.max_memory)?;
    let profiler = match (profile, profiler_slot) {
        (ProfileMode::Guest(guest), Some(slot)) => {
            let interval = guest.interval;
            *lock(slot) = Some(GuestProfiler::new_component(
                &engine,
                "wado",
                interval,
                (*component).clone(),
                std::iter::empty::<(String, wasmtime::Module)>(),
            )?);
            Some((Arc::clone(slot), interval))
        }
        _ => None,
    };
    let interface = Interface::of(&component, &engine);
    let module = WadoModule {
        engine,
        component,
        linker,
        workers,
        profiler,
        dirs: grants.dirs,
        process: runtime_knobs.process,
        net: NetPolicy::new(grants.net, GrantedBy::Test),
        max_memory: runtime_knobs.max_memory,
    };
    Ok((module, interface))
}

/// The import of the component `interface` describes that can decide how one of
/// `tests` ends, so no pass of theirs is cached.
fn deciding_import<'a>(tests: &[&ParsedTest], interface: &'a Interface) -> Option<&'a str> {
    let called: IndexSet<&str> = tests
        .iter()
        .flat_map(|test| &test.imports)
        .map(String::as_str)
        .collect();
    // An import the component does not have is a world function a dependency
    // provides, and nothing says which imports that dependency calls.
    let composed = called
        .iter()
        .any(|name| !interface.imports.iter().any(|import| import == name));
    let imports = interface.imports.iter().map(String::as_str);
    outcome_deciding_import(imports.filter(|name| composed || called.contains(name)))
}

/// **Stage 2's end** — discover the test exports of the module `loaded` holds,
/// or report why it did not load.
///
/// `module_permit` is acquired by the caller (so the wait is observable
/// as backpressure on the load channel, not as inflated `load_duration`)
/// and moved into the resulting `LoadedModule` so the budget slot is
/// held for the module's entire downstream lifetime.
fn load_module(
    artifact: CompiledArtifact,
    loaded: Result<(ModuleHost, Interface), String>,
    load_duration: Duration,
    coverage_run: Option<&Arc<CoverageRun>>,
    module_permit: OwnedSemaphorePermit,
    reporter: &Arc<dyn TestReporter>,
) -> LoadOutcome {
    let wasm = &*artifact.wasm;
    match loaded {
        Ok((host, interface)) => {
            // Recover original (lossless) test names from the custom section
            // the compiler embeds. Keyed by kebab export name. The compiler
            // emits an entry for every test export, so a discovered test
            // export missing here is an internal inconsistency → panic.
            let mut entries: IndexMap<String, TestEntry> = test_names::read_from_component(wasm)
                .unwrap_or_default()
                .into_iter()
                .map(|entry| (entry.export_name.clone(), entry))
                .collect();

            let members = &artifact.bundle.members;
            let mut tests: Vec<ParsedTest> = Vec::new();
            for name in &interface.exports {
                let (member, alone) = test_export_member(name).unwrap_or_else(|| (0, name.clone()));
                if let Some(parsed) = parse_test_export(&alone) {
                    let entry = entries.swap_remove(name).unwrap_or_else(|| {
                        panic!(
                            "test export {name:?} has no entry in the {:?} custom section \
                             of {} — compiler/runner test-name encoding is out of sync",
                            test_names::SECTION_NAME,
                            artifact.bundle.label(),
                        )
                    });
                    tests.push(ParsedTest {
                        path: members[member].clone(),
                        export_name: name.clone(),
                        parsed,
                        original_name: entry.original_name,
                        imports: entry.imports,
                    });
                }
            }

            // A component without the section measured no module, so every
            // one it counts is in a component that has it.
            let coverage = coverage_run
                .filter(|run| run.measures(tests.len()))
                .and_then(|run| {
                    let plans = read_from_component(wasm)?;
                    let label = artifact.bundle.label();
                    Some((Arc::clone(run), run.register(label, &plans)?))
                });
            let paths = artifact.bundle.members;
            let reads: Vec<Option<Vec<Input>>> = match artifact.reads {
                Some(reads) => reads.into_iter().map(Some).collect(),
                None => vec![None; paths.len()],
            };
            let files: Vec<LoadedFile> = paths
                .into_iter()
                .zip(reads)
                .map(|(path, reads)| {
                    let own: Vec<&ParsedTest> = tests.iter().filter(|t| t.path == path).collect();
                    let cache_reads = match (reads, deciding_import(&own, &interface)) {
                        (None, _) => Err(Uncached::Untracked),
                        (Some(_), Some(name)) => Err(Uncached::Imports(name.to_string())),
                        (Some(reads), None) => Ok(reads),
                    };
                    reporter.on_load(
                        &path,
                        LoadEvent::Ok {
                            test_count: own.len(),
                        },
                        load_duration,
                    );
                    LoadedFile {
                        tests: own.len(),
                        path,
                        cache_reads,
                    }
                })
                .collect();
            LoadOutcome::Loaded {
                module: Arc::new(LoadedModule {
                    host,
                    tests,
                    is_todo_module: artifact.is_todo_module,
                    coverage,
                    _module_permit: module_permit,
                }),
                files,
            }
        }
        Err(e) => {
            let failures = artifact.bundle.members.into_iter().map(|path| {
                let detail = Some(e.clone());
                reporter.on_load(&path, LoadEvent::Failed { detail }, load_duration);
                LoadFailure { path }
            });
            LoadOutcome::LoadFailures(failures.collect())
        }
    }
}

/// Drive a `Receiver<T>` as a pinned `Stream<Item = T>` so the same
/// `buffer_unordered` pattern composes across all three stages.
///
/// `Pin<Box<…>>` is needed because `stream::unfold` produces a non-`Unpin`
/// stream (its state holds an async block), and `buffer_unordered`
/// requires its input stream to be `Unpin`. Boxing once at the receiver
/// boundary keeps the rest of the pipeline composable.
fn receiver_stream<T: Send + 'static>(
    rx: mpsc::Receiver<T>,
) -> Pin<Box<dyn stream::Stream<Item = T> + Send>> {
    Box::pin(stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|v| (v, rx))
    }))
}

/// **Stage 1 driver** — fan bundles out over the shared CPU budget, run
/// the wado compiler on each, and route each outcome to its sink. Returns
/// when the input is exhausted, the files of a bundle that failed included;
/// the senders dropped on return signal stage completion to downstream
/// stages.
///
/// The compile future borrows `Cell`/`RefCell` internals (non-Send), so
/// we can't `tokio::spawn` it onto the multi-thread runtime. Instead,
/// each bundle is driven by a current-thread runtime of its own on one of the
/// run's compile threads — the non-Send state never crosses threads.
///
/// Returns how many files compiled, irrespective of what happens downstream,
/// so the caller can compute `compile_ok` additively even when `--no-run`
/// drains the load stage.
async fn run_compile_stage(
    mut bundles: Vec<Bundle>,
    flags: Arc<CompileFlags>,
    parallelism: usize,
    budget: Arc<PipelineBudget>,
    observer: Arc<StageObserver>,
    artifact_tx: mpsc::Sender<CompiledArtifact>,
    todo_tx: mpsc::Sender<TodoCompileError>,
    cfail_tx: mpsc::Sender<CompileFailure>,
    run_cache: Arc<RunCache>,
    reporter: Arc<dyn TestReporter>,
) -> usize {
    let mut compiled_count = 0_usize;

    // Again for the files of each bundle that failed, one at a time.
    while !bundles.is_empty() {
        let mut stream = stream::iter(std::mem::take(&mut bundles))
            .map(|bundle| {
                observer.record_input();
                let flags = Arc::clone(&flags);
                let observer_inner = Arc::clone(&observer);
                let budget = Arc::clone(&budget);
                let run_cache = Arc::clone(&run_cache);
                let reporter = Arc::clone(&reporter);
                let testing = bundle.label().to_string();
                // Spawn each per-fixture worker as an independent task so
                // its progress is not gated by `buffer_unordered`'s outer
                // polling state. If the outer loop is briefly parked on
                // `artifact_tx.send` (channel full), the spawned tasks
                // still progress and release their CPU permit on completion.
                let task = tokio::spawn(async move {
                    let file_permit = Arc::clone(&budget.files)
                        .acquire_owned()
                        .await
                        .expect("files semaphore closed");
                    budget.memory.opened().await;
                    let memory = Arc::clone(&budget.memory);
                    // Acquire one CPU permit (shared across all three
                    // stages) — held for the entire compile body so the
                    // pipeline's total in-flight CPU work is `≤ cpus`,
                    // regardless of how compile/load/execute overlap.
                    let _cpu_permit = budget.cpu.acquire().await.expect("cpu semaphore closed");
                    budget
                        .threads
                        .run(move || {
                            current_thread_runtime().block_on(compile_artifact(
                                bundle,
                                flags,
                                observer_inner,
                                run_cache,
                                reporter,
                                file_permit,
                                memory,
                            ))
                        })
                        .await
                });
                joined_testing(task, testing)
            })
            .buffer_unordered(parallelism.max(1));

        while let Some(outcome) = stream.next().await {
            match outcome {
                CompileOutcome::Compiled(a) => {
                    compiled_count += a.bundle.members.len();
                    if artifact_tx.send(a).await.is_ok() {
                        observer.record_output();
                    }
                }
                CompileOutcome::Apart(bundle) => bundles.extend(bundle.apart()),
                CompileOutcome::TodoCompileError(t) => {
                    if todo_tx.send(t).await.is_ok() {
                        observer.record_output();
                    }
                }
                CompileOutcome::CompileFailure(f) => {
                    if cfail_tx.send(f).await.is_ok() {
                        observer.record_output();
                    }
                }
            }
        }
    }
    compiled_count
}

/// **Stage 2 driver** — consume `CompiledArtifact`s as they stream in
/// from stage 1, acquire a `modules` permit (capping live wasmtime
/// `Component`s globally), run `Component::new` under the shared CPU
/// budget, and route to the loaded/failure sinks. Each loaded engine is
/// registered with the epoch ticker (via `Weak<Engine>` so dropping the
/// module also removes its tick obligation).
///
/// The module permit is acquired BEFORE `spawn_blocking` so the wait
/// shows up as channel backpressure on stage 1, not as inflated load
/// duration. The permit is then moved into `LoadedModule` and lives
/// until the last `Arc<LoadedModule>` drops, releasing the slot for
/// the next module.
async fn run_load_stage(
    artifact_rx: mpsc::Receiver<CompiledArtifact>,
    opt_level: wasmtime::OptLevel,
    profile: ProfileMode,
    runtime_knobs: RuntimeKnobs,
    parallelism: usize,
    cpu_budget: Arc<Semaphore>,
    modules_budget: Arc<Semaphore>,
    observer: Arc<StageObserver>,
    loaded_tx: mpsc::Sender<Arc<LoadedModule>>,
    lfail_tx: mpsc::Sender<LoadFailure>,
    epoch_ticker: Arc<EpochTicker>,
    runner: Option<Arc<Runner>>,
    grants: Arc<SettledGrants>,
    profiler_slot: Option<GuestProfilerSlot>,
    coverage_run: Option<Arc<CoverageRun>>,
    reporter: Arc<dyn TestReporter>,
) -> LoadTally {
    let mut tally = LoadTally::default();

    let mut stream = receiver_stream(artifact_rx)
        .map(|artifact| {
            observer.record_input();
            let cpu_budget = Arc::clone(&cpu_budget);
            let modules_budget = Arc::clone(&modules_budget);
            let observer_inner = Arc::clone(&observer);
            let reporter = Arc::clone(&reporter);
            let profile_for_load = profile.clone();
            let slot_for_load = profiler_slot.clone();
            let coverage_for_load = coverage_run.clone();
            let testing = artifact.bundle.label().to_string();
            let runtime_knobs = runtime_knobs.clone();
            let runner = runner.clone();
            let grants = Arc::clone(&grants);
            // Each load worker is its own task so its progress is not
            // gated by `buffer_unordered`'s outer poll.
            let task = tokio::spawn(async move {
                // `modules` permit caps simultaneously-live wasmtime
                // `Component`s globally; acquired here so the wait
                // shows as channel backpressure (small in-flight set
                // of wasm bytes), not as inflated load duration once
                // we actually start `Component::new`.
                let module_permit = modules_budget
                    .acquire_owned()
                    .await
                    .expect("modules semaphore closed");
                // The files of one bundle are of one package, and so are
                // granted the same.
                let grants = grants.for_file(artifact.bundle.label());
                let wasm = Arc::clone(&artifact.wasm);
                let load_start = Instant::now();
                let loaded = match runner {
                    Some(runner) => runner
                        .load(artifact.bundle.label(), wasm, grants)
                        .await
                        .map(|(module, interface)| (ModuleHost::Runner(module), interface)),
                    None => {
                        // CPU permit (shared with compile + execute) so Cranelift
                        // JIT work doesn't oversubscribe cores.
                        let _cpu_permit = cpu_budget
                            .acquire_owned()
                            .await
                            .expect("cpu semaphore closed");
                        joined(
                            tokio::task::spawn_blocking(move || {
                                load_into_wado(
                                    &wasm,
                                    opt_level,
                                    &profile_for_load,
                                    runtime_knobs,
                                    grants,
                                    slot_for_load.as_ref(),
                                )
                            })
                            .await,
                        )
                        .map(|(module, interface)| (ModuleHost::Wado(module), interface))
                        .map_err(|e| format!("{e:#}"))
                    }
                };
                let load_duration = load_start.elapsed();
                observer_inner.add_work(load_duration);
                load_module(
                    artifact,
                    loaded,
                    load_duration,
                    coverage_for_load.as_ref(),
                    module_permit,
                    &reporter,
                )
            });
            joined_testing(task, testing)
        })
        .buffer_unordered(parallelism.max(1));

    while let Some(outcome) = stream.next().await {
        match outcome {
            LoadOutcome::Loaded { module, files } => {
                tally.files.extend(files);
                if let ModuleHost::Wado(wado) = &module.host {
                    epoch_ticker.register(&wado.engine);
                }
                if loaded_tx.send(module).await.is_ok() {
                    observer.record_output();
                }
            }
            LoadOutcome::LoadFailures(failures) => {
                for f in failures {
                    if lfail_tx.send(f).await.is_ok() {
                        observer.record_output();
                    }
                }
            }
        }
    }
    tally
}

/// What the load stage passed on.
#[derive(Default)]
struct LoadTally {
    files: Vec<LoadedFile>,
}

impl LoadTally {
    /// The files that run no test.
    fn skipped(&self) -> usize {
        self.files.iter().filter(|file| file.tests == 0).count()
    }
}

/// **Stage 3 driver** — consume `LoadedModule`s as they stream in,
/// fan each module's test exports out into individual jobs, and run up
/// to `parallelism` jobs concurrently. Results stream through
/// `result_tx` so the collector can attach them to the per-file display
/// order without waiting for the full pipeline to drain.
///
/// Each job is a bare async future (not `tokio::spawn`'d) so that
/// dropping the outer stream — for example because the pipeline is
/// being torn down — actually cancels the in-flight test rather than
/// leaving it as a detached background task.
async fn run_execute_stage(
    loaded_rx: mpsc::Receiver<Arc<LoadedModule>>,
    parallelism: usize,
    cpu_budget: Arc<Semaphore>,
    eval_host: Arc<EvalHost>,
    observer: Arc<StageObserver>,
    result_tx: mpsc::Sender<TestResult>,
    reporter: Arc<dyn TestReporter>,
    timeout_scale: u32,
) {
    // Each loaded module fans out into 0+ test jobs. `flat_map` keeps
    // backpressure honest: as soon as one module's jobs are queued, the
    // next module can start loading without waiting for the first
    // module's tests to finish executing.
    let jobs_stream = receiver_stream(loaded_rx).flat_map(|module| {
        let jobs: Vec<TestJob> = module
            .tests
            .iter()
            .map(|t| TestJob {
                module: module.clone(),
                eval_host: Arc::clone(&eval_host),
                path: t.path.clone(),
                test_name: t.export_name.clone(),
                display_name: t.display_name(),
                expect_trap: t.parsed.kind == TestKind::ExpectTrap,
                todo: (t.parsed.kind == TestKind::Todo).then_some(if module.is_todo_module {
                    TodoMark::Module
                } else {
                    TodoMark::Test
                }),
                timeout: t.parsed.timeout.unwrap_or(DEFAULT_TIMEOUT) * timeout_scale,
            })
            .collect();
        stream::iter(jobs)
    });

    let mut stream = jobs_stream
        .map(|job| {
            observer.record_input();
            let cpu_budget = Arc::clone(&cpu_budget);
            let testing = job.path.clone();
            // Spawn each test as an independent task. Dropping the
            // outer stream does NOT cancel a running guest wasm
            // function — but `EpochTicker`'s background epoch
            // increments will trap a runaway test at its
            // `#[timeout]` deadline regardless of polling state,
            // so a long-running test still terminates cleanly when
            // the pipeline is torn down. The spawn also breaks the
            // outer-await-pause cycle that the compile and load
            // stages had with their CPU permits: a paused execute
            // loop on `result_tx.send` no longer freezes the
            // in-flight test futures (which hold `Arc<LoadedModule>`
            // and thus modules-budget permits).
            let task = tokio::spawn(async move { run_single_test(&job, cpu_budget).await });
            joined_testing(task, testing)
        })
        .buffer_unordered(parallelism.max(1));

    while let Some(result) = stream.next().await {
        observer.add_work(result.duration);
        reporter.on_test_result(&result);
        if result_tx.send(result).await.is_ok() {
            observer.record_output();
        }
    }
}

/// Per-stage wall-clock timing reported in the three-axis summary so the
/// user can see where the pipeline's time actually went. With the 3-stage
/// streaming design, these overlap heavily — each duration is the wall
/// time from the stage's first input to its last output.
#[derive(Default, Clone, Copy)]
pub(crate) struct StageTimings {
    pub(crate) compile: Duration,
    pub(crate) load: Duration,
    pub(crate) execute: Duration,
}

impl StageTimings {
    fn merge(&mut self, other: StageTimings) {
        self.compile += other.compile;
        self.load += other.load;
        self.execute += other.execute;
    }
}

/// Aggregate output of [`run_pipeline`]: every per-file/per-test outcome
/// sorted into the bucket the caller needs for reporting, plus the
/// per-stage wall-clock breakdown.
///
/// `compiled_count` is the number of files stage 1 compiled — needed so
/// `compile_ok` can be derived additively in both run and `--no-run` modes
/// from the same formula:
/// `compile_ok = compiled_count + todo_compile_errors.len()`.
///
/// `load.files` holds the files that cleared the load stage (and therefore
/// reached the execute stage); it's tracked explicitly because files with
/// zero `#[test]` exports leave no trace in `test_results`, and under
/// `--no-run` the load stage doesn't run so it is empty.
struct PipelineOutcome {
    compiled_count: usize,
    load: LoadTally,
    test_results: Vec<TestResult>,
    todo_compile_errors: Vec<TodoCompileError>,
    compile_failures: Vec<CompileFailure>,
    load_failures: Vec<LoadFailure>,
    timings: StageTimings,
}

/// Drive the three pipeline stages with bounded mpsc channels between
/// them. Each stage runs concurrently; the channels apply backpressure
/// so a slow stage keeps upstream from racing ahead. Sink channels
/// (todo / compile-failure / load-failure / test-result) are drained
/// by dedicated collector tasks in parallel.
///
/// Resource bounds are owned by `PipelineBudget`, not by the channel
/// buffers: a shared CPU semaphore caps combined compile + load
/// parallelism so the streaming overlap doesn't oversubscribe physical
/// cores, and a `modules` semaphore caps the number of fully-loaded
/// wasmtime `Component`s alive at any moment so peak memory stays
/// bounded regardless of stage-rate skew. Inter-stage channels are
/// therefore small (just enough to keep the pipeline non-bursty), with
/// the real limits enforced at the per-task-acquire points.
///
/// Under `--no-run`, where the run has no `epoch_ticker`, the load and
/// execute stages are replaced with "drain to /dev/null" tasks so the
/// compile stage producers don't block on a full channel — all the work
/// after stage 1 disappears.
async fn run_pipeline(
    bundles: Vec<Bundle>,
    flags: Arc<CompileFlags>,
    budget: Arc<PipelineBudget>,
    compile_jobs: usize,
    load_jobs: usize,
    execute_jobs: usize,
    grants: Arc<SettledGrants>,
    eval_host: Arc<EvalHost>,
    epoch_ticker: Option<Arc<EpochTicker>>,
    runner: Option<Arc<Runner>>,
    profile: ProfileMode,
    runtime_knobs: RuntimeKnobs,
    profiler_slot: Option<GuestProfilerSlot>,
    reporter: Arc<dyn TestReporter>,
    run_cache: Arc<RunCache>,
    coverage_run: Option<Arc<CoverageRun>>,
) -> PipelineOutcome {
    let opt_level = flags.knobs.opt_level.to_wasmtime();

    // Inter-stage channel capacities: small. The `modules` semaphore
    // and per-stage `buffer_unordered` caps are what actually limit
    // concurrency and memory; the channels just need enough slack to
    // keep each stage's dequeue/enqueue from forming a strict
    // rendezvous.
    let artifact_cap = compile_jobs.max(1);
    let loaded_cap = load_jobs.max(1);
    let result_cap = execute_jobs.max(1) * 2;
    let sink_cap = compile_jobs.max(1);

    let (artifact_tx, artifact_rx) = mpsc::channel::<CompiledArtifact>(artifact_cap);
    let (loaded_tx, loaded_rx) = mpsc::channel::<Arc<LoadedModule>>(loaded_cap);
    let (todo_tx, todo_rx) = mpsc::channel::<TodoCompileError>(sink_cap);
    let (cfail_tx, cfail_rx) = mpsc::channel::<CompileFailure>(sink_cap);
    let (lfail_tx, lfail_rx) = mpsc::channel::<LoadFailure>(sink_cap);
    let (result_tx, result_rx) = mpsc::channel::<TestResult>(result_cap);

    let compile_observer = Arc::new(StageObserver::new());
    let load_observer = Arc::new(StageObserver::new());
    let execute_observer = Arc::new(StageObserver::new());

    let timeout_scale = if coverage_run.is_some() {
        MEASURED_TIMEOUT_SCALE
    } else {
        1
    };
    let compile_future = run_compile_stage(
        bundles,
        flags.clone(),
        compile_jobs,
        budget.clone(),
        compile_observer.clone(),
        artifact_tx,
        todo_tx,
        cfail_tx,
        run_cache.clone(),
        reporter.clone(),
    );

    let load_future: Pin<Box<dyn Future<Output = LoadTally> + Send>> =
        if let Some(ticker) = epoch_ticker.as_ref() {
            Box::pin(run_load_stage(
                artifact_rx,
                opt_level,
                profile.clone(),
                runtime_knobs,
                load_jobs,
                budget.cpu.clone(),
                budget.modules.clone(),
                load_observer.clone(),
                loaded_tx,
                lfail_tx,
                ticker.clone(),
                runner,
                grants,
                profiler_slot.clone(),
                coverage_run,
                reporter.clone(),
            ))
        } else {
            // Drain the artifact channel so compile-stage producers don't
            // stall on a closed sink. Drop downstream senders explicitly
            // to short-circuit later stages.
            drop(loaded_tx);
            drop(lfail_tx);
            Box::pin(async move {
                let mut rx = artifact_rx;
                while rx.recv().await.is_some() {}
                LoadTally::default()
            })
        };

    let execute_future: Pin<Box<dyn Future<Output = ()> + Send>> = if epoch_ticker.is_some() {
        Box::pin(run_execute_stage(
            loaded_rx,
            execute_jobs,
            budget.cpu.clone(),
            eval_host,
            execute_observer.clone(),
            result_tx,
            reporter.clone(),
            timeout_scale,
        ))
    } else {
        drop(result_tx);
        Box::pin(async move {
            let mut rx = loaded_rx;
            while rx.recv().await.is_some() {}
        })
    };

    // All seven tasks (3 stages + 4 collectors) run concurrently as
    // independent runtime tasks. A panic in any of them is a bug in the
    // compiler or the runner, and `try_join!` ends the run at the first
    // one rather than once the stages ahead of it drain.
    let (compiled_count, load, (), todos, cfails, lfails, results) = joined(futures::try_join!(
        tokio::spawn(compile_future),
        tokio::spawn(load_future),
        tokio::spawn(execute_future),
        tokio::spawn(collect_into_vec(todo_rx)),
        tokio::spawn(collect_into_vec(cfail_rx)),
        tokio::spawn(collect_into_vec(lfail_rx)),
        tokio::spawn(collect_into_vec(result_rx)),
    ));

    PipelineOutcome {
        compiled_count,
        load,
        test_results: results,
        todo_compile_errors: todos,
        compile_failures: cfails,
        load_failures: lfails,
        timings: StageTimings {
            compile: compile_observer.work_time(),
            load: load_observer.work_time(),
            execute: execute_observer.work_time(),
        },
    }
}

async fn collect_into_vec<T>(mut rx: mpsc::Receiver<T>) -> Vec<T> {
    let mut out = Vec::new();
    while let Some(item) = rx.recv().await {
        out.push(item);
    }
    out
}

/// Build a `TestResult` for a setup-time failure (store/linker/instance/etc.).
fn fail_result(job: &TestJob, error: String, duration: Duration, fuel: Option<u64>) -> TestResult {
    TestResult {
        file_path: job.path.clone(),
        test_name: job.test_name.clone(),
        display_name: job.display_name.clone(),
        outcome: TestOutcome::Fail,
        error: Some(error),
        duration,
        fuel,
        fuel_regions: Vec::new(),
        stdout: String::new(),
        stderr: String::new(),
    }
}

/// Run a single test in its own Store, on the host its module was loaded on.
async fn run_single_test(job: &TestJob, cpu_budget: Arc<Semaphore>) -> TestResult {
    let module = job.module.as_ref();
    let (start, ran) = match &module.host {
        ModuleHost::Wado(wado) => {
            // CPU permit (shared with compile + load) so that CPU-bound tests
            // don't compete with simultaneously streaming compile / load
            // work. Held for the full test body, async waits included: the
            // few I/O-dominated tests pay a small fairness cost, but most
            // fixtures are CPU-bound and would otherwise trip the 5 s default
            // timeout under contention on 2 vCPU CI runners. The test's
            // `EvalSession` holds it, since the test gives it back while it
            // waits inside `eval`.
            let cpu_permit = cpu_budget
                .acquire_owned()
                .await
                .expect("cpu semaphore closed");
            let start = Instant::now();
            (start, run_in_wado(job, wado, cpu_permit, start).await)
        }
        ModuleHost::Runner(remote) => {
            let start = Instant::now();
            (start, remote.run(&job.test_name, job.timeout).await)
        }
    };
    let ran = match ran {
        Ok(ran) => ran,
        Err(e) => return fail_result(job, e, start.elapsed(), None),
    };

    let (outcome, error) = match ran.ended {
        Ended::NotInstantiated(e) => {
            return fail_result(
                job,
                format!("failed to instantiate: {e}"),
                ran.duration,
                ran.fuel,
            );
        }
        Ended::NoFunction(e) => (
            TestOutcome::Fail,
            Some(format!("failed to get test function: {e}")),
        ),
        Ended::Returned(Ok(())) => {
            if let Some(mark) = job.todo {
                (
                    TestOutcome::TodoResolved,
                    Some(mark.resolved_advice().to_string()),
                )
            } else if job.expect_trap {
                (
                    TestOutcome::Fail,
                    Some("expected trap but test returned Ok(())".to_string()),
                )
            } else {
                (TestOutcome::Pass, None)
            }
        }
        Ended::Returned(Err(())) => (TestOutcome::Fail, Some("test returned error".to_string())),
        Ended::TimedOut => (
            TestOutcome::Fail,
            Some(format!(
                "test timed out after {}s (use #[timeout(seconds = N)] to increase)",
                job.timeout.as_secs()
            )),
        ),
        Ended::Trapped(e) => {
            if job.todo.is_some() {
                (TestOutcome::TodoPending, None)
            } else if job.expect_trap {
                (TestOutcome::Pass, None)
            } else {
                (TestOutcome::Fail, Some(e))
            }
        }
    };

    if let (Some((run, registration)), Some(coverage)) = (&module.coverage, &ran.coverage) {
        let test = format!("{}::{}", job.path, job.display_name);
        run.record(registration, coverage, &test);
    }

    TestResult {
        file_path: job.path.clone(),
        test_name: job.test_name.clone(),
        display_name: job.display_name.clone(),
        outcome,
        error,
        duration: ran.duration,
        fuel: ran.fuel,
        fuel_regions: ran.fuel_regions,
        stdout: String::from_utf8_lossy(&ran.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&ran.stderr).into_owned(),
    }
}

/// Run `job` on `wado`'s own engine, its clock started at `start`: how it went,
/// or why its store could not be set up.
async fn run_in_wado(
    job: &TestJob,
    wado: &WadoModule,
    cpu_permit: OwnedSemaphorePermit,
    start: Instant,
) -> Result<RanTest, String> {
    let path = &job.path;
    let clock = Arc::new(TestClock::new(start.into()));
    let (store, stdout, stderr) = runtime::create_test_store(
        &wado.engine,
        &wado.dirs,
        path,
        EvalSession::new(
            Arc::clone(&job.eval_host),
            path,
            cpu_permit,
            Arc::clone(&clock),
        ),
        wado.process.clone(),
        wado.net.clone(),
        wado.max_memory,
    )
    .map_err(|e| format!("failed to set up store: {e:#}"))?;
    // `parse_args` says on `--profile` that sampling takes the timeout's place.
    let deadline = match wado.profiler.clone() {
        Some((slot, interval)) => Deadline::Sampled(slot, interval),
        None => Deadline::Timeout(job.timeout),
    };
    let ran = run_test(
        store,
        &wado.linker,
        &wado.component,
        wado.workers.clone(),
        &job.test_name,
        deadline,
        clock,
    )
    .await;
    Ok(RanTest::new(ran, start, &stdout, &stderr))
}

/// Format a duration in human-readable form with appropriate units.
pub(crate) fn format_duration(d: Duration) -> String {
    let secs = d.as_secs_f64();
    if secs >= 1.0 {
        format!("{secs:.2}s")
    } else {
        let ms = secs * 1000.0;
        format!("{ms:.0}ms")
    }
}

/// Per-package totals tracked while running one package's tests; merged
/// across all packages by [`run`] to produce the aggregate summary.
///
/// The three pipeline stages each contribute their own ok/failed pair so
/// the summary line can show, e.g., a load-stage regression independent
/// from a wado-side compile error.
#[derive(Default)]
pub(crate) struct PackageTotals {
    pub(crate) compile_ok: usize,
    pub(crate) compile_failed: usize,
    pub(crate) load_ok: usize,
    pub(crate) load_failed: usize,
    pub(crate) skip_files: usize,
    /// Files with no `test` block left to the compile of a file importing them.
    pub(crate) imported_files: usize,
    /// Files neither compiled nor run because they passed before and nothing
    /// they read has changed. Their tests count as they did then.
    pub(crate) cached_files: usize,
    pub(crate) test_passed: u32,
    pub(crate) test_failed: u32,
    pub(crate) todo_pending: u32,
    pub(crate) todo_resolved: u32,
    pub(crate) timings: StageTimings,
}

impl PackageTotals {
    fn merge(&mut self, other: &PackageTotals) {
        self.compile_ok += other.compile_ok;
        self.compile_failed += other.compile_failed;
        self.load_ok += other.load_ok;
        self.load_failed += other.load_failed;
        self.skip_files += other.skip_files;
        self.imported_files += other.imported_files;
        self.cached_files += other.cached_files;
        self.test_passed += other.test_passed;
        self.test_failed += other.test_failed;
        self.todo_pending += other.todo_pending;
        self.todo_resolved += other.todo_resolved;
        self.timings.merge(other.timings);
    }

    /// Whether the run fails: a file did not compile or load, a test failed,
    /// or a `#[TODO]` test passed.
    pub(crate) fn failed(&self) -> bool {
        self.compile_failed > 0
            || self.load_failed > 0
            || self.test_failed > 0
            || self.todo_resolved > 0
    }
}

/// Build the per-stage tally lines (`compile:` / `load:` / `test:` /
/// optionally `skip:`/`todo:`/wall time), each including its `[cpu: …]`
/// work-time tag. Shared by every reporter so the numbers — including
/// the compile/load/execute timing — never drift between `verbose`,
/// `heartbeat`, and `tap` (which renders each line as a `#` comment).
/// The `load:` line is suppressed when the stage didn't run (e.g.
/// `--no-run`) so the no-run output stays as concise as before.
pub(crate) fn format_three_axis_lines(
    totals: &PackageTotals,
    duration: Option<&str>,
) -> Vec<String> {
    let compile_dur = format_stage_duration(totals.timings.compile);
    let load_dur = format_stage_duration(totals.timings.load);
    let execute_dur = format_stage_duration(totals.timings.execute);
    let mut lines = vec![format!(
        "compile: {} ok, {} failed{compile_dur}",
        totals.compile_ok, totals.compile_failed
    )];
    let load_total = totals.load_ok + totals.load_failed;
    if load_total > 0 {
        lines.push(format!(
            "load:    {} ok, {} failed{load_dur}",
            totals.load_ok, totals.load_failed
        ));
    }
    if totals.skip_files > 0 {
        lines.push(format!(
            "skip:    {} files (no test blocks)",
            totals.skip_files
        ));
    }
    if totals.imported_files > 0 {
        lines.push(format!(
            "imported: {} files (no test blocks; compiled with a file that imports them)",
            totals.imported_files
        ));
    }
    if totals.cached_files > 0 {
        lines.push(format!(
            "cached:  {} files (passed before and nothing they read changed; --no-cache reruns them)",
            totals.cached_files
        ));
    }
    lines.push(format!(
        "test:    {} passed, {} failed{execute_dur}",
        totals.test_passed, totals.test_failed
    ));
    let todo_total = totals.todo_pending + totals.todo_resolved;
    if todo_total > 0 {
        let mut todo_line = format!("todo:    {} pending", totals.todo_pending);
        if totals.todo_resolved > 0 {
            todo_line.push_str(&format!(", {} unexpectedly passed", totals.todo_resolved));
        }
        lines.push(todo_line);
    }
    if let Some(d) = duration {
        lines.extend(resource_summary_lines(d));
    }
    lines
}

pub(crate) fn resource_summary_lines(wall: &str) -> Vec<String> {
    let mut lines = vec![format!("wall:    {wall}")];
    lines.extend(summary_line());
    lines
}

pub(crate) fn print_three_axis(totals: &PackageTotals, duration: Option<&str>) {
    for line in format_three_axis_lines(totals, duration) {
        println!("{line}");
    }
}

/// Render a stage's cumulative-work-time tag for the summary line —
/// `Σ worker_duration` for the stage, NOT a wall-clock span. Returns
/// an empty string when the stage did no work (so the line stays
/// clean for e.g. `--no-run`, where load and execute report zero).
fn format_stage_duration(d: Duration) -> String {
    if d.is_zero() {
        String::new()
    } else {
        format!("  [cpu: {}]", format_duration(d))
    }
}

/// One entry in the post-summary "TODO tests" section.
pub(crate) struct TodoEntry {
    pub(crate) file_path: String,
    pub(crate) display_name: String,
    pub(crate) resolved: bool,
}

/// One entry in the post-summary "failures:" section.
pub(crate) struct FailEntry {
    pub(crate) file_path: String,
    pub(crate) display_name: String,
    pub(crate) error: Option<String>,
    pub(crate) stdout: String,
    pub(crate) stderr: String,
}

/// Tally + per-entry detail produced by [`display_test_results`].
#[derive(Default)]
pub(crate) struct RunReport {
    pub(crate) test_passed: u32,
    pub(crate) test_failed: u32,
    pub(crate) todo_pending: u32,
    pub(crate) todo_resolved: u32,
    pub(crate) todo_entries: Vec<TodoEntry>,
    pub(crate) fail_entries: Vec<FailEntry>,
}

/// Render a test's captured stdout/stderr (see `runtime::create_test_store`)
/// as `stdout:`/`stderr:` labelled blocks, every line prefixed by `indent`.
/// Empty for a stream that captured nothing; `None` if both are empty.
pub(crate) fn format_captured_output(stdout: &str, stderr: &str, indent: &str) -> Option<String> {
    if stdout.is_empty() && stderr.is_empty() {
        return None;
    }
    let mut out = String::new();
    if !stdout.is_empty() {
        out.push_str(&format!("{indent}stdout:\n"));
        for line in stdout.lines() {
            out.push_str(&format!("{indent}  {line}\n"));
        }
    }
    if !stderr.is_empty() {
        out.push_str(&format!("{indent}stderr:\n"));
        for line in stderr.lines() {
            out.push_str(&format!("{indent}  {line}\n"));
        }
    }
    out.pop(); // drop the trailing newline; callers print with println!
    Some(out)
}

/// Print a test's captured stdout/stderr — see [`format_captured_output`].
pub(crate) fn print_captured_output(stdout: &str, stderr: &str, indent: &str) {
    if let Some(block) = format_captured_output(stdout, stderr, indent) {
        println!("{block}");
    }
}

/// Print per-file/per-test results in source order while accumulating
/// totals and the entries needed for the post-run summary sections.
pub(crate) fn display_test_results(
    pkg_paths: &[String],
    results_by_file: &IndexMap<&str, Vec<&TestResult>>,
    todo_error_by_path: &IndexMap<&str, &TodoCompileError>,
) -> RunReport {
    let mut report = RunReport::default();
    for path in pkg_paths {
        if todo_error_by_path.contains_key(path.as_str()) {
            println!("  \x1b[33m·\x1b[0m #![TODO] module — compile error (expected)  ({path})");
            report.todo_pending += 1;
            report.todo_entries.push(TodoEntry {
                file_path: path.clone(),
                display_name: "#![TODO] module".to_string(),
                resolved: false,
            });
            continue;
        }
        let Some(file_results) = results_by_file.get(path.as_str()) else {
            continue;
        };
        println!("Running tests in {path}...");

        let mut sorted_results: Vec<_> = file_results.clone();
        sorted_results.sort_by(|a, b| a.test_name.cmp(&b.test_name));
        for result in sorted_results {
            let cost = result.cost();
            match result.outcome {
                TestOutcome::Pass => {
                    println!("  ok   {} ({cost})", result.display_name);
                    print_captured_output(&result.stdout, &result.stderr, "    ");
                    report.test_passed += 1;
                }
                TestOutcome::Fail => {
                    println!("  \x1b[31mFAILED\x1b[0m {} ({cost})", result.display_name);
                    report.fail_entries.push(FailEntry {
                        file_path: result.file_path.clone(),
                        display_name: result.display_name.clone(),
                        error: result.error.clone(),
                        stdout: result.stdout.clone(),
                        stderr: result.stderr.clone(),
                    });
                    report.test_failed += 1;
                }
                TestOutcome::TodoPending => {
                    println!(
                        "  \x1b[33m·\x1b[0m {} \x1b[33m# TODO\x1b[0m ({cost})",
                        result.display_name
                    );
                    print_captured_output(&result.stdout, &result.stderr, "    ");
                    report.todo_pending += 1;
                    report.todo_entries.push(TodoEntry {
                        file_path: result.file_path.clone(),
                        display_name: result.display_name.clone(),
                        resolved: false,
                    });
                }
                TestOutcome::TodoResolved => {
                    println!(
                        "  \x1b[36m✓\x1b[0m {} \x1b[36m# TODO unexpectedly passed\x1b[0m ({cost})",
                        result.display_name
                    );
                    if let Some(ref error) = result.error {
                        println!("    {error}");
                    }
                    print_captured_output(&result.stdout, &result.stderr, "    ");
                    report.todo_resolved += 1;
                    report.todo_entries.push(TodoEntry {
                        file_path: result.file_path.clone(),
                        display_name: result.display_name.clone(),
                        resolved: true,
                    });
                }
            }
        }
    }
    report
}

pub(crate) fn print_failure_section(fail_entries: &[FailEntry]) {
    if fail_entries.is_empty() {
        return;
    }
    println!();
    println!("failures:");
    println!();
    for entry in fail_entries {
        if let Some(ref error) = entry.error {
            println!("---- {} ({}) ----", entry.display_name, entry.file_path);
            println!("{error}");
            print_captured_output(&entry.stdout, &entry.stderr, "");
            println!();
        }
    }
    println!("failures:");
    for entry in fail_entries {
        println!("    {} ({})", entry.display_name, entry.file_path);
    }
}

pub(crate) fn print_todo_section(todo_entries: &[TodoEntry], todo_resolved: u32) {
    if todo_entries.is_empty() {
        return;
    }
    println!();
    let todo_total = todo_entries.len();
    println!("TODO tests ({todo_total}):");
    for entry in todo_entries {
        if entry.resolved {
            println!(
                "  \x1b[36m✓ unexpectedly passed\x1b[0m  {} — {}",
                entry.file_path, entry.display_name
            );
        } else {
            println!(
                "  \x1b[33m· pending\x1b[0m              {} — {}",
                entry.file_path, entry.display_name
            );
        }
    }
    if todo_resolved > 0 {
        println!();
        println!(
            "\x1b[36m{todo_resolved} TODO test(s) passed although expected to fail — \
             see each one above\x1b[0m"
        );
    }
}

pub(crate) fn print_compile_failures_section(failures: &[CompileFailure]) {
    let entries: Vec<(&str, Option<&str>)> = failures
        .iter()
        .map(|f| (f.path.as_str(), f.message.as_deref()))
        .collect();
    for line in failure_recap_lines("compile failures:", &entries) {
        println!("{line}");
    }
}

pub(crate) fn failure_recap_lines(header: &str, entries: &[(&str, Option<&str>)]) -> Vec<String> {
    if entries.is_empty() {
        return Vec::new();
    }
    let mut lines = vec![String::new(), header.to_owned()];
    for (path, message) in entries {
        lines.push(format!("    {path}"));
        if let Some(message) = message {
            lines.extend(message.lines().map(|l| format!("        {l}")));
        }
    }
    lines
}

pub(crate) fn print_load_failures_section(failures: &[LoadFailure]) {
    let entries: Vec<(&str, Option<&str>)> =
        failures.iter().map(|f| (f.path.as_str(), None)).collect();
    for line in failure_recap_lines("load failures:", &entries) {
        println!("{line}");
    }
}

/// Tally test outcomes into the four counts `PackageTotals` needs. Pure
/// and format-independent: every reporter displays a run differently, but
/// they all must agree on what counts as a pass/fail for the exit code.
fn tally_test_results(results: &[TestResult]) -> (u32, u32, u32, u32) {
    let (mut passed, mut failed, mut todo_pending, mut todo_resolved) = (0u32, 0u32, 0u32, 0u32);
    for r in results {
        match r.outcome {
            TestOutcome::Pass => passed += 1,
            TestOutcome::Fail => failed += 1,
            TestOutcome::TodoPending => todo_pending += 1,
            TestOutcome::TodoResolved => todo_resolved += 1,
        }
    }
    (passed, failed, todo_pending, todo_resolved)
}

/// Runs one package's files, and answers its totals and, under
/// `--report-fuel`, its test results.
async fn run_one_package(
    pkg_run: &PackageRun,
    bundles: Vec<Bundle>,
    flags: Arc<CompileFlags>,
    budget: Arc<PipelineBudget>,
    compile_jobs: usize,
    load_jobs: usize,
    execute_jobs: usize,
    grants: Arc<SettledGrants>,
    eval_host: Arc<EvalHost>,
    show_banner: bool,
    epoch_ticker: Option<Arc<EpochTicker>>,
    runner: Option<Arc<Runner>>,
    profile: ProfileMode,
    runtime_knobs: RuntimeKnobs,
    profiler_slot: Option<GuestProfilerSlot>,
    reporter: Arc<dyn TestReporter>,
    run_cache: Arc<RunCache>,
    coverage_run: Option<Arc<CoverageRun>>,
    test_cache: Option<&TestCache>,
    imported: &[String],
    cached: &[(String, Tally)],
) -> (PackageTotals, Option<Vec<TestResult>>) {
    let no_run = epoch_ticker.is_none();
    let report_fuel = runtime_knobs.report_fuel;
    for path in imported {
        reporter.on_imported(path);
    }
    let mut cached_tests = Tally::default();
    for (path, tally) in cached {
        reporter.on_cached(path, *tally);
        cached_tests.passed += tally.passed;
        cached_tests.todo_pending += tally.todo_pending;
    }

    let outcome = run_pipeline(
        bundles,
        flags,
        budget,
        compile_jobs,
        load_jobs,
        execute_jobs,
        grants,
        eval_host,
        epoch_ticker,
        runner,
        profile,
        runtime_knobs,
        profiler_slot,
        reporter.clone(),
        run_cache,
        coverage_run,
    )
    .await;

    let PipelineOutcome {
        compiled_count,
        load,
        test_results,
        todo_compile_errors,
        compile_failures,
        load_failures,
        timings,
    } = outcome;

    let load_ok = load.files.len();
    let skip_files = load.skipped();
    if let Some(cache) = test_cache {
        store_passes(cache, load.files, &test_results);
        for failure in &compile_failures {
            cache.store(&failure.path, Err(Uncached::CompileFailed));
        }
        for failure in &load_failures {
            cache.store(&failure.path, Err(Uncached::LoadFailed));
        }
        for todo in &todo_compile_errors {
            cache.store(&todo.path, Err(Uncached::TodoModule));
        }
    }

    // Compile_ok is additive in both modes: every file that produced a
    // `CompileOutcome::Compiled` (= `compiled_count`) or a
    // `TodoCompileError` (= TODO module whose expected compile-error
    // fired) is compile-passed. Files that compiled but later failed
    // the load stage still count here as compile-passed; they appear
    // separately on the `load` axis. The same formula holds under
    // `--no-run` because `compiled_count` is tracked in stage 1
    // directly, independent of whether stages 2/3 run.
    let compile_ok = compiled_count + todo_compile_errors.len();
    let compile_failed = compile_failures.len();
    let load_failed = load_failures.len();
    let todo_compile_pending = u32::try_from(todo_compile_errors.len()).unwrap_or(u32::MAX);

    // `--no-run`: stages 2 and 3 were short-circuited, so there are no
    // test results — only the TODO-module compile-error axis is
    // observable here.
    let totals = if no_run {
        PackageTotals {
            compile_ok,
            compile_failed,
            imported_files: imported.len(),
            todo_pending: todo_compile_pending,
            timings,
            ..PackageTotals::default()
        }
    } else {
        let (test_passed, test_failed, todo_pending, todo_resolved) =
            tally_test_results(&test_results);
        PackageTotals {
            compile_ok,
            compile_failed,
            load_ok,
            load_failed,
            skip_files,
            imported_files: imported.len(),
            cached_files: cached.len(),
            test_passed: test_passed + cached_tests.passed,
            test_failed,
            todo_pending: todo_pending + cached_tests.todo_pending + todo_compile_pending,
            todo_resolved,
            timings,
        }
    };

    reporter.on_package_done(PackageDoneArgs {
        pkg_run,
        show_banner,
        totals: &totals,
        test_results: &test_results,
        todo_compile_errors: &todo_compile_errors,
        compile_failures: &compile_failures,
        load_failures: &load_failures,
        no_run,
    });

    (totals, report_fuel.then_some(test_results))
}

/// Cache each of `files` that can be cached and whose every test passed, or
/// trapped as a pending TODO, so a later run with nothing changed skips it.
fn store_passes(cache: &TestCache, files: Vec<LoadedFile>, results: &[TestResult]) {
    let mut outcomes: IndexMap<&str, Vec<TestOutcome>> = IndexMap::default();
    for result in results {
        outcomes
            .entry(result.file_path.as_str())
            .or_default()
            .push(result.outcome);
    }
    for file in files {
        let path = &file.path;
        let file_outcomes = outcomes.get(path.as_str()).map_or(&[][..], Vec::as_slice);
        assert_eq!(
            file_outcomes.len(),
            file.tests,
            "every test of {path} reported"
        );
        let passed = file.cache_reads.and_then(|reads| {
            let mut tally = Tally::default();
            for outcome in file_outcomes {
                match outcome {
                    TestOutcome::Pass => tally.passed += 1,
                    TestOutcome::TodoPending => tally.todo_pending += 1,
                    TestOutcome::Fail | TestOutcome::TodoResolved => {
                        return Err(Uncached::Failed);
                    }
                }
            }
            Ok((reads, tally))
        });
        cache.store(path, passed);
    }
}

/// How many workers are worth prewarming for `compiles` of compile work.
///
/// A worker builds its snapshot on the first compile it takes, so warming more
/// workers than there are compiles leaves snapshots nothing will ever use, each
/// costing a build and the memory to hold it.
fn prewarm_workers(compile_jobs: usize, compiles: usize) -> usize {
    compile_jobs.min(compiles).max(1)
}

/// Report the source files that changed while the run was in progress, and
/// whether any did. A run that read two versions of a file describes neither
/// tree; green is the dangerous outcome, since the pinned generator would
/// otherwise let a mid-run edit pass silently against the pre-edit build.
fn report_changed_inputs(changed: &[PathBuf], reporter: &dyn TestReporter) -> bool {
    if changed.is_empty() {
        return false;
    }
    reporter.on_bail_out("source files changed while the run was in progress");
    eprintln!(
        "\nerror: {} source file(s) changed while the run was in progress, so these results \
         describe neither the old tree nor the new one:",
        changed.len()
    );
    for path in changed {
        eprintln!("    {}", path.display());
    }
    eprintln!("re-run once the edits have settled.");
    true
}

/// Write the guest profile the run sampled into. A run asked for a profile and
/// unable to produce one has failed, so this is an exit code, not a warning.
fn write_profile(
    profile: &ProfileMode,
    profiler_slot: Option<&GuestProfilerSlot>,
) -> Result<(), CliExit> {
    let ProfileMode::Guest(guest) = profile else {
        return Ok(());
    };
    let Some(profiler) = profiler_slot.and_then(|s| lock(s).take()) else {
        return Err(CliExit::error(
            "--profile sampled nothing: the file under test never loaded",
        ));
    };
    let path = guest.path.display();
    let write = |e: &dyn std::fmt::Display| CliExit::error(format!("failed to write {path}: {e}"));
    let file = std::fs::File::create(&guest.path).map_err(|e| write(&e))?;
    write_guest_profile(profiler, file).map_err(|e| write(&e))?;
    eprintln!("Profile written to {path}");
    eprintln!("View at https://profiler.firefox.com/");
    Ok(())
}

/// Each of `runs`' Markdown files, held to the rules `markdown_examples`
/// states against every file the runs compile. Markdown in no package has no
/// package to stay inside, so it is not read.
fn audit_markdown(runs: &[PackageRun], run_cache: &RunCache) -> Vec<markdown_examples::Audit> {
    let compiled: IndexSet<PathBuf> = runs
        .iter()
        .flat_map(|run| &run.paths)
        .map(|p| absolute(Path::new(p)))
        .collect();
    runs.iter()
        .flat_map(|run| &run.markdown)
        .filter_map(|doc| {
            let path = Path::new(doc);
            let dir = path.parent().expect("a file has a directory");
            let package = package_root(&absolute(dir), &Disk)?;
            Some(markdown_examples::Audit {
                path: doc.clone(),
                findings: markdown_examples::audit(path, &package, &compiled, run_cache),
            })
        })
        .collect()
}

pub async fn run(opts: TestOptions) -> Result<(), CliExit> {
    let overall_start = Instant::now();
    let multi_pkg = opts.package_runs.len() > 1;
    let format = opts.format;
    let flags = Arc::new(opts.compile_flags());
    let bundles_files = opts.bundles_files();
    let caches_results = opts.caches_results();
    if opts.explain_cache && !caches_results {
        eprintln!("test cache: off: this run neither reads nor records results");
    }
    let test_cache =
        caches_results.then(|| TestCache::new(&flags, opts.runtime.clone(), opts.explain_cache));
    let jobs = opts.jobs;
    let no_run = opts.no_run;
    let profile = opts.profile;
    let runtime_knobs = opts.runtime;
    let mut package_runs = opts.package_runs;
    let files = package_runs.iter().flat_map(|run| &run.paths);
    let grants = Arc::new(opts.grants.settle(files).map_err(CliExit::error)?);
    let coverage_run = opts
        .measurement
        .map(CoverageRun::new)
        .transpose()?
        .map(Arc::new);

    // `jobs` (= `--parallel N`, default `cpus`) is the **true** cap
    // on peak in-flight CPU work, enforced by the run's shared `cpu`
    // semaphore: every per-fixture worker — compile, load, execute —
    // of every package, and every `eval` compile, acquires one CPU permit
    // before doing its work. Per-stage `*_jobs` caps below only
    // shape queueing depth and how upstream backpressure is
    // distributed; they cannot exceed `jobs` in actual concurrency.
    //
    // Load gets `jobs / 2` per-stage cap because wasmtime's
    // Cranelift JIT is itself multi-threaded — doubling external
    // load workers on top of internal Cranelift threading thrashes
    // more than it helps. The shared cpu semaphore enforces the
    // cross-stage total either way.
    let compile_jobs = jobs;
    let load_jobs = (jobs / 2).max(1);
    let execute_jobs = jobs;
    let budget = Arc::new(PipelineBudget::new(
        Arc::new(Semaphore::new(jobs)),
        memory_gate(opts.host.freed_memory),
        compile_jobs,
        execute_jobs,
    ));

    // One view of the source tree for the whole run, across packages.
    let run_cache = Arc::new(RunCache::new());
    // Before any file is taken out of the paths: an imported one and a cache
    // hit are compiled too.
    let markdown = audit_markdown(&package_runs, &run_cache);

    let mut sources = Sources::new(Arc::clone(&run_cache));
    // Before the hits go: a cached file answers for what it imports too, since
    // an edit to that would have made it miss.
    let imported: Vec<Vec<String>> = package_runs
        .iter_mut()
        .map(|run| take_imported(&mut run.paths, &run.named, &mut sources))
        .collect();
    let imported_files: usize = imported.iter().map(Vec::len).sum();

    // Settled before anything is sized by the work, which the hits are not.
    let cached: Vec<Vec<(String, Tally)>> = package_runs
        .iter_mut()
        .map(|run| match &test_cache {
            Some(cache) => cache.take_hits(&mut run.paths),
            None => Vec::new(),
        })
        .collect();

    let bundles: Vec<Vec<Bundle>> = package_runs
        .iter()
        .map(|run| {
            if bundles_files {
                bundle(&run.paths, jobs, &mut sources)
            } else {
                run.paths.iter().cloned().map(Bundle::alone).collect()
            }
        })
        .collect();
    let compiles: usize = bundles.iter().map(Vec::len).sum();

    let total_files: usize = package_runs.iter().map(|r| r.paths.len()).sum();
    let cached_files: usize = cached.iter().map(Vec::len).sum();

    // The thread-local stdlib snapshots, built at once rather than by each
    // thread's first compile.
    let coverage = flags.coverage;
    budget
        .threads
        .run_on_each(prewarm_workers(compile_jobs, compiles), move || {
            wado_compiler::prewarm_stdlib_snapshot(coverage);
        })
        .await;

    let reporter: Arc<dyn TestReporter> = match format {
        TestFormat::Verbose => Arc::new(VerboseReporter::new(overall_start)),
        TestFormat::Heartbeat => Arc::new(HeartbeatReporter::new(overall_start, total_files)),
        // TAP plans a line for every file, an imported one, a cached one and a
        // Markdown one included.
        TestFormat::Tap => Arc::new(TapReporter::new(
            overall_start,
            total_files + imported_files + cached_files + markdown.len(),
        )),
    };

    let eval_host = Arc::new(EvalHost::new(&flags.knobs, Arc::clone(&budget.cpu), jobs));
    // `parse_args` admits one file under `--profile`, so this one slot holds
    // the run's only profiler and the write below happens once.
    let profiler_slot = matches!(profile, ProfileMode::Guest(_))
        .then(|| Arc::new(Mutex::new(None)) as GuestProfilerSlot);
    // One ticker for every package, since they run at once; `--no-run` loads
    // no engine to tick.
    let tick = match &profile {
        ProfileMode::Guest(guest) => guest.interval,
        _ => EPOCH_INTERVAL,
    };
    let epoch_ticker = (!no_run).then(|| Arc::new(EpochTicker::start(tick)));
    let runner = match &opts.on {
        Some(command) => Some(Arc::new(
            Runner::start(
                command,
                flags.knobs.opt_level,
                args::host_log_level(flags.knobs.log_level),
                &runtime_knobs,
                Arc::clone(&eval_host),
            )
            .await?,
        )),
        None => None,
    };
    // One package alone leaves cores idle while its last files finish.
    let left_out = imported.iter().zip(&cached);
    let packages = package_runs.iter().zip(bundles).zip(left_out).map(
        |((pkg_run, bundles), (imported, cached))| {
            run_one_package(
                pkg_run,
                bundles,
                Arc::clone(&flags),
                Arc::clone(&budget),
                compile_jobs,
                load_jobs,
                execute_jobs,
                Arc::clone(&grants),
                Arc::clone(&eval_host),
                multi_pkg,
                epoch_ticker.clone(),
                runner.clone(),
                profile.clone(),
                runtime_knobs.clone(),
                profiler_slot.clone(),
                reporter.clone(),
                Arc::clone(&run_cache),
                coverage_run.clone(),
                test_cache.as_ref(),
                imported,
                cached,
            )
        },
    );
    let mut grand = PackageTotals::default();
    let mut metered = runtime_knobs.report_fuel.then(Vec::new);
    for (totals, results) in futures::future::join_all(packages).await {
        grand.merge(&totals);
        if let (Some(metered), Some(results)) = (metered.as_mut(), results) {
            metered.extend(results);
        }
    }
    drop(epoch_ticker); // Stops the tick thread.

    reporter.on_run_done(&grand, multi_pkg, overall_start.elapsed());

    // What the run measured describes neither tree once an input changed, so
    // none of it is written.
    let changed = run_cache.inputs().changed();
    let reported = if changed.is_empty() {
        write_profile(&profile, profiler_slot.as_ref())
            .and_then(|()| {
                coverage_run.map_or(Ok(()), |run| {
                    Arc::into_inner(run)
                        .expect("every stage holding the coverage run has finished")
                        .finish(reporter.as_ref(), &grand)
                })
            })
            .and_then(|()| {
                metered.map_or(Ok(()), |results| {
                    let root = std::env::current_dir().map_err(|e| {
                        CliExit::error(format!("cannot read the current directory: {e}"))
                    })?;
                    fuel_report::write_report(&root, &results)
                })
            })
    } else {
        Ok(())
    };
    reporter.on_recap();
    reporter.on_markdown(&markdown);
    reported?;

    if report_changed_inputs(&changed, reporter.as_ref()) {
        return Err(CliExit::silent_failure(1));
    }
    if grand.failed() || markdown.iter().any(|a| !a.findings.is_empty()) {
        return Err(CliExit::silent_failure(1));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::discover::fixture::{one, touch, write_manifest};

    fn parse(name: &str) -> TestExportName {
        parse_test_export(name).unwrap_or_else(|| panic!("expected `test-` prefix in {name:?}"))
    }

    #[test]
    fn memory_bounds_the_workers_below_two() {
        assert_eq!(jobs_within(8, 1), 1);
        assert_eq!(jobs_within(8, 0), 1);
        assert_eq!(jobs_within(1, usize::MAX), 2);
        assert_eq!(jobs_within(8, 3), 3);
        assert_eq!(jobs_in(12 << 30, 500, MEMORY_PER_JOB), 4);
        assert_eq!(jobs_in(12 << 30, 1, MEMORY_PER_JOB), 5);
        assert_eq!(jobs_in(1 << 30, 500, MEMORY_PER_JOB), 0);
    }

    #[test]
    fn memory_is_kept_only_where_the_compiles_at_once_fit() {
        let freed = |gib: u64, files, jobs| default_freed_memory(Some(gib << 30), files, jobs);
        assert_eq!(freed(12, 1, 8), FreedMemory::Retain);
        assert_eq!(freed(12, 500, 1), FreedMemory::Retain);
        assert_eq!(freed(12, 2, 4), FreedMemory::ReturnAtOnce);
        assert_eq!(freed(4, 1, 1), FreedMemory::ReturnAtOnce);
        assert_eq!(default_freed_memory(None, 500, 64), FreedMemory::Retain);
    }

    #[test]
    fn prewarming_stops_at_the_files_there_are() {
        assert_eq!(prewarm_workers(16, 1), 1);
        assert_eq!(prewarm_workers(16, 4), 4);
        assert_eq!(prewarm_workers(16, 4000), 16);
        // A run with nothing to compile still warms the thread that finds out.
        assert_eq!(prewarm_workers(16, 0), 1);
    }

    #[test]
    fn parses_kind() {
        assert_eq!(parse("test-0-simple").kind, TestKind::Normal);
        assert_eq!(parse("test-trap-0-panics").kind, TestKind::ExpectTrap);
        assert_eq!(parse("test-todo-1").kind, TestKind::Todo);
    }

    #[test]
    fn parses_timeout() {
        let seconds = |n| Some(Duration::from_secs(n));
        assert_eq!(parse("test-tm20s-0-slow").timeout, seconds(20));
        assert_eq!(parse("test-trap-tm5s-0-panics").timeout, seconds(5));
        assert_eq!(parse("test-todo-tm30s-1").timeout, seconds(30));
        assert_eq!(parse("test-0-simple").timeout, None);
        assert_eq!(parse("test-trap-0-panics").timeout, None);
        assert_eq!(parse("test-todo-2").timeout, None);
    }

    #[test]
    fn parses_display_name() {
        assert_eq!(parse("test-0-simple").display, "simple");
        assert_eq!(parse("test-trap-0-panics").display, "panics");
        assert_eq!(parse("test-todo-0-not-yet").display, "not_yet");
        assert_eq!(parse("test-tm20s-0-slow").display, "slow");
        assert_eq!(parse("test-trap-tm5s-0-panics").display, "panics");
        assert_eq!(parse("test-1").display, "<test 1>");
        assert_eq!(parse("test-trap-3").display, "<test 3>");
        assert_eq!(parse("test-todo-tm30s-1").display, "<test 1>");
    }

    #[test]
    fn rejects_non_test_exports() {
        assert!(parse_test_export("foo").is_none());
        assert!(parse_test_export("testfoo").is_none());
    }

    #[test]
    fn malformed_timeout_segment_is_kept_as_name() {
        // `tm` not followed by digits-then-`s-` should fall through into the
        // index/name branch instead of being silently swallowed as a timeout.
        let parsed = parse("test-tmfoo-0-x");
        assert_eq!(parsed.timeout, None);
        assert_eq!(parsed.display, "0_x");
    }

    #[test]
    fn trailing_dash_falls_back_to_index_form() {
        // Empty post-dash segment shouldn't render as an empty display
        // string — fall back to the bare-index form.
        assert_eq!(parse("test-0-").display, "<test 0>");
        assert_eq!(parse("test-trap-3-").display, "<test 3>");
        assert_eq!(parse("test-tm20s-0-").display, "<test 0>");
    }

    fn discovered_names(dir: &Path) -> std::collections::BTreeSet<String> {
        discover::files_in_dir(dir, &test_filters)
            .unwrap()
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect()
    }

    // A subdirectory below the package root still honours the enclosing
    // manifest's `[test]` globs, which are package-root-relative.
    #[test]
    fn subdir_invocation_honours_enclosing_manifest() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write_manifest(
            root,
            "[test]\nexclude = [\"sub/gen/**\"]\ninclude = [\"sub/**/*_test.wado\"]\n",
        );
        touch(&root.join("sub/gen/impl.wado"));
        touch(&root.join("sub/gen/impl_test.wado"));

        assert_eq!(discovered_names(&root.join("sub")), one("impl_test.wado"));
    }
}
