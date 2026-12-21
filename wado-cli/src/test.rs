use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex, Weak};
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
use wado_host::options::OptLevel;
use wado_lsp::host::discovery::{Disk, PackageFiles, absolute, absolute_existing};
use wado_manifest::DevDependencies;
use wado_path_pattern::{PathPattern, WadoPath};
use wasmtime::component::{Component, Linker};
use wasmtime::{Engine, GuestProfiler, Trap, UpdateDeadline};

use crate::args::{self, CliExit};
use crate::compile::{self, CompileFlags};
use crate::coverage_report::{
    CoverageFormats, CoverageOptions, CoverageRun, Measurement, Registration,
    parse_coverage_include, profile_file,
};
use crate::discover;
use crate::eval_host::{EvalHost, EvalSession, TestClock};
use crate::fingerprint::Input;
use crate::fuel_report;
use crate::knobs::{
    CompileKnobOpt, CompileKnobs, GraphKnobOpt, GraphKnobs, HostKnobOpt, HostKnobs, RuntimeKnobOpt,
    RuntimeKnobs, cores,
};
use crate::manifest::package_root;
use crate::markdown_examples;
use crate::rss::{memory_limit, summary_line};
use crate::run_cache::RunCache;
use crate::runtime::{self, ProfileMode, WasiState};
use crate::test_cache::{self, Tally, TestCache, Uncached};
use crate::test_report::{
    CompileEvent, HeartbeatReporter, LoadEvent, PackageDoneArgs, TapReporter, TestReporter,
    VerboseReporter,
};
use wado_host::guest::Guest;
use wado_host::process_host::ProcessGrant;
use wado_host::runner::write_guest_profile;
use wado_host::sync::{joined, lock};
use wado_host::test_host::{FuelRegion, Tested};
use wado_host::ticker::Ticker;
use wado_host::worker_host::{WorkerState, WorkersCtx};

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(5);
/// What `--coverage` and `--pgo` multiply every test's timeout by: their
/// counters slow the test itself, so a limit stated for a plain run would fail
/// a test that is not slow. `benchmark/gale_gen`'s workload runs at least 2.3x
/// as long under `--pgo` as plainly.
const MEASURED_TIMEOUT_SCALE: u32 = 4;
// Coarse epoch interval to keep thread wake-ups down. Cost: up to 1s
// overshoot, which is fine because timeouts only fire on runaway tests.
const EPOCH_INTERVAL_MS: u64 = 1000;

/// The epoch ticks `span` takes, rounded up and never zero.
fn epoch_ticks(span: Duration) -> u64 {
    let ticks = span
        .as_millis()
        .div_ceil(u128::from(EPOCH_INTERVAL_MS))
        .max(1);
    u64::try_from(ticks).expect("a timeout fits in u64 ticks")
}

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
}

/// What a test's store preopens.
pub enum TestGrants {
    /// What `--dir` and `--no-dir` spell, for every file.
    Given(Vec<(String, String)>),
    /// The root of the package a file belongs to, as `.`, so a path in a test
    /// means one place wherever `wado test` was started. A file in no package
    /// gets the directory `wado test` was started in. Each directory's root is
    /// looked up once, since most files share their directory with others.
    PackageRoot(Mutex<IndexMap<PathBuf, String>>),
}

impl TestGrants {
    fn for_file(&self, path: &str) -> Vec<(String, String)> {
        match self {
            TestGrants::Given(dirs) => dirs.clone(),
            TestGrants::PackageRoot(roots) => {
                let dir = Path::new(path).parent().unwrap_or(Path::new(""));
                let root = lock(roots)
                    .entry(dir.to_path_buf())
                    .or_insert_with(|| {
                        package_root(dir, &Disk)
                            .unwrap_or_else(|| PathBuf::from("."))
                            .display()
                            .to_string()
                    })
                    .clone();
                vec![(root, ".".to_string())]
            }
        }
    }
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
    /// no pass to record.
    fn caches_results(&self) -> bool {
        !self.no_run
            && self.measurement.is_none()
            && matches!(self.profile, ProfileMode::None)
            && !self.runtime.report_fuel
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
    /// The `*.md` files whose examples the run holds to `paths`, selected as
    /// `paths` are.
    pub markdown: Vec<String>,
}

#[derive(Clone, Copy)]
enum Opt {
    Filter,
    TestName,
    Exclude,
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
    Help,
}

impl Opt {
    const ALL: &[Self] = &[
        Self::Filter,
        Self::TestName,
        Self::Exclude,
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
            Self::Parallel => args::OptSpec {
                long: Some("parallel"),
                short: Some('p'),
                value: Some("<N>"),
                desc: "Number of parallel workers (default: num CPUs, fewer where a cgroup memory limit holds less than 2 GiB each)",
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
            .render()
    )
    .unwrap();
    buf
}

/// The package's `[test].exclude`, read from its root. `[test].include`
/// overrides it, which is how a stdlib-style package keeps `*_test.wado`
/// visible inside an excluded directory. `--exclude` is not among them: it
/// reads from the working directory, so [`select_files`] applies it.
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

/// Keep the files of `runs` that some pattern of `filters` matches, where any
/// is given, and that `excludes` does not, each read from `base`.
fn select_files(
    runs: &mut [PackageRun],
    filters: &[PathPattern],
    excludes: &discover::ExcludeSet,
    base: &WadoPath,
) -> Result<(), CliExit> {
    for run in runs {
        for list in [&mut run.paths, &mut run.markdown] {
            let mut kept = Vec::with_capacity(list.len());
            for path in list.drain(..) {
                let subpath = discover::filter_subpath(Path::new(&path), base)?;
                let wanted = filters.is_empty() || filters.iter().any(|pat| pat.matches(&subpath));
                if wanted && !excludes.matches(&subpath) {
                    kept.push(path);
                }
            }
            *list = kept;
        }
    }
    Ok(())
}

/// The `*.wado` files and the `*.md` files `paths` name, a directory expanded
/// to what it holds.
fn resolve_paths(paths: Vec<String>) -> Result<(Vec<String>, Vec<String>), CliExit> {
    // A file named twice, or named and also under a named directory, runs once.
    let mut resolved = IndexSet::default();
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
            resolved.insert(path);
        }
    }
    Ok((
        resolved.into_iter().collect(),
        markdown.into_iter().collect(),
    ))
}

/// The ceiling on `--parallel`. A worker holds a stdlib snapshot and the memory
/// under it, and the prewarm barrier needs every worker inside tokio's pool.
pub const MAX_JOBS: usize = 128;

/// A worker's share of a run's peak RSS. `mise run test-wado` peaked at
/// 12824 MiB with 4 workers, 15159 MiB with 8 and 20872 MiB with 14, so a
/// share of the whole peak covers the part that does not grow with the
/// workers too.
const MEMORY_PER_JOB: u64 = 2 << 30;

/// One worker per core, to saturate compile and execute, and no more than the
/// memory the process may hold carries: past it the kernel kills the run. Load
/// derives a lower cap internally (Cranelift JIT is multi-threaded; see `run`).
/// Two at least on a single-core machine, and one where memory holds no more.
fn default_jobs() -> usize {
    let by_memory = memory_limit().map_or(usize::MAX, |limit| {
        usize::try_from(limit / MEMORY_PER_JOB).expect("a worker count fits in a usize")
    });
    jobs_within(cores(), by_memory)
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
    let mut jobs: Option<usize> = None;
    let mut dirs = args::DirGrants::default();
    let mut no_run = false;
    let mut format = TestFormat::Heartbeat;
    let mut profile = ProfileMode::None;
    let mut coverage: Option<CoverageOptions> = None;
    let mut pgo = false;
    let mut explain_cache = false;
    let mut include: Option<CoverageScope> = None;
    let mut baseline: Option<PathBuf> = None;
    let mut runtime_knobs = RuntimeKnobs::default();
    let mut host = HostKnobs::default();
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
            host.apply(h);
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
        if !filters.is_empty() || !test_name_filters.is_empty() || !cli_excludes.is_empty() {
            return Err(CliExit::error(
                "--pgo records every workload, so it takes no --filter, --test-name or --exclude",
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
                markdown: pkg
                    .markdown
                    .iter()
                    .map(|p| discover::display_path(p))
                    .collect(),
            })
            .collect()
    } else {
        let (paths, markdown) = resolve_paths(paths)?;
        vec![PackageRun {
            label: ".".to_string(),
            paths,
            markdown,
        }]
    };

    // `--filter` and `--exclude` are path patterns, as `[test].exclude` is, and
    // are repeatable: a path is kept if any filter and no exclude matches it.
    if !filters.is_empty() || !cli_excludes.is_empty() {
        let patterns: Vec<PathPattern> = filters
            .iter()
            .map(|s| {
                PathPattern::parse(s)
                    .map_err(|e| CliExit::error(format!("invalid --filter pattern {s:?}: {e}")))
            })
            .collect::<Result<_, _>>()?;
        let excludes = discover::ExcludeSet::compile(&cli_excludes).map_err(CliExit::error)?;
        select_files(
            &mut package_runs,
            &patterns,
            &excludes,
            &discover::filter_base()?,
        )?;
    }
    package_runs.retain(|run| !run.paths.is_empty() || !run.markdown.is_empty());
    let pgo_profiles = if pgo {
        Some(pgo_profiles(&package_runs)?)
    } else {
        None
    };

    if package_runs.is_empty() {
        let message = if filters.is_empty() {
            "No .wado files found under the project root\n".to_owned()
        } else {
            format!("No .wado files match --filter {filters:?}\n")
        };
        return Err(CliExit {
            message,
            exit_code: 0,
        });
    }

    let mut jobs = jobs.unwrap_or_else(default_jobs).min(MAX_JOBS);

    if matches!(profile, ProfileMode::Guest(_)) {
        if no_run {
            return Err(CliExit::error(
                "--profile has nothing to sample under --no-run",
            ));
        }
        // One profile, so one module: samples from two components would land in
        // one output with no way to tell them apart, and parallel workers would
        // interleave their stacks.
        let files: usize = package_runs.iter().map(|r| r.paths.len()).sum();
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
        host,
        graph,
        runtime: runtime_knobs,
        grants: dirs.given().map_or_else(
            || TestGrants::PackageRoot(Mutex::default()),
            TestGrants::Given,
        ),
        no_run,
        test_name_filters,
        format,
        profile,
        measurement,
        explain_cache,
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
    path: String,
    /// `None` for a file without a `test` block, which runs nothing and so is
    /// compiled only for what it reports.
    wasm: Option<Vec<u8>>,
    is_todo_module: bool,
    /// What the compile read, where none of it is untracked.
    reads: Option<Vec<Input>>,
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
    path: String,
    engine: Arc<Engine>,
    component: Arc<Component>,
    linker: Arc<Linker<WasiState>>,
    /// What each test's workers run.
    workers: WorkersCtx,
    tests: Vec<ParsedTest>,
    is_todo_module: bool,
    /// `--profile`: the run's one sampler and its sampling period, shared with
    /// `run` so it can write the profile once every test has fed it.
    profiler: Option<(GuestProfilerSlot, Duration)>,
    /// `--coverage` or `--pgo`: the run's reports, and where this component's
    /// hits land.
    coverage: Option<(Arc<CoverageRun>, Registration)>,
    /// Whether this module's tests may spawn.
    process: ProcessGrant,
    /// `--max-memory`: how far each memory of a test may grow.
    max_memory: Option<u64>,
    _module_permit: OwnedSemaphorePermit,
}

/// The `GuestProfiler` between the stores that sample into it and the run that
/// takes it back out to write.
type GuestProfilerSlot = Arc<Mutex<Option<GuestProfiler>>>;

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
/// `modules` caps live wasmtime `Component`s independently of channel
/// buffering, bounding peak memory. The permit is held via
/// `LoadedModule::_module_permit` until execute-stage `Arc`s drop.
struct PipelineBudget {
    cpu: Arc<Semaphore>,
    modules: Arc<Semaphore>,
}

impl PipelineBudget {
    fn new(cpu: Arc<Semaphore>, compile_jobs: usize, execute_jobs: usize) -> Self {
        // A zero-permit semaphore is a stage that never runs.
        assert!(compile_jobs > 0 && execute_jobs > 0);
        Self {
            cpu,
            modules: Arc::new(Semaphore::new(compile_jobs + execute_jobs)),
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
    /// What the test's store preopens, resolved once for its module.
    grants: Arc<Vec<(String, String)>>,
    eval_host: Arc<EvalHost>,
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

/// Parser for `test-(trap-|todo-)?(tm{N}-)?{index}(-{name})?` exports.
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

/// Strip an optional `tm{N}-` segment, returning the timeout of `N` seconds
/// (if any) and the remainder. A malformed `tm…` (no trailing dash, non-numeric
/// N) is treated as part of the name rather than a timeout.
fn parse_timeout_segment(rest: &str) -> (Option<Duration>, &str) {
    let Some(after_tm) = rest.strip_prefix("tm") else {
        return (None, rest);
    };
    let Some(dash) = after_tm.find('-') else {
        return (None, rest);
    };
    let Ok(seconds) = after_tm[..dash].parse::<u64>() else {
        return (None, rest);
    };
    (Some(Duration::from_secs(seconds)), &after_tm[dash + 1..])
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

/// Per-file outcome from the **compile** stage.
enum CompileOutcome {
    Compiled(CompiledArtifact),
    TodoCompileError(TodoCompileError),
    CompileFailure(CompileFailure),
}

/// Per-file outcome from the **load** stage.
enum LoadOutcome {
    Loaded {
        module: Arc<LoadedModule>,
        /// What the compile read, where those reads decide every test's
        /// outcome, so a pass can be cached, or why they do not. The load stage's alone: the
        /// execute stage never reads it.
        cache_reads: Result<Vec<Input>, Uncached>,
    },
    /// A file without a test, compiled for what it reports and never loaded.
    Checked {
        path: String,
        cache_reads: Result<Vec<Input>, Uncached>,
    },
    LoadFailure(LoadFailure),
}

/// One discovered test export, paired with its raw export name.
struct ParsedTest {
    export_name: String,
    parsed: TestExportName,
    /// Original `test "name"` string recovered from the `org.wado-lang.test-names`
    /// custom section (`None` for unnamed tests). Preferred over
    /// `parsed.display` for output because it is lossless.
    original_name: Option<String>,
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

/// **Stage 1 worker** — run the wado compiler over one source file and
/// emit the wasm bytes. No wasmtime touched here, so `--no-run` can cut
/// the pipeline immediately after this stage and pay zero Cranelift cost.
///
/// Per-file log lines are emitted as compilation finishes; under parallel
/// scheduling they interleave across workers, but the leading `[elapsed]`
/// prefix records actual completion time.
async fn compile_artifact(
    path: String,
    flags: Arc<CompileFlags>,
    observer: Arc<StageObserver>,
    run_cache: Arc<RunCache>,
    reporter: Arc<dyn TestReporter>,
) -> CompileOutcome {
    let compile_start = Instant::now();
    let scope = run_cache.scoped();
    // A file with no test runs nothing, so its component would be discarded.
    // `O0` removes only dead items, so the level costs no diagnostic. The read is
    // observed, so an edit before the compile's own read is caught as one.
    let untested = Disk.read(Path::new(&path)).is_ok_and(|source| {
        scope.observe(Path::new(&path), None, source.as_bytes());
        !wado_compiler::parse(&source)
            .ast
            .items
            .iter()
            .any(|item| matches!(item, wado_compiler::ast::Item::Test(_)))
    });
    let flags = if untested {
        Arc::new(CompileFlags {
            knobs: CompileKnobs {
                opt_level: OptLevel::O0,
                ..flags.knobs.clone()
            },
            analysis_only: true,
            ..(*flags).clone()
        })
    } else {
        flags
    };
    let compile_result =
        compile::try_compile_with_run_cache(&path, &flags, Some(Arc::clone(&scope))).await;
    let compile_duration = compile_start.elapsed();
    observer.add_work(compile_duration);

    match compile_result {
        Ok(result) => {
            reporter.on_compile(&path, CompileEvent::Ok, compile_duration);
            CompileOutcome::Compiled(CompiledArtifact {
                path,
                wasm: (!untested).then_some(result.wasm),
                is_todo_module: result.is_todo_module,
                reads: scope.reads(),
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

fn instantiate_wasmtime(
    wasm: &[u8],
    opt_level: wasmtime::OptLevel,
    profile: &ProfileMode,
    runtime_knobs: RuntimeKnobs,
    profiler_slot: Option<&GuestProfilerSlot>,
) -> Result<(
    Arc<Engine>,
    Arc<Component>,
    Arc<Linker<WasiState>>,
    WorkersCtx,
    Option<(GuestProfilerSlot, Duration)>,
)> {
    let engine = Arc::new(runtime::create_test_engine(
        opt_level,
        profile,
        &runtime_knobs,
    )?);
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
    Ok((engine, component, linker, workers, profiler))
}

/// **Stage 2 worker** — hand the wasm bytes to wasmtime: create an
/// `Engine`, AOT-compile the `Component`, build the WASI P3 `Linker`,
/// and discover the test exports. This is the expensive Cranelift step
/// — kept off the critical path of `--no-run` and of stage 1.
///
/// `module_permit` is acquired by the caller (so the wait is observable
/// as backpressure on the load channel, not as inflated `load_duration`)
/// and moved into the resulting `LoadedModule` so the budget slot is
/// held for the module's entire downstream lifetime.
fn load_module(
    artifact: CompiledArtifact,
    opt_level: wasmtime::OptLevel,
    profile: &ProfileMode,
    runtime_knobs: RuntimeKnobs,
    profiler_slot: Option<&GuestProfilerSlot>,
    coverage_run: Option<&Arc<CoverageRun>>,
    module_permit: OwnedSemaphorePermit,
    observer: Arc<StageObserver>,
    reporter: &Arc<dyn TestReporter>,
) -> LoadOutcome {
    let wasm = artifact
        .wasm
        .as_deref()
        .expect("a file without a test never reaches wasmtime");
    let load_start = Instant::now();
    let load_result = instantiate_wasmtime(
        wasm,
        opt_level,
        profile,
        runtime_knobs.clone(),
        profiler_slot,
    );
    let load_duration = load_start.elapsed();
    observer.add_work(load_duration);

    match load_result {
        Ok((engine, component, linker, workers, profiler)) => {
            // Recover original (lossless) test names from the custom section
            // the compiler embeds. Keyed by kebab export name. The compiler
            // emits an entry for every test export, so a discovered test
            // export missing here is an internal inconsistency → panic.
            let original_names: wado_compiler::hashmap::IndexMap<String, Option<String>> =
                wado_compiler::test_names::read_from_component(wasm)
                    .unwrap_or_default()
                    .into_iter()
                    .collect();

            let component_ty = component.component_type();
            let mut tests: Vec<ParsedTest> = Vec::new();
            for (name, _) in component_ty.exports(&engine) {
                if let Some(parsed) = parse_test_export(name) {
                    let original_name = original_names.get(name).cloned().unwrap_or_else(|| {
                        panic!(
                            "test export {name:?} has no entry in the {:?} custom section \
                             of {} — compiler/runner test-name encoding is out of sync",
                            wado_compiler::test_names::SECTION_NAME,
                            artifact.path,
                        )
                    });
                    tests.push(ParsedTest {
                        export_name: name.to_string(),
                        parsed,
                        original_name,
                    });
                }
            }

            // A component without the section measured no module, so every
            // one it counts is in a component that has it.
            let coverage = coverage_run
                .filter(|run| run.measures(tests.len()))
                .and_then(|run| {
                    let plans = read_from_component(wasm)?;
                    Some((Arc::clone(run), run.register(&artifact.path, &plans)?))
                });
            // A file without tests runs nothing, so what it imports cannot
            // decide its outcome.
            let cache_reads = artifact.reads.ok_or(Uncached::Untracked).and_then(|reads| {
                let deciding = test_cache::outcome_deciding_import(
                    component_ty.imports(&engine).map(|(name, _)| name),
                );
                match deciding {
                    Some(name) if !tests.is_empty() => Err(Uncached::Imports(name.to_string())),
                    _ => Ok(reads),
                }
            });
            reporter.on_load(
                &artifact.path,
                LoadEvent::Ok {
                    test_count: tests.len(),
                },
                load_duration,
            );
            LoadOutcome::Loaded {
                module: Arc::new(LoadedModule {
                    path: artifact.path,
                    engine,
                    component,
                    linker,
                    workers,
                    tests,
                    is_todo_module: artifact.is_todo_module,
                    profiler,
                    coverage,
                    process: runtime_knobs.process,
                    max_memory: runtime_knobs.max_memory,
                    _module_permit: module_permit,
                }),
                cache_reads,
            }
        }
        Err(e) => {
            reporter.on_load(
                &artifact.path,
                LoadEvent::Failed {
                    detail: Some(format!("{e:#}")),
                },
                load_duration,
            );
            LoadOutcome::LoadFailure(LoadFailure {
                path: artifact.path,
            })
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

/// **Stage 1 driver** — fan paths out over the shared CPU budget, run
/// the wado compiler on each, and route each per-file outcome to its
/// sink. Returns when the input is exhausted; the senders dropped on
/// return signal stage completion to downstream stages.
///
/// The compile future borrows `Cell`/`RefCell` internals (non-Send), so
/// we can't `tokio::spawn` it onto the multi-thread runtime. Instead,
/// each file is driven by a per-thread current-thread runtime on the
/// blocking pool — the non-Send state never crosses threads.
///
/// Returns `(stage_wall_clock, compiled_count)`. `compiled_count`
/// counts every `CompileOutcome::Compiled` emitted (irrespective of
/// what happens downstream), so the caller can compute `compile_ok`
/// additively even when `--no-run` drains the load stage.
async fn run_compile_stage(
    paths: Vec<String>,
    flags: Arc<CompileFlags>,
    parallelism: usize,
    cpu_budget: Arc<Semaphore>,
    observer: Arc<StageObserver>,
    artifact_tx: mpsc::Sender<CompiledArtifact>,
    todo_tx: mpsc::Sender<TodoCompileError>,
    cfail_tx: mpsc::Sender<CompileFailure>,
    run_cache: Arc<RunCache>,
    reporter: Arc<dyn TestReporter>,
) -> usize {
    let mut compiled_count = 0_usize;

    let mut stream = stream::iter(paths)
        .map(|path| {
            observer.record_input();
            let flags = Arc::clone(&flags);
            let observer_inner = Arc::clone(&observer);
            let cpu_budget = Arc::clone(&cpu_budget);
            let run_cache = Arc::clone(&run_cache);
            let reporter = Arc::clone(&reporter);
            let testing = path.clone();
            // Spawn each per-fixture worker as an independent task so
            // its progress is not gated by `buffer_unordered`'s outer
            // polling state. If the outer loop is briefly parked on
            // `artifact_tx.send` (channel full), the spawned tasks
            // still progress and release their CPU permit on completion.
            let task = tokio::spawn(async move {
                // Acquire one CPU permit (shared across all three
                // stages) — held for the entire compile body so the
                // pipeline's total in-flight CPU work is `≤ cpus`,
                // regardless of how compile/load/execute overlap.
                let _cpu_permit = cpu_budget
                    .acquire_owned()
                    .await
                    .expect("cpu semaphore closed");
                joined(
                    tokio::task::spawn_blocking(move || {
                        match tokio::runtime::Builder::new_current_thread()
                            .enable_all()
                            .build()
                        {
                            Ok(rt) => rt.block_on(compile_artifact(
                                path,
                                flags,
                                observer_inner,
                                run_cache,
                                reporter,
                            )),
                            Err(e) => {
                                let message = format!("unable to create compile runtime: {e}");
                                reporter.on_compile(
                                    &path,
                                    CompileEvent::Failed {
                                        detail: Some(message.clone()),
                                    },
                                    Duration::ZERO,
                                );
                                CompileOutcome::CompileFailure(CompileFailure {
                                    path,
                                    message: Some(message),
                                })
                            }
                        }
                    })
                    .await,
                )
            });
            joined_testing(task, testing)
        })
        .buffer_unordered(parallelism.max(1));

    while let Some(outcome) = stream.next().await {
        match outcome {
            CompileOutcome::Compiled(a) => {
                compiled_count += 1;
                if artifact_tx.send(a).await.is_ok() {
                    observer.record_output();
                }
            }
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
            let testing = artifact.path.clone();
            let runtime_knobs = runtime_knobs.clone();
            // Each load worker is its own task so its progress is not
            // gated by `buffer_unordered`'s outer poll.
            let task = tokio::spawn(async move {
                if artifact.wasm.is_none() {
                    reporter.on_load(
                        &artifact.path,
                        LoadEvent::Ok { test_count: 0 },
                        Duration::ZERO,
                    );
                    return LoadOutcome::Checked {
                        path: artifact.path,
                        cache_reads: artifact.reads.ok_or(Uncached::Untracked),
                    };
                }
                // `modules` permit caps simultaneously-live wasmtime
                // `Component`s globally; acquired here so the wait
                // shows as channel backpressure (small in-flight set
                // of wasm bytes), not as inflated load duration once
                // we actually start `Component::new`.
                let module_permit = modules_budget
                    .acquire_owned()
                    .await
                    .expect("modules semaphore closed");
                // CPU permit (shared with compile + execute) so
                // Cranelift JIT work doesn't oversubscribe cores.
                let _cpu_permit = cpu_budget
                    .acquire_owned()
                    .await
                    .expect("cpu semaphore closed");
                joined(
                    tokio::task::spawn_blocking(move || {
                        load_module(
                            artifact,
                            opt_level,
                            &profile_for_load,
                            runtime_knobs,
                            slot_for_load.as_ref(),
                            coverage_for_load.as_ref(),
                            module_permit,
                            observer_inner,
                            &reporter,
                        )
                    })
                    .await,
                )
            });
            joined_testing(task, testing)
        })
        .buffer_unordered(parallelism.max(1));

    while let Some(outcome) = stream.next().await {
        match outcome {
            LoadOutcome::Loaded {
                module,
                cache_reads,
            } => {
                tally.ok += 1;
                if module.tests.is_empty() {
                    tally.skip += 1;
                }
                tally
                    .cache_reads
                    .push((module.path.clone(), cache_reads, module.tests.len()));
                epoch_ticker.register(&module.engine);
                if loaded_tx.send(module).await.is_ok() {
                    observer.record_output();
                }
            }
            LoadOutcome::Checked { path, cache_reads } => {
                tally.ok += 1;
                tally.skip += 1;
                tally.cache_reads.push((path, cache_reads, 0));
                observer.record_output();
            }
            LoadOutcome::LoadFailure(f) => {
                if lfail_tx.send(f).await.is_ok() {
                    observer.record_output();
                }
            }
        }
    }
    tally
}

type CacheReads = (String, Result<Vec<Input>, Uncached>, usize);

/// What the load stage passed on.
#[derive(Default)]
struct LoadTally {
    ok: usize,
    /// Of `ok`, the files declaring no `test` block.
    skip: usize,
    /// Each file of `ok`: its path, what its compile read where a pass could
    /// be cached for it, and how many tests it declares.
    cache_reads: Vec<CacheReads>,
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
    grants: Arc<TestGrants>,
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
        let module_grants = Arc::new(grants.for_file(&module.path));
        let jobs: Vec<TestJob> = module
            .tests
            .iter()
            .map(|t| TestJob {
                module: module.clone(),
                grants: Arc::clone(&module_grants),
                eval_host: Arc::clone(&eval_host),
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
            let testing = job.module.path.clone();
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
            let task = tokio::spawn(async move {
                // CPU permit (shared with compile + load) so that
                // CPU-bound tests don't compete with simultaneously
                // streaming compile / load work. Held for the full
                // test body — including async wasi-host waits. The
                // few I/O-dominated tests pay a small fairness cost
                // but the vast majority of fixtures are CPU-bound
                // and would otherwise trip the 5 s default timeout
                // under contention on 2 vCPU CI runners. The test's
                // `EvalSession` holds it, since the test gives it back
                // while it waits inside `eval`.
                let cpu_permit = cpu_budget
                    .acquire_owned()
                    .await
                    .expect("cpu semaphore closed");
                run_single_test(&job, cpu_permit).await
            });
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
/// `compiled_count` is the number of `CompileOutcome::Compiled` items
/// emitted by stage 1 — needed so `compile_ok` can be derived
/// additively in both run and `--no-run` modes from the same formula:
/// `compile_ok = compiled_count + todo_compile_errors.len()`.
///
/// `load.ok` is the count of modules that cleared the load stage (and
/// therefore reached the execute stage); it's tracked explicitly because
/// modules with zero `#[test]` exports leave no trace in `test_results`,
/// and under `--no-run` the load stage doesn't run so `load.ok = 0`.
struct PipelineOutcome {
    compiled_count: usize,
    load: LoadTally,
    test_results: Vec<TestResult>,
    todo_compile_errors: Vec<TodoCompileError>,
    compile_failures: Vec<CompileFailure>,
    load_failures: Vec<LoadFailure>,
    timings: StageTimings,
}

/// Increments the wasmtime epoch on every registered engine. The registry
/// holds `Weak<Engine>`, so an engine is freed once the last `LoadedModule`
/// for it drops, and the next tick prunes its entry: a run loading many
/// modules does not accumulate engines.
struct EpochTicker {
    engines: Arc<Mutex<Vec<Weak<Engine>>>>,
    _ticker: Ticker,
}

impl EpochTicker {
    /// `interval` is the timeout's tick under a plain run and the profiler's
    /// sampling period under `--profile`, the two sharing one epoch.
    fn start(interval: Duration) -> Self {
        let engines: Arc<Mutex<Vec<Weak<Engine>>>> = Arc::new(Mutex::new(Vec::new()));
        let ticker = Ticker::start(interval, {
            let engines = Arc::clone(&engines);
            move || {
                // Increment outside the lock: `register` takes it too, and
                // must not block the load stage on per-engine work.
                let live: Vec<Arc<Engine>> = {
                    let mut guard = lock(&engines);
                    guard.retain(|w| w.strong_count() > 0);
                    guard.iter().filter_map(Weak::upgrade).collect()
                };
                for engine in &live {
                    engine.increment_epoch();
                }
            }
        });
        Self {
            engines,
            _ticker: ticker,
        }
    }

    fn register(&self, engine: &Arc<Engine>) {
        lock(&self.engines).push(Arc::downgrade(engine));
    }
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
    paths: &[String],
    flags: Arc<CompileFlags>,
    budget: Arc<PipelineBudget>,
    compile_jobs: usize,
    load_jobs: usize,
    execute_jobs: usize,
    grants: Arc<TestGrants>,
    eval_host: Arc<EvalHost>,
    epoch_ticker: Option<Arc<EpochTicker>>,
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
    let paths_owned: Vec<String> = paths.to_vec();
    let compile_future = run_compile_stage(
        paths_owned,
        flags.clone(),
        compile_jobs,
        budget.cpu.clone(),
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
            grants,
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
fn fail_result(job: &TestJob, error: String, start: Instant, fuel: Option<u64>) -> TestResult {
    TestResult {
        file_path: job.module.path.clone(),
        test_name: job.test_name.clone(),
        display_name: job.display_name.clone(),
        outcome: TestOutcome::Fail,
        error: Some(error),
        duration: start.elapsed(),
        fuel,
        fuel_regions: Vec::new(),
        stdout: String::new(),
        stderr: String::new(),
    }
}

/// Run a single test in its own Store
async fn run_single_test(job: &TestJob, cpu_permit: OwnedSemaphorePermit) -> TestResult {
    let start = Instant::now();
    let module = job.module.as_ref();
    let clock = Arc::new(TestClock::new(start));

    let (mut store, stdout_pipe, stderr_pipe) = match runtime::create_test_store(
        &module.engine,
        &job.grants,
        &module.path,
        EvalSession::new(
            Arc::clone(&job.eval_host),
            &module.path,
            cpu_permit,
            Arc::clone(&clock),
        ),
        module.process.clone(),
        module.max_memory,
    ) {
        Ok(v) => v,
        Err(e) => return fail_result(job, format!("failed to set up store: {e:#}"), start, None),
    };
    let (workers, workers_ended) = module.workers.clone().joined();
    store.data_mut().guest_mut().offer_workers(workers);

    // Profiling samples on every epoch tick, so it takes the deadline the
    // timeout was counted in; `parse_args` says so on the flag.
    let timeout = if let Some((slot, interval)) = module.profiler.clone() {
        store.epoch_deadline_callback(move |store_ctx| {
            if let Some(profiler) = lock(&slot).as_mut() {
                profiler.sample(&store_ctx, interval);
            }
            Ok(UpdateDeadline::Continue(1))
        });
        store.set_epoch_deadline(1);
        None
    } else {
        // Reaching the deadline grants what is left of the test's own time.
        // It counts from the current epoch, which an `eval` may have carried
        // far past the deadline.
        let timeout = job.timeout;
        let own = Arc::clone(&clock);
        store.epoch_deadline_callback(move |_| {
            let left = timeout.saturating_sub(own.own());
            if left.is_zero() {
                return Err(Trap::Interrupt.into());
            }
            Ok(UpdateDeadline::Continue(epoch_ticks(left)))
        });
        store.set_epoch_deadline(epoch_ticks(timeout));
        Some(timeout)
    };

    let instance = match module
        .linker
        .instantiate_async(&mut store, &module.component)
        .await
    {
        Ok(inst) => inst,
        Err(e) => {
            let fuel = runtime::fuel_spent(&store);
            return fail_result(job, format!("failed to instantiate: {e:#}"), start, fuel);
        }
    };

    let test_func = instance.get_typed_func::<(), (Result<(), ()>,)>(&mut store, &job.test_name);

    let (outcome, error) = match test_func {
        // An epoch interrupts only running wasm, so a guest blocked on a host
        // future is ended by the clock instead.
        Ok(func) => match tokio::select! {
            called = func.call_async(&mut store, ()) => called,
            () = past(&clock, timeout) => Err(Trap::Interrupt.into()),
        } {
            Ok((Ok(()),)) => {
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
            Ok((Err(()),)) => (TestOutcome::Fail, Some("test returned error".to_string())),
            Err(e) => {
                let is_timeout = is_epoch_deadline_error(&e);
                if is_timeout {
                    (
                        TestOutcome::Fail,
                        Some(format!(
                            "test timed out after {}s (use #[timeout(seconds = N)] to increase)",
                            job.timeout.as_secs()
                        )),
                    )
                } else if job.todo.is_some() {
                    (TestOutcome::TodoPending, None) // TODO test trapped as expected
                } else if job.expect_trap {
                    (TestOutcome::Pass, None) // expect_trap test trapped as expected
                } else {
                    (TestOutcome::Fail, Some(format!("{e:#}")))
                }
            }
        },
        Err(e) => (
            TestOutcome::Fail,
            Some(format!("failed to get test function: {e:#}")),
        ),
    };

    let fuel = runtime::fuel_spent(&store);
    let fuel_regions = std::mem::take(store.data_mut().test_state().fuel_regions());
    store.data_mut().report();
    let coverage = store.data_mut().test_state().tree_coverage();
    // The test's workers end with its store, and what they ran and held is
    // whole and released once they have.
    drop(store);
    workers_ended.wait().await;
    if let Some((run, registration)) = &module.coverage {
        let test = format!("{}::{}", module.path, job.display_name);
        run.record(registration, &lock(&coverage), &test);
    }

    TestResult {
        file_path: module.path.clone(),
        test_name: job.test_name.clone(),
        display_name: job.display_name.clone(),
        outcome,
        error,
        duration: start.elapsed(),
        fuel,
        fuel_regions,
        stdout: String::from_utf8_lossy(&stdout_pipe.contents()).into_owned(),
        stderr: String::from_utf8_lossy(&stderr_pipe.contents()).into_owned(),
    }
}

/// Resolves once `clock` passes `timeout`; never without one.
async fn past(clock: &TestClock, timeout: Option<Duration>) {
    let Some(timeout) = timeout else {
        return std::future::pending().await;
    };
    loop {
        let left = timeout.saturating_sub(clock.own());
        if left.is_zero() {
            return;
        }
        tokio::time::sleep(left).await;
    }
}

/// Check if an error is caused by an epoch deadline (timeout).
fn is_epoch_deadline_error(err: &wasmtime::Error) -> bool {
    err.downcast_ref::<wasmtime::Trap>() == Some(&wasmtime::Trap::Interrupt)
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
    flags: Arc<CompileFlags>,
    budget: Arc<PipelineBudget>,
    compile_jobs: usize,
    load_jobs: usize,
    execute_jobs: usize,
    grants: Arc<TestGrants>,
    eval_host: Arc<EvalHost>,
    show_banner: bool,
    epoch_ticker: Option<Arc<EpochTicker>>,
    profile: ProfileMode,
    runtime_knobs: RuntimeKnobs,
    profiler_slot: Option<GuestProfilerSlot>,
    reporter: Arc<dyn TestReporter>,
    run_cache: Arc<RunCache>,
    coverage_run: Option<Arc<CoverageRun>>,
    test_cache: Option<&TestCache>,
    cached: &[(String, Tally)],
) -> (PackageTotals, Option<Vec<TestResult>>) {
    let no_run = epoch_ticker.is_none();
    let report_fuel = runtime_knobs.report_fuel;
    let mut cached_tests = Tally::default();
    for (path, tally) in cached {
        reporter.on_cached(path, *tally);
        cached_tests.passed += tally.passed;
        cached_tests.todo_pending += tally.todo_pending;
    }

    let outcome = run_pipeline(
        &pkg_run.paths,
        flags,
        budget,
        compile_jobs,
        load_jobs,
        execute_jobs,
        grants,
        eval_host,
        epoch_ticker,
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

    if let Some(cache) = test_cache {
        store_passes(cache, load.cache_reads, &test_results);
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
            load_ok: load.ok,
            load_failed,
            skip_files: load.skip,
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

/// Cache each file in `cache_reads` that can be cached and whose every test
/// passed, or trapped as a pending TODO, so a later run with nothing changed
/// skips it.
fn store_passes(cache: &TestCache, cache_reads: Vec<CacheReads>, results: &[TestResult]) {
    let mut outcomes: IndexMap<&str, Vec<TestOutcome>> = IndexMap::default();
    for result in results {
        outcomes
            .entry(result.file_path.as_str())
            .or_default()
            .push(result.outcome);
    }
    for (path, reads, tests) in cache_reads {
        let file_outcomes = outcomes.get(path.as_str()).map_or(&[][..], Vec::as_slice);
        assert_eq!(file_outcomes.len(), tests, "every test of {path} reported");
        let passed = reads.and_then(|reads| {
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
        cache.store(&path, passed);
    }
}

/// Build the thread-local stdlib snapshot for compiles measuring `coverage` on
/// `parallelism` distinct blocking threads at once, rather than on each worker's
/// first compile.
async fn prewarm_stdlib_snapshot_on_workers(parallelism: usize, coverage: Option<CoverageScope>) {
    assert!(parallelism > 0, "prewarm_workers answers at least one");
    let barrier = Arc::new(std::sync::Barrier::new(parallelism));
    let handles: Vec<_> = (0..parallelism)
        .map(|_| {
            let barrier = Arc::clone(&barrier);
            tokio::task::spawn_blocking(move || {
                // Every task running at once is what makes tokio's pool allocate
                // `parallelism` threads, which run_compile_stage then reuses.
                // Waiting first means a task that panics in the build cannot
                // leave the rest short of the party count.
                barrier.wait();
                wado_compiler::prewarm_stdlib_snapshot(coverage);
            })
        })
        .collect();
    for handle in handles {
        joined(handle.await);
    }
}

/// How many workers are worth prewarming for `total_files` of compile work.
///
/// A worker builds its snapshot on the first compile it takes, so warming more
/// workers than there are files leaves snapshots nothing will ever use, each
/// costing a build and the memory to hold it.
fn prewarm_workers(compile_jobs: usize, total_files: usize) -> usize {
    compile_jobs.min(total_files).max(1)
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
    let grants = Arc::new(opts.grants);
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
        compile_jobs,
        execute_jobs,
    ));

    // One view of the source tree for the whole run, across packages.
    let run_cache = Arc::new(RunCache::new());
    // Before the cache takes its hits out of the paths: a hit is compiled too.
    let markdown = audit_markdown(&package_runs, &run_cache);

    // Settled before anything is sized by the work, which the hits are not.
    let cached: Vec<Vec<(String, Tally)>> = package_runs
        .iter_mut()
        .map(|run| match &test_cache {
            Some(cache) => cache.take_hits(&mut run.paths),
            None => Vec::new(),
        })
        .collect();

    let total_files: usize = package_runs.iter().map(|r| r.paths.len()).sum();
    let cached_files: usize = cached.iter().map(Vec::len).sum();

    prewarm_stdlib_snapshot_on_workers(prewarm_workers(compile_jobs, total_files), flags.coverage)
        .await;

    let reporter: Arc<dyn TestReporter> = match format {
        TestFormat::Verbose => Arc::new(VerboseReporter::new(overall_start)),
        TestFormat::Heartbeat => Arc::new(HeartbeatReporter::new(overall_start, total_files)),
        // TAP plans a line for every file, a cached one and a Markdown one
        // included.
        TestFormat::Tap => Arc::new(TapReporter::new(
            overall_start,
            total_files + cached_files + markdown.len(),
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
        _ => Duration::from_millis(EPOCH_INTERVAL_MS),
    };
    let epoch_ticker = (!no_run).then(|| Arc::new(EpochTicker::start(tick)));
    // One package alone leaves cores idle while its last files finish.
    let packages = package_runs.iter().zip(&cached).map(|(pkg_run, cached)| {
        run_one_package(
            pkg_run,
            Arc::clone(&flags),
            Arc::clone(&budget),
            compile_jobs,
            load_jobs,
            execute_jobs,
            Arc::clone(&grants),
            Arc::clone(&eval_host),
            multi_pkg,
            epoch_ticker.clone(),
            profile.clone(),
            runtime_knobs.clone(),
            profiler_slot.clone(),
            reporter.clone(),
            Arc::clone(&run_cache),
            coverage_run.clone(),
            test_cache.as_ref(),
            cached,
        )
    });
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
        assert_eq!(parse("test-tm20-0-slow").timeout, seconds(20));
        assert_eq!(parse("test-trap-tm5-0-panics").timeout, seconds(5));
        assert_eq!(parse("test-todo-tm30-1").timeout, seconds(30));
        assert_eq!(parse("test-0-simple").timeout, None);
        assert_eq!(parse("test-trap-0-panics").timeout, None);
        assert_eq!(parse("test-todo-2").timeout, None);
    }

    #[test]
    fn parses_display_name() {
        assert_eq!(parse("test-0-simple").display, "simple");
        assert_eq!(parse("test-trap-0-panics").display, "panics");
        assert_eq!(parse("test-todo-0-not-yet").display, "not_yet");
        assert_eq!(parse("test-tm20-0-slow").display, "slow");
        assert_eq!(parse("test-trap-tm5-0-panics").display, "panics");
        assert_eq!(parse("test-1").display, "<test 1>");
        assert_eq!(parse("test-trap-3").display, "<test 3>");
        assert_eq!(parse("test-todo-tm30-1").display, "<test 1>");
    }

    #[test]
    fn rejects_non_test_exports() {
        assert!(parse_test_export("foo").is_none());
        assert!(parse_test_export("testfoo").is_none());
    }

    #[test]
    fn malformed_timeout_segment_is_kept_as_name() {
        // `tm` not followed by digits-then-dash should fall through into the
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
        assert_eq!(parse("test-tm20-0-").display, "<test 0>");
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

    // `--filter` and `--exclude` read a file from the working directory, not
    // from the root of the package holding it.
    #[test]
    fn the_command_line_patterns_read_from_the_working_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let cwd = tmp.path();
        std::fs::create_dir(cwd.join("pkg")).unwrap();
        write_manifest(&cwd.join("pkg"), "");
        let file = |name: &str| cwd.join("pkg").join(name).display().to_string();
        let mut runs = [PackageRun {
            label: ".".to_string(),
            paths: vec![file("a_test.wado"), file("b_test.wado"), file("c.wado")],
            markdown: vec![file("README.md")],
        }];
        let filters = [PathPattern::parse("pkg/*_test.wado").unwrap()];
        let excludes = discover::ExcludeSet::compile(&["pkg/b_test.wado"]).unwrap();
        let base = WadoPath::of_host(cwd).unwrap();

        select_files(&mut runs, &filters, &excludes, &base).unwrap();
        assert_eq!(runs[0].paths, vec![file("a_test.wado")]);
        assert_eq!(runs[0].markdown, Vec::<String>::new());
    }
}
