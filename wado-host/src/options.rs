//! The command-line options `wado` and its `run-*` subcommands share: how an
//! option is declared, how it reaches a parser and a help text, and the knobs
//! themselves. Each knob is declared once here. `wado-cli` applies a compile
//! knob to the compiler's own types, and a runner hands it to `wado build`.

use std::ffi::OsString;
use std::fmt::{self, Write as _};
use std::path::PathBuf;
use std::process;
use std::time::Duration;

use lexopt::Parser;
use wasmtime::Collector;

use crate::engine::{DEFAULT_COLLECTOR, DEFAULT_GC_HEAP_INITIAL_SIZE};
use crate::net::{GrantedBy, NetGrant, NetPolicy};
use crate::process_host::{ProcessGrant, Trace};

/// Outcome of a subcommand: a message to print and an exit code.
///
/// Returned by both `parse_args()` and `run()` so the only `process::exit()`
/// call lives in `main()`. The exception is a runner serving `wado test`,
/// which a native call or its read of stdin could keep from returning.
/// `silent_failure` covers the case where the subcommand has already printed
/// its own diagnostics and only needs to signal a non-zero exit.
#[derive(Debug)]
pub struct CliExit {
    pub message: String,
    pub exit_code: i32,
}

impl CliExit {
    pub fn error(msg: impl fmt::Display) -> Self {
        Self {
            message: format!("Error: {msg}\n"),
            exit_code: 1,
        }
    }

    pub fn error_with_usage(msg: impl fmt::Display, usage: &str) -> Self {
        Self {
            message: format!("Error: {msg}\n{usage}"),
            exit_code: 1,
        }
    }

    #[must_use]
    pub fn help(usage: String) -> Self {
        Self {
            message: usage,
            exit_code: 0,
        }
    }

    /// A run that ended as it should, with nothing to say.
    #[must_use]
    pub const fn success() -> Self {
        Self::silent_failure(0)
    }

    #[must_use]
    pub const fn silent_failure(exit_code: i32) -> Self {
        Self {
            message: String::new(),
            exit_code,
        }
    }

    pub fn exit(&self) -> ! {
        eprint!("{}", self.message);
        process::exit(self.exit_code);
    }
}

impl From<anyhow::Error> for CliExit {
    fn from(error: anyhow::Error) -> Self {
        Self::error(format!("{error:#}"))
    }
}

pub fn next_arg(parser: &mut Parser) -> Result<Option<lexopt::Arg<'_>>, CliExit> {
    parser.next().map_err(CliExit::error)
}

pub fn require_value(parser: &mut Parser) -> Result<OsString, CliExit> {
    parser.value().map_err(CliExit::error)
}

pub fn require_string(parser: &mut Parser) -> Result<String, CliExit> {
    Ok(require_value(parser)?.to_string_lossy().into_owned())
}

#[must_use]
pub fn unexpected_arg(arg: lexopt::Arg, usage: &str) -> CliExit {
    CliExit::error_with_usage(arg.unexpected(), usage)
}

/// Specification for a single CLI option, used for both matching and help generation.
///
/// Define option specs as `const fn spec(&self) -> OptSpec` on per-subcommand enums.
/// This ensures exhaustive match catches missing definitions at compile time.
#[derive(Clone, Copy)]
pub struct OptSpec {
    pub long: Option<&'static str>,
    pub short: Option<char>,
    /// Value placeholder for help text. `None` for flags.
    pub value: Option<&'static str>,
    /// Help description. `\n` introduces continuation lines.
    pub desc: &'static str,
}

impl OptSpec {
    /// How this option is spelled on a command line.
    #[must_use]
    pub fn flag(&self) -> String {
        match (self.long, self.short) {
            (Some(long), _) => format!("--{long}"),
            (None, Some(short)) => format!("-{short}"),
            (None, None) => unreachable!("an option has a long or a short name"),
        }
    }
}

pub const HELP_SPEC: OptSpec = OptSpec {
    long: Some("help"),
    short: None,
    value: None,
    desc: "Show this help message",
};

pub const DIR_SPEC: OptSpec = OptSpec {
    long: Some("dir"),
    short: None,
    value: Some("<path>"),
    desc: "Preopen directory for WASI filesystem access\nUse --dir host::guest to specify different guest path",
};

pub const NO_DIR_SPEC: OptSpec = OptSpec {
    long: Some("no-dir"),
    short: None,
    value: None,
    desc: "Do not preopen any directories (disables the default)",
};

/// Shared spec: `-D NAME=value` (alias `--define`) — compile-time parameter
/// override for a `#[param]` global. Repeatable.
pub const DEFINE_SPEC: OptSpec = OptSpec {
    long: Some("define"),
    short: Some('D'),
    value: Some("NAME=value"),
    desc: "Override a #[param] compile-time parameter (repeatable)",
};

pub const PARAM_UNKNOWN_SPEC: OptSpec = OptSpec {
    long: Some("param-unknown"),
    short: None,
    value: Some("<level>"),
    desc: "Policy for a -D matching no #[param]: error, warn, ignore (default: error)",
};

pub const PARAM_INVALID_SPEC: OptSpec = OptSpec {
    long: Some("param-invalid"),
    short: None,
    value: Some("<level>"),
    desc: "Policy for an unconvertible override value: error, warn, ignore (default: error)",
};

pub const PARAM_MISSING_SPEC: OptSpec = OptSpec {
    long: Some("param-missing"),
    short: None,
    value: Some("<level>"),
    desc: "Policy for a parameter with no override: error, warn, ignore (default: ignore)",
};

/// The compile-time-parameter options shared by every subcommand that compiles
/// (`compile` / `run` / `serve` / `test` / `dump`, and the runners).
#[derive(Clone, Copy)]
pub enum ParamOpt {
    Define,
    Unknown,
    Invalid,
    Missing,
}

impl ParamOpt {
    pub const ALL: &[Self] = &[Self::Define, Self::Unknown, Self::Invalid, Self::Missing];

    #[must_use]
    pub const fn spec(self) -> OptSpec {
        match self {
            Self::Define => DEFINE_SPEC,
            Self::Unknown => PARAM_UNKNOWN_SPEC,
            Self::Invalid => PARAM_INVALID_SPEC,
            Self::Missing => PARAM_MISSING_SPEC,
        }
    }
}

pub fn match_opt<T: Copy>(
    arg: &lexopt::Arg<'_>,
    all: &[T],
    spec: impl Fn(&T) -> OptSpec,
) -> Option<T> {
    match arg {
        lexopt::Arg::Long(name) => all.iter().find(|t| spec(t).long == Some(*name)).copied(),
        lexopt::Arg::Short(c) => all.iter().find(|t| spec(t).short == Some(*c)).copied(),
        lexopt::Arg::Value(_) => None,
    }
}

fn format_opt_label(spec: &OptSpec) -> String {
    let mut result = String::new();
    if let Some(c) = spec.short {
        result.push('-');
        result.push(c);
    }
    if spec.short.is_some() && spec.long.is_some() {
        result.push_str(", ");
    }
    if let Some(l) = spec.long {
        result.push_str("--");
        result.push_str(l);
    }
    if let Some(v) = spec.value {
        result.push(' ');
        result.push_str(v);
    }
    result
}

/// One help block, accumulated from however many option enums a subcommand
/// draws on. Collecting them before rendering is what keeps the description
/// column aligned: the width is computed once over every option, not per group.
#[derive(Default)]
pub struct OptsHelp {
    specs: Vec<OptSpec>,
    /// Whether [`DeveloperKnobOpt`]'s options follow, under their own heading.
    developer: bool,
}

impl OptsHelp {
    /// Append a group, in the order it should appear.
    #[must_use]
    pub fn add<T>(mut self, all: &[T], spec: impl Fn(&T) -> OptSpec) -> Self {
        self.specs.extend(all.iter().map(spec));
        self
    }

    /// End the block with the options for whoever develops the compiler.
    #[must_use]
    pub fn with_developer_knobs(mut self) -> Self {
        self.developer = true;
        self
    }

    #[must_use]
    pub fn render(&self) -> String {
        let developer: Vec<OptSpec> = if self.developer {
            DeveloperKnobOpt::ALL.iter().map(|o| o.spec()).collect()
        } else {
            Vec::new()
        };
        let max_w = self
            .specs
            .iter()
            .chain(&developer)
            .map(|s| format_opt_label(s).len())
            .max()
            .unwrap_or(0);
        let mut buf = Self::render_specs(&self.specs, max_w);
        if self.developer {
            buf.push_str(
                "\nFor developing the compiler itself (each value may be a comma-separated list,\n\
                 and a run given any of these reuses no earlier compile):\n",
            );
            buf.push_str(&Self::render_specs(&developer, max_w));
        }
        buf
    }

    fn render_specs(specs: &[OptSpec], max_w: usize) -> String {
        let mut buf = String::new();
        for s in specs {
            let label = format_opt_label(s);
            let mut lines = s.desc.lines();
            if let Some(first) = lines.next() {
                writeln!(buf, "  {label:<max_w$}  {first}").unwrap();
                for cont in lines {
                    writeln!(buf, "  {:<max_w$}  {cont}", "").unwrap();
                }
            }
        }
        buf
    }
}

pub fn format_opts_help<T>(all: &[T], spec: impl Fn(&T) -> OptSpec) -> String {
    OptsHelp::default().add(all, spec).render()
}

/// Parse `--dir <host_path>[::<guest_path>]`. When `::guest_path` is
/// omitted, guest = host (the conventional WASI preopen behaviour).
pub fn parse_dir_arg(parser: &mut Parser) -> Result<(String, String), CliExit> {
    let dir_spec = require_string(parser)?;
    if let Some((h, g)) = dir_spec.split_once("::") {
        Ok((h.to_owned(), g.to_owned()))
    } else {
        Ok((dir_spec.clone(), dir_spec))
    }
}

/// `--dir` / `--no-dir` grants for `run`, the runners and `test`. When neither
/// flag appears, `run` and the runners preopen the current directory and `test`
/// each file's package root; either flag replaces that default outright.
/// `serve` has none — a service starts with no preopens.
#[derive(Default)]
pub struct DirGrants {
    dirs: Vec<(String, String)>,
    explicit: bool,
    suppressed: bool,
}

impl DirGrants {
    pub fn add(&mut self, parser: &mut Parser) -> Result<(), CliExit> {
        self.dirs.push(parse_dir_arg(parser)?);
        self.explicit = true;
        Ok(())
    }

    pub fn suppress_default(&mut self) {
        self.suppressed = true;
    }

    /// The grants `--dir` and `--no-dir` spell, or `None` where neither
    /// appears and the subcommand's own default applies.
    #[must_use]
    pub fn given(self) -> Option<Vec<(String, String)>> {
        (self.explicit || self.suppressed).then_some(self.dirs)
    }

    /// The grants, the current directory where no flag spells any.
    #[must_use]
    pub fn finish(self) -> Vec<(String, String)> {
        self.given()
            .unwrap_or_else(|| vec![(".".to_owned(), ".".to_owned())])
    }
}

/// An optimization level `wado` accepts, so no other spelling reaches a caller.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum OptLevel {
    O0,
    /// All passes on a small budget, and contract checks on.
    O1,
    /// Production: contract checks off.
    #[default]
    O2,
    /// Aggressive: more iterations and a higher inline threshold than `O2`.
    O3,
    /// `O2` for size: a lower inline threshold, no loop unrolling, and the
    /// name section stripped.
    Os,
}

impl OptLevel {
    #[must_use]
    pub fn parse(level: &str) -> Option<Self> {
        match level {
            "0" => Some(Self::O0),
            "1" => Some(Self::O1),
            "2" => Some(Self::O2),
            "3" => Some(Self::O3),
            "s" => Some(Self::Os),
            _ => None,
        }
    }

    /// The `-O` flag that passes this level to `wado build`.
    #[must_use]
    pub fn flag(self) -> &'static str {
        match self {
            Self::O0 => "-O0",
            Self::O1 => "-O1",
            Self::O2 => "-O2",
            Self::O3 => "-O3",
            Self::Os => "-Os",
        }
    }

    /// wasmtime exposes only `None`/`Speed`/`SpeedAndSize`, so `O1`/`O2`/
    /// `O3` collapse to `Speed` — mirroring the `wasmtime` CLI's own `-O`
    /// mapping.
    #[must_use]
    pub const fn to_wasmtime(self) -> wasmtime::OptLevel {
        match self {
            Self::O0 => wasmtime::OptLevel::None,
            Self::O1 | Self::O2 | Self::O3 => wasmtime::OptLevel::Speed,
            Self::Os => wasmtime::OptLevel::SpeedAndSize,
        }
    }
}

/// Parse `-O<n>`. The level is always attached and always explicit: a bare
/// `-O` is an error rather than a silent default, and the level is never taken
/// from the next argument, so `-O` cannot swallow the input file.
pub fn parse_opt_level_arg(parser: &mut Parser) -> Result<OptLevel, CliExit> {
    let Some(val) = parser.optional_value() else {
        return Err(CliExit::error(
            "-O requires a level. Use -O0, -O1, -O2, -O3, or -Os",
        ));
    };
    let level = val.to_string_lossy();
    OptLevel::parse(&level).ok_or_else(|| {
        CliExit::error(format!(
            "unknown optimization level '-O{level}'. Use -O0, -O1, -O2, -O3, or -Os"
        ))
    })
}

/// The levels and spellings `wado --log-level` takes, in rising verbosity.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum LogLevel {
    Off,
    Error,
    Warn,
    Info,
    Debug,
}

impl LogLevel {
    #[must_use]
    pub fn parse(level: &str) -> Option<Self> {
        match level.to_lowercase().as_str() {
            "debug" => Some(Self::Debug),
            "info" => Some(Self::Info),
            "warn" | "warning" => Some(Self::Warn),
            "error" => Some(Self::Error),
            "off" | "none" => Some(Self::Off),
            _ => None,
        }
    }

    /// The value that passes this level to `wado build --log-level`.
    #[must_use]
    pub fn flag_value(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Error => "error",
            Self::Warn => "warn",
            Self::Info => "info",
            Self::Debug => "debug",
        }
    }
}

/// Parse a `--log-level` value.
pub fn parse_log_level_arg(parser: &mut Parser) -> Result<LogLevel, CliExit> {
    let level = require_string(parser)?;
    LogLevel::parse(&level).ok_or_else(|| {
        CliExit::error(format!(
            "unknown log level '{level}'. Use debug, info, warn, error, or off"
        ))
    })
}

/// `--profile guest[,path[,interval_ms]]`. An empty path is the default one.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct GuestProfile {
    pub path: PathBuf,
    pub interval: Duration,
}

impl GuestProfile {
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        let mut parts = value.split(',');
        if parts.next() != Some("guest") {
            return None;
        }
        let path = match parts.next() {
            None | Some("") => PathBuf::from("profile.json"),
            Some(path) => PathBuf::from(path),
        };
        let interval_ms = match parts.next() {
            Some(ms) => ms.parse().ok()?,
            None => 10,
        };
        if parts.next().is_some() {
            return None;
        }
        Some(Self {
            path,
            interval: Duration::from_millis(interval_ms),
        })
    }
}

/// Profiling mode for wasmtime execution.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProfileMode {
    /// No profiling.
    None,
    /// Linux perf jitdump profiling. Use with `perf record -k mono`.
    JitDump,
    /// Linux perf map profiling. Use with `perf record -k mono`.
    PerfMap,
    /// Cross-platform guest profiling. Produces Firefox Profiler JSON.
    Guest(GuestProfile),
}

/// Parse a `--profile` argument value. Shared by `run`, `serve` and the runners.
///
/// # Errors
///
/// Returns an error if the mode name or the interval is unparseable.
pub fn parse_profile(s: &str) -> Result<ProfileMode, CliExit> {
    match s {
        "jitdump" => Ok(ProfileMode::JitDump),
        "perfmap" => Ok(ProfileMode::PerfMap),
        _ => GuestProfile::parse(s).map(ProfileMode::Guest).ok_or_else(|| {
            CliExit::error(format!(
                "unknown profile mode '{s}'. Use guest[,path[,interval_ms]], jitdump, or perfmap"
            ))
        }),
    }
}

/// Parse a `--collector` argument value into a wasmtime [`Collector`].
///
/// # Errors
///
/// Returns an error message if the collector name is unrecognized.
pub fn parse_collector(s: &str) -> Result<Collector, String> {
    COLLECTORS
        .iter()
        .find(|(name, _)| *name == s)
        .map(|&(_, collector)| collector)
        .ok_or_else(|| format!("unknown collector '{s}'. Use copying, drc, or null"))
}

/// Each collector `--collector` names, by its name there.
const COLLECTORS: &[(&str, Collector)] = &[
    ("copying", Collector::Copying),
    ("drc", Collector::DeferredReferenceCounting),
    ("null", Collector::Null),
];

/// What `--collector` calls `collector`, one [`parse_collector`] gave.
fn collector_name(collector: Collector) -> &'static str {
    COLLECTORS
        .iter()
        .find(|&&(_, named)| named == collector)
        .map(|&(name, _)| name)
        .expect("a knob holds only a collector `--collector` names")
}

/// Parse a `--gc-heap-initial` or `--max-memory` value: a byte count, or one
/// suffixed `k`, `m` or `g` for binary multiples.
///
/// # Errors
///
/// Returns an error message if the value is not a size.
pub fn parse_size(s: &str) -> Result<u64, String> {
    let lower = s.trim().to_ascii_lowercase();
    let suffixed = |shift: u32| (&lower[..lower.len() - 1], 1u64 << shift);
    let (digits, multiple) = match lower.as_bytes().last() {
        Some(b'k') => suffixed(10),
        Some(b'm') => suffixed(20),
        Some(b'g') => suffixed(30),
        _ => (lower.as_str(), 1),
    };
    let value: u64 = digits
        .parse()
        .map_err(|_| format!("invalid size '{s}'. Use bytes, or a k / m / g suffix"))?;
    value
        .checked_mul(multiple)
        .ok_or_else(|| format!("size '{s}' does not fit in 64 bits"))
}

/// Parse a `--function-alignment` value: a byte count that is a power of two.
///
/// # Errors
///
/// Returns an error message if the value is not one.
pub fn parse_function_alignment(s: &str) -> Result<u32, String> {
    s.trim()
        .parse::<u32>()
        .ok()
        .filter(|bytes| bytes.is_power_of_two())
        .ok_or_else(|| format!("invalid function alignment '{s}'. Use bytes, a power of two"))
}

/// A knob shared by the compiling subcommands. Each one declares the subset it
/// accepts as a `&[CompileKnobOpt]`, used for both matching and help rendering.
#[derive(Clone, Copy)]
pub enum CompileKnobOpt {
    OptLevel,
    InlineThreshold,
    InlineHotCallsiteThreshold,
    InlineColdCallsiteThreshold,
    InlineGrowth,
    OptIterations,
    Specializations,
    ClosureSpecializations,
    OptThreads,
    PredictableBranchThreshold,
    ProfileSummaryCutoffHot,
    ProfileSummaryCutoffCold,
    LogLevel,
    Allocator,
    Feature,
    NoCache,
    MaxGeneratorRounds,
    NoValidate,
    NoLint,
    Lint,
    LintGenerated,
}

impl CompileKnobOpt {
    #[must_use]
    pub const fn spec(self) -> OptSpec {
        match self {
            Self::OptLevel => OptSpec {
                long: None,
                short: Some('O'),
                value: Some("<n>"),
                desc: "Optimization level: -O0, -O1, -O2, -O3, -Os\n(default: -O2; -O1 under run, serve and test)",
            },
            Self::InlineThreshold => OptSpec {
                long: Some("optimize-inline-threshold"),
                short: None,
                value: Some("<n>"),
                desc: "Override inlining threshold (max statement count per function)",
            },
            Self::InlineHotCallsiteThreshold => OptSpec {
                long: Some("optimize-inline-hot-callsite-threshold"),
                short: None,
                value: Some("<n>"),
                desc: "Override the inlining threshold at a call site the profile\nmeasured hot (default: 4x the inlining threshold)",
            },
            Self::InlineColdCallsiteThreshold => OptSpec {
                long: Some("optimize-inline-cold-callsite-threshold"),
                short: None,
                value: Some("<n>"),
                desc: "Override the inlining threshold at a call site the profile\nmeasured cold (default: a quarter of the inlining threshold)",
            },
            Self::InlineGrowth => OptSpec {
                long: Some("optimize-inline-growth"),
                short: None,
                value: Some("<pct>"),
                desc: "Override how far inlining may grow the program, in percent",
            },
            Self::OptIterations => OptSpec {
                long: Some("optimize-iterations"),
                short: None,
                value: Some("<n>"),
                desc: "Override number of fixed-point optimization iterations",
            },
            Self::Specializations => OptSpec {
                long: Some("optimize-specializations"),
                short: None,
                value: Some("<n>"),
                desc: "Override how many clones specializing a callee on constant\narguments may mint",
            },
            Self::ClosureSpecializations => OptSpec {
                long: Some("optimize-closure-specializations"),
                short: None,
                value: Some("<n>"),
                desc: "Override how many copies of a large function may be compiled for\nthe closures passed to it outside any loop; one that would need\nmore is compiled once (default: 4)",
            },
            Self::OptThreads => OptSpec {
                long: Some("optimize-threads"),
                short: None,
                value: Some("<n>"),
                desc: "Threads lowering and the optimizer run on; the output does not depend on it\n(default: the available cores, shared among the files compiled\nat once: 1 each under `wado test`)",
            },
            Self::PredictableBranchThreshold => OptSpec {
                long: Some("optimize-predictable-branch-threshold"),
                short: None,
                value: Some("<pct>"),
                desc: "The share of a branch's runs, in percent, one side must take for\nthe profile to call the other side unlikely (default: 99)",
            },
            Self::ProfileSummaryCutoffHot => OptSpec {
                long: Some("optimize-profile-summary-cutoff-hot"),
                short: None,
                value: Some("<ppm>"),
                desc: "The share of all runs, in parts per million, whose smallest count\nis the profile's hot line (default: 990000)",
            },
            Self::ProfileSummaryCutoffCold => OptSpec {
                long: Some("optimize-profile-summary-cutoff-cold"),
                short: None,
                value: Some("<ppm>"),
                desc: "The share of all runs, in parts per million, whose smallest count\nis the profile's cold line (default: 999999)",
            },
            Self::LogLevel => OptSpec {
                long: Some("log-level"),
                short: None,
                value: Some("<level>"),
                desc: "Log level: debug, info, warn, error, off (default: warn)",
            },
            Self::Allocator => OptSpec {
                long: Some("allocator"),
                short: None,
                value: Some("<mode>"),
                desc: "Allocator mode (default depends on target world):\nfreelist, debug (test; no-reuse + 0xFF poison)",
            },
            // Repeatable; prefix a flag with `no-` to disable it. The compiler
            // validates the names.
            Self::Feature => OptSpec {
                long: None,
                short: Some('f'),
                value: Some("<flag>"),
                desc: "Toggle a codegen feature flag (repeatable; prefix no- to disable):\nbranch-hinting   emit metadata.code.branch_hint entries (default: on)\ncold-paths       keep the cold_path() markers, the compiler's included (default: on)\nbare-asserts     assertion failures trap without a message (default: on at -Os)\nwide-arithmetic  native i64.mul_wide/add128/sub128 (default: on)\ncontract-checks  check the contract of a call marked vouched (default: on in the test world, at -O0 and -O1)\npgo              apply the entry's profile, pgo/default.pgo or pgo/<stem>.pgo (default: on; off under wado test --pgo)",
            },
            Self::NoCache => OptSpec {
                long: Some("no-cache"),
                short: None,
                value: None,
                desc: "Bypass all build caches: re-run Kiln generators on every invocation,\nrecompile generator wasm components from source, re-evaluate\nevery `core:eval` program, and rerun every test file that passed before.\nThe cache refreshes automatically, so this is normally unnecessary —\nit exists for benchmarking and cache-bug debugging.",
            },
            Self::MaxGeneratorRounds => OptSpec {
                long: Some("max-generator-rounds"),
                short: None,
                value: Some("<n>"),
                desc: "How many rounds of Kiln generation a build may run: each round runs\nthe clauses the last one's output reached (default: 8)",
            },
            Self::NoValidate => OptSpec {
                long: Some("no-validate"),
                short: None,
                value: None,
                desc: "Skip Wasm validation (output raw bytes even if invalid)",
            },
            // The three set one value, so the last one given wins.
            Self::NoLint => OptSpec {
                long: Some("no-lint"),
                short: None,
                value: None,
                desc: "Report no lint warnings, and skip the passes only lints need",
            },
            Self::Lint => OptSpec {
                long: Some("lint"),
                short: None,
                value: None,
                desc: "Report lint warnings in the package's own modules,\n`#![generated]` ones aside (the default; undoes --no-lint)",
            },
            Self::LintGenerated => OptSpec {
                long: Some("lint-generated"),
                short: None,
                value: None,
                desc: "Report lint warnings in `#![generated]` modules too",
            },
        }
    }
}

/// A knob shared by the subcommands that host a guest (`run` / `serve` /
/// `test`, and the runners), used for both matching and help rendering.
#[derive(Clone, Copy)]
pub enum RuntimeKnobOpt {
    Collector,
    GcHeapInitial,
    MaxMemory,
    FunctionAlignment,
    NoSpectreMitigation,
    ReportFuel,
    DenyProcess,
    ProcessRead,
    ProcessTrace,
    Net(NetOpt),
}

/// The options that state which addresses a guest may reach, used for both
/// matching and help rendering.
#[derive(Clone, Copy)]
pub enum NetOpt {
    Net,
    NoNet,
}

impl NetOpt {
    pub const ALL: &[Self] = &[Self::Net, Self::NoNet];

    #[must_use]
    pub const fn spec(self) -> OptSpec {
        match self {
            Self::Net => OptSpec {
                long: Some("net"),
                short: None,
                value: Some("<target>"),
                desc: "Let the guest reach <target> (default: public):\npublic, the internet's public addresses; all, every address;\na host name; an IP address, an IPv6 one in brackets; or a\nrange such as 10.0.0.0/8. The last three take a :port.\nRepeatable; the targets given replace the default",
            },
            Self::NoNet => OptSpec {
                long: Some("no-net"),
                short: None,
                value: None,
                desc: "Keep the guest off the network: no connection, no listening\nand no name lookup",
            },
        }
    }

    /// Apply this to what the options before it state, `None` where none does.
    ///
    /// # Errors
    ///
    /// Fails on a target that is not one, and on `--no-net` beside `--net`.
    pub fn apply(self, net: &mut Option<NetGrant>, parser: &mut Parser) -> Result<(), CliExit> {
        let given = net.as_ref().map(NetGrant::is_none);
        match (self, given) {
            (Self::Net, Some(true)) | (Self::NoNet, Some(false)) => Err(CliExit::error(
                "--no-net keeps the guest off the network, which --net grants",
            )),
            (Self::Net, None | Some(false)) => net
                .get_or_insert(NetGrant::NONE)
                .add(&require_string(parser)?)
                .map_err(|e| CliExit::error(format!("--net: {e}"))),
            (Self::NoNet, None | Some(true)) => {
                *net = Some(NetGrant::NONE);
                Ok(())
            }
        }
    }
}

impl RuntimeKnobOpt {
    pub const ALL: &[Self] = &[
        Self::Collector,
        Self::GcHeapInitial,
        Self::MaxMemory,
        Self::FunctionAlignment,
        Self::NoSpectreMitigation,
        Self::ReportFuel,
        Self::DenyProcess,
        Self::ProcessRead,
        Self::ProcessTrace,
        Self::Net(NetOpt::Net),
        Self::Net(NetOpt::NoNet),
    ];

    #[must_use]
    pub const fn spec(self) -> OptSpec {
        match self {
            Self::Collector => OptSpec {
                long: Some("collector"),
                short: None,
                value: Some("<mode>"),
                desc: "GC collector (default: copying):\ncopying, drc (deferred ref-counting), null (never collects)",
            },
            Self::GcHeapInitial => OptSpec {
                long: Some("gc-heap-initial"),
                short: None,
                value: Some("<size>"),
                desc: "GC heap a guest starts with (default: 256m)\nBytes, or a k / m / g suffix. The copying collector splits it\ninto two semi-spaces, so a program allocates through half",
            },
            Self::MaxMemory => OptSpec {
                long: Some("max-memory"),
                short: None,
                value: Some("<size>"),
                desc: "The most each of the guest's memories, its GC heap among them,\nmay grow to (default: no limit). Bytes, or a k / m / g suffix.\nThe GC heap starts no larger than it",
            },
            Self::FunctionAlignment => OptSpec {
                long: Some("function-alignment"),
                short: None,
                value: Some("<bytes>"),
                desc: "Start each compiled function at a multiple of <bytes>, a power\nof two (default: Cranelift's own, 32 on x86-64). Where an\nunchanged function lands moves a timing by a few percent, so\nan A/B of two builds holds it fixed",
            },
            Self::NoSpectreMitigation => OptSpec {
                long: Some("no-spectre-mitigation"),
                short: None,
                value: None,
                desc: "Drop the Spectre guard on each memory access wasmtime bounds-\nchecks: every access to the GC heap and to core:linear's\nLinearArray64. Such a read runs faster, and the guest may read\nhost memory under speculation. For benchmarks and for guests\nyou trust",
            },
            Self::ReportFuel => OptSpec {
                long: Some("report-fuel"),
                short: None,
                value: None,
                desc: "Meter the guest in wasmtime fuel (about one unit per Wasm\ninstruction) and report what it spent: per program (run), per\ntest (test), per request (serve, one request at a time).\nA test's core:fuel regions are reported too.\nPure computation spends the same fuel on every machine; a guest\nwaiting on I/O can loop more or less, as the host answers",
            },
            Self::DenyProcess => OptSpec {
                long: Some("deny-process"),
                short: None,
                value: None,
                desc: "Turn off core:process: the guest may not spawn a host program,\neven one confined to its own grants",
            },
            Self::ProcessRead => OptSpec {
                long: Some("process-read"),
                short: None,
                value: Some("<path>"),
                desc: "Let a child the guest spawns read and execute <path>, beyond\nthe guest's grants and the system baseline (a toolchain under\nHOME, say). Repeatable; the guest itself gains nothing.\n`[process] read` in ~/.config/wado/config.toml adds the same",
            },
            Self::ProcessTrace => OptSpec {
                long: Some("process-trace"),
                short: None,
                value: None,
                desc: "Watch each file a child the guest spawns opens, creates or\nremoves, and name each path the sandbox refused it, with the\ngrant that would allow it. Every such call waits on wado, so\nchildren run slower. Linux only",
            },
            Self::Net(opt) => opt.spec(),
        }
    }
}

/// Every knob a guest-hosting subcommand parses and forwards to the wasmtime
/// engine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuntimeKnobs {
    pub collector: Collector,
    pub gc_heap_initial_size: u64,
    /// `--max-memory`: the bytes each memory of the guest may grow to, or no
    /// limit where `None`.
    pub max_memory: Option<u64>,
    /// `--function-alignment`: the bytes each compiled function starts at a
    /// multiple of, or Cranelift's own where `None`.
    pub function_alignment: Option<u32>,
    /// `--no-spectre-mitigation`: bounds-checked accesses skip Cranelift's
    /// Spectre guard.
    pub no_spectre_mitigation: bool,
    /// `--report-fuel`: meter the guest in fuel and report what it spent.
    pub report_fuel: bool,
    /// `--deny-process` / `--process-read` / `--process-trace`: whether a
    /// guest may spawn, what its children may read beyond its grants, and
    /// whether the host watches their file calls.
    pub process: ProcessGrant,
    /// `--net` / `--no-net`, or `None` where neither is given and the default
    /// applies.
    pub net: Option<NetGrant>,
}

impl Default for RuntimeKnobs {
    fn default() -> Self {
        Self {
            collector: DEFAULT_COLLECTOR,
            gc_heap_initial_size: DEFAULT_GC_HEAP_INITIAL_SIZE,
            max_memory: None,
            function_alignment: None,
            no_spectre_mitigation: false,
            report_fuel: false,
            process: ProcessGrant::Offered {
                read: Vec::new(),
                trace: Trace::Off,
            },
            net: None,
        }
    }
}

impl RuntimeKnobs {
    /// What holds the guest of this command line to its network grant.
    #[must_use]
    pub fn net_policy(&self) -> NetPolicy {
        NetPolicy::new(self.net.clone().unwrap_or_default(), GrantedBy::Options)
    }

    /// Apply a matched [`RuntimeKnobOpt`], consuming its value from the parser.
    pub fn apply(&mut self, opt: RuntimeKnobOpt, parser: &mut Parser) -> Result<(), CliExit> {
        match opt {
            RuntimeKnobOpt::Collector => {
                self.collector =
                    parse_collector(&require_string(parser)?).map_err(CliExit::error)?;
            }
            RuntimeKnobOpt::GcHeapInitial => {
                self.gc_heap_initial_size = parse_size_of(opt, parser)?;
            }
            RuntimeKnobOpt::MaxMemory => {
                self.max_memory = Some(parse_size_of(opt, parser)?);
            }
            RuntimeKnobOpt::FunctionAlignment => {
                self.function_alignment = Some(
                    parse_function_alignment(&require_string(parser)?).map_err(CliExit::error)?,
                );
            }
            RuntimeKnobOpt::NoSpectreMitigation => self.no_spectre_mitigation = true,
            RuntimeKnobOpt::ReportFuel => self.report_fuel = true,
            RuntimeKnobOpt::DenyProcess => match &self.process {
                ProcessGrant::Offered {
                    read,
                    trace: Trace::Off,
                } if read.is_empty() => {
                    self.process = ProcessGrant::Denied;
                }
                ProcessGrant::Offered { .. } => return Err(child_knob_with_deny()),
                ProcessGrant::Denied => {}
            },
            RuntimeKnobOpt::ProcessRead => {
                let path = require_string(parser)?;
                let ProcessGrant::Offered { read, .. } = &mut self.process else {
                    return Err(child_knob_with_deny());
                };
                // Resolved here, so a symlink the child would follow names the
                // tree the rule opens, and a typo fails before the guest runs.
                #[expect(
                    clippy::disallowed_methods,
                    reason = "the sandbox judges a path where its links lead"
                )]
                read.push(
                    std::fs::canonicalize(&path)
                        .map_err(|e| CliExit::error(format!("--process-read {path}: {e}")))?,
                );
            }
            RuntimeKnobOpt::ProcessTrace => {
                let ProcessGrant::Offered { trace, .. } = &mut self.process else {
                    return Err(child_knob_with_deny());
                };
                *trace = Trace::Files;
            }
            RuntimeKnobOpt::Net(opt) => opt.apply(&mut self.net, parser)?,
        }
        Ok(())
    }

    /// These knobs as flags, which [`Self::apply`] reads back into them in
    /// another process, such as a runner `wado test` hands its tests to.
    #[must_use]
    pub fn args(&self) -> Vec<OsString> {
        let flag = |opt: RuntimeKnobOpt| OsString::from(opt.spec().flag());
        let mut args = vec![
            flag(RuntimeKnobOpt::Collector),
            collector_name(self.collector).into(),
            flag(RuntimeKnobOpt::GcHeapInitial),
            self.gc_heap_initial_size.to_string().into(),
        ];
        if let Some(bytes) = self.max_memory {
            args.extend([flag(RuntimeKnobOpt::MaxMemory), bytes.to_string().into()]);
        }
        if let Some(bytes) = self.function_alignment {
            args.extend([
                flag(RuntimeKnobOpt::FunctionAlignment),
                bytes.to_string().into(),
            ]);
        }
        if self.no_spectre_mitigation {
            args.push(flag(RuntimeKnobOpt::NoSpectreMitigation));
        }
        if self.report_fuel {
            args.push(flag(RuntimeKnobOpt::ReportFuel));
        }
        match &self.process {
            ProcessGrant::Denied => args.push(flag(RuntimeKnobOpt::DenyProcess)),
            ProcessGrant::Offered { read, trace } => {
                for path in read {
                    args.extend([flag(RuntimeKnobOpt::ProcessRead), path.into()]);
                }
                match trace {
                    Trace::Off => {}
                    Trace::Files => args.push(flag(RuntimeKnobOpt::ProcessTrace)),
                }
            }
        }
        if let Some(net) = &self.net {
            if net.is_none() {
                args.push(flag(RuntimeKnobOpt::Net(NetOpt::NoNet)));
            }
            for target in net.targets() {
                args.extend([flag(RuntimeKnobOpt::Net(NetOpt::Net)), target.into()]);
            }
        }
        args
    }
}

/// The size the value of `opt` names, or an error naming `opt`, which takes
/// one of several sizes.
fn parse_size_of(opt: RuntimeKnobOpt, parser: &mut Parser) -> Result<u64, CliExit> {
    let long = opt.spec().long.expect("a size knob has a long name");
    parse_size(&require_string(parser)?).map_err(|e| CliExit::error(format!("--{long}: {e}")))
}

fn child_knob_with_deny() -> CliExit {
    CliExit::error(
        "--process-read and --process-trace act on a spawned child, which --deny-process forbids",
    )
}

/// A knob shared by the subcommands that compile, for how the `wado` process
/// itself runs, used for both matching and help rendering.
#[derive(Clone, Copy)]
pub enum HostKnobOpt {
    RetainMemory,
    NoRetainMemory,
}

impl HostKnobOpt {
    pub const ALL: &[Self] = &[Self::RetainMemory, Self::NoRetainMemory];

    #[must_use]
    pub const fn spec(self) -> OptSpec {
        match self {
            // The two set one value, so the last one given wins.
            Self::RetainMemory => OptSpec {
                long: Some("retain-memory"),
                short: None,
                value: None,
                desc: "Keep the memory wado frees for reuse instead of returning it to\nthe OS, which saves a compile rebuilding it (default: on, but\noff under serve, whose resident set would stay at its peak, and\nunder test where memory is short for the files compiling at once).\nA build without the mimalloc feature ignores it",
            },
            Self::NoRetainMemory => OptSpec {
                long: Some("no-retain-memory"),
                short: None,
                value: None,
                desc: "Return the memory wado frees to the OS (undoes --retain-memory)",
            },
        }
    }
}

/// A knob shared by the subcommands that compile, for whoever develops the
/// compiler, used for both matching and help rendering. Each names the compiler
/// in its prefix, so nobody writing a program takes it for theirs.
#[derive(Clone, Copy)]
pub enum DeveloperKnobOpt {
    Trace,
    ListOptimizerPasses,
    SkipOptimizerPass,
    DumpBeforeOptimizerPass,
    DumpAfterOptimizerPass,
}

impl DeveloperKnobOpt {
    pub const ALL: &[Self] = &[
        Self::Trace,
        Self::ListOptimizerPasses,
        Self::SkipOptimizerPass,
        Self::DumpBeforeOptimizerPass,
        Self::DumpAfterOptimizerPass,
    ];

    #[must_use]
    pub const fn spec(self) -> OptSpec {
        match self {
            Self::Trace => OptSpec {
                long: Some("compiler-trace"),
                short: None,
                value: Some("<target>"),
                desc: "Print what a pass decided; '*' for every target",
            },
            Self::ListOptimizerPasses => OptSpec {
                long: Some("compiler-list-optimizer-passes"),
                short: None,
                value: None,
                desc: "Print each pass as it runs",
            },
            Self::SkipOptimizerPass => OptSpec {
                long: Some("compiler-skip-optimizer-pass"),
                short: None,
                value: Some("<name>"),
                desc: "Skip a pass, or its nth run as <name>@<n>",
            },
            Self::DumpBeforeOptimizerPass => OptSpec {
                long: Some("compiler-dump-before-optimizer-pass"),
                short: None,
                value: Some("<name>"),
                desc: "Print the IR before a pass",
            },
            Self::DumpAfterOptimizerPass => OptSpec {
                long: Some("compiler-dump-after-optimizer-pass"),
                short: None,
                value: Some("<name>"),
                desc: "Print the IR after a pass",
            },
        }
    }
}

/// A knob shared by the subcommands that read the dependency graph, for what
/// the run may change and reach, used for both matching and help rendering.
#[derive(Clone, Copy)]
pub enum GraphKnobOpt {
    Locked,
    Offline,
    Frozen,
}

impl GraphKnobOpt {
    pub const ALL: &[Self] = &[Self::Locked, Self::Offline, Self::Frozen];

    #[must_use]
    pub const fn spec(self) -> OptSpec {
        match self {
            Self::Locked => OptSpec {
                long: Some("locked"),
                short: None,
                value: None,
                desc: "Fail where the run would change wado.lock: a pin to add or move,\nor a lock to migrate or write afresh",
            },
            Self::Offline => OptSpec {
                long: Some("offline"),
                short: None,
                value: None,
                desc: "Reach no network: resolve from wado.lock and the cache, and fail\nwhere a dependency is not there",
            },
            Self::Frozen => OptSpec {
                long: Some("frozen"),
                short: None,
                value: None,
                desc: "--locked and --offline together",
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apply_runtime(opts: &[RuntimeKnobOpt]) -> Result<RuntimeKnobs, String> {
        let mut knobs = RuntimeKnobs::default();
        for &opt in opts {
            knobs
                .apply(opt, &mut Parser::from_args::<[&str; 0]>([]))
                .map_err(|e| e.message)?;
        }
        Ok(knobs)
    }

    /// What [`RuntimeKnobs::apply`] makes of `args`, each a knob.
    fn read_runtime(args: Vec<OsString>) -> RuntimeKnobs {
        let mut parser = Parser::from_args(args);
        let mut knobs = RuntimeKnobs::default();
        while let Some(arg) = parser.next().unwrap() {
            let opt = match_opt(&arg, RuntimeKnobOpt::ALL, |o| o.spec()).unwrap();
            knobs.apply(opt, &mut parser).unwrap();
        }
        knobs
    }

    #[test]
    #[expect(
        clippy::disallowed_methods,
        reason = "`--process-read` keeps a path where its links lead"
    )]
    fn knobs_spelled_as_args_read_back_as_themselves() {
        let read = std::env::temp_dir().canonicalize().unwrap();
        for knobs in [
            RuntimeKnobs::default(),
            RuntimeKnobs {
                collector: Collector::DeferredReferenceCounting,
                gc_heap_initial_size: 3 << 20,
                max_memory: Some(5 << 30),
                function_alignment: Some(64),
                no_spectre_mitigation: true,
                report_fuel: true,
                process: ProcessGrant::Offered {
                    read: vec![read],
                    trace: Trace::Files,
                },
                net: Some(NetGrant::of(&["public", "[::1]:80"]).unwrap()),
            },
            RuntimeKnobs {
                collector: Collector::Null,
                process: ProcessGrant::Denied,
                net: Some(NetGrant::NONE),
                ..RuntimeKnobs::default()
            },
        ] {
            assert_eq!(read_runtime(knobs.args()), knobs);
        }
    }

    #[test]
    fn deny_process_refuses_a_trace_in_either_order() {
        use RuntimeKnobOpt::{DenyProcess, ProcessTrace};
        for opts in [[DenyProcess, ProcessTrace], [ProcessTrace, DenyProcess]] {
            let err = apply_runtime(&opts).unwrap_err();
            assert!(err.contains("--deny-process forbids"), "{err}");
        }
    }

    fn apply_net(args: &[&str]) -> Result<Option<NetGrant>, String> {
        let mut parser = Parser::from_args(args);
        let mut net = None;
        while let Some(arg) = parser.next().unwrap() {
            let opt = match_opt(&arg, NetOpt::ALL, |o| o.spec()).unwrap();
            opt.apply(&mut net, &mut parser).map_err(|e| e.message)?;
        }
        Ok(net)
    }

    #[test]
    fn net_targets_replace_the_default_and_no_net_excludes_them() {
        assert_eq!(apply_net(&[]), Ok(None));
        assert_eq!(apply_net(&["--no-net"]), Ok(Some(NetGrant::NONE)));
        assert_eq!(
            apply_net(&["--net", "public", "--net", "localhost"]),
            Ok(Some(NetGrant::of(&["public", "localhost"]).unwrap()))
        );
        for args in [["--no-net", "--net", "all"], ["--net", "all", "--no-net"]] {
            let err = apply_net(&args).unwrap_err();
            assert!(err.contains("--no-net keeps"), "{err}");
        }
        assert!(apply_net(&["--net", ""]).is_err());
    }

    /// Drive `parse_opt_level_arg` the way the parse loop does: the parser sits
    /// just past the matched `-O`.
    fn parse_opt_level(args: &[&str]) -> Result<OptLevel, String> {
        let mut parser = Parser::from_args(args);
        parser.next().unwrap().unwrap();
        parse_opt_level_arg(&mut parser).map_err(|e| e.message)
    }

    #[test]
    fn every_level_is_spelled_out() {
        for (arg, expected) in [
            ("-O0", OptLevel::O0),
            ("-O1", OptLevel::O1),
            ("-O2", OptLevel::O2),
            ("-O3", OptLevel::O3),
            ("-Os", OptLevel::Os),
        ] {
            assert_eq!(parse_opt_level(&[arg]), Ok(expected), "failed for {arg}");
        }
    }

    #[test]
    fn a_bare_dash_o_is_rejected() {
        let err = parse_opt_level(&["-O", "input.wado"]).unwrap_err();
        assert!(err.contains("requires a level"), "{err}");
    }

    #[test]
    fn a_bare_dash_o_does_not_swallow_the_input_file() {
        let mut parser = Parser::from_args(["-O", "input.wado"]);
        parser.next().unwrap().unwrap();
        assert!(parse_opt_level_arg(&mut parser).is_err());
        assert_eq!(parser.value().unwrap(), "input.wado");
    }

    #[test]
    fn an_unknown_level_is_rejected() {
        let err = parse_opt_level(&["-O9"]).unwrap_err();
        assert!(err.contains("unknown optimization level '-O9'"), "{err}");
    }

    #[test]
    fn an_option_is_spelled_by_its_long_name_where_it_has_one() {
        assert_eq!(CompileKnobOpt::Allocator.spec().flag(), "--allocator");
        assert_eq!(CompileKnobOpt::Feature.spec().flag(), "-f");
        assert_eq!(DEFINE_SPEC.flag(), "--define");
    }
}
