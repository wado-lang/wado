//! EMI (equivalence modulo inputs) harness for the optimizer: [`calibrate_corpus`]
//! keeps the sources an injected `builtin::black_box(false)` guard leaves
//! alone, [`mutate_corpus`] reports the ones a [`Payload`] behind it moves, and
//! [`profile_corpus`] the ones a profile moves.
//!
//! The material comes from every [`Root`] in [`ROOTS`]: the e2e fixtures, the
//! stdlib modules that carry `test` blocks, the `example/` programs, and the
//! `test` blocks of some packages and of `benchmark/`. Each guard is written in
//! every [`Shape`], so a dead region is compiled as a branch and as a loop.
//!
//! The design and what is left to build are in
//! [WEP: Compiler Fuzzing](../../docs/wep-2026-08-19-compiler-fuzzing.md).
//!
//! ```sh
//! cargo test --workspace --test emi -- --ignored --nocapture
//! ```
//!
//! Knobs: `WADO_EMI_JOBS`, `WADO_EMI_FILTER`, `WADO_EMI_ROOTS`,
//! `WADO_EMI_LEVELS`, `WADO_EMI_SHARD` (`k/n`), `WADO_EMI_LIMIT`,
//! `WADO_EMI_OUT`, `WADO_EMI_PROFILES`.

use wado_compiler_tests as common;

use common::repository_root;
use rand::rngs::ChaCha12Rng;
use rand::{RngExt, SeedableRng};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use wado_compiler::ast::{
    AssignTarget, AstVisitor, Block, Condition, ConditionElement, Expr, Function, Item, MatchExpr,
    Module, Param, Pattern, SelfKind, Stmt, walk_block, walk_expr, walk_function, walk_item,
    walk_stmt,
};
use wado_compiler::coverage::{Coverage, CoverageScope, read_from_component};
use wado_compiler::hashmap::{IndexMap, IndexSet};
use wado_compiler::trace::parse_env_list;
use wado_compiler::{CompilerOptions, OptLevel, TestSelection, pgo};

/// The levels both stages compare a mutant against its own baseline at. Each
/// answers only for the pipeline it runs, and `O2` is what a release build and
/// `wado test` run.
const OPT_LEVELS: [OptLevel; 5] = [
    OptLevel::O0,
    OptLevel::O1,
    OptLevel::O2,
    OptLevel::Os,
    OptLevel::O3,
];

/// What a selection knob was set to, or `None` if it says nothing. A workflow
/// input left blank arrives as an empty string, which selects everything.
fn selection(variable: &str) -> Option<String> {
    std::env::var(variable)
        .ok()
        .filter(|spec| !spec.trim().is_empty())
}

/// The entries of `table` a comma-separated `spec` names, in the order it names
/// them. A name no entry answers to is a typo, and stops the run.
fn selected<T: Copy>(
    spec: &str,
    table: &[T],
    named: impl Fn(T) -> &'static str,
    kind: &str,
) -> Vec<T> {
    let wanted = parse_env_list(Some(spec));
    assert!(!wanted.is_empty(), "`{spec}` names no {kind}");
    wanted
        .iter()
        .map(|wanted| {
            table
                .iter()
                .copied()
                .find(|entry| named(*entry) == wanted)
                .unwrap_or_else(|| panic!("`{wanted}` is no {kind}"))
        })
        .collect()
}

/// The levels `WADO_EMI_LEVELS` selects by name, all of them by default. A run
/// with a time budget trades levels for corpus.
fn levels() -> Vec<OptLevel> {
    let Some(spec) = selection("WADO_EMI_LEVELS") else {
        return OPT_LEVELS.to_vec();
    };
    selected(
        &spec,
        &OPT_LEVELS,
        common::opt_level_name,
        "optimization level",
    )
}

/// The knobs a stage reads, parsed before the campaign silences panics, so a
/// malformed one stops the run with its message rather than inside a worker.
struct Knobs {
    levels: Vec<OptLevel>,
    random_profiles: u64,
}

impl Knobs {
    fn read() -> Self {
        Self {
            levels: levels(),
            random_profiles: random_profiles(),
        }
    }
}

// ---------------------------------------------------------------------------
// Guard
// ---------------------------------------------------------------------------

/// The control flow a guard wraps its payload in. Both are unreachable at run
/// time and compiled all the same, and only the loop reaches the loop passes.
struct Shape {
    /// The keyword that opens the guard, and the shape's name in a report.
    keyword: &'static str,
}

static SHAPES: [Shape; 2] = [Shape { keyword: "if" }, Shape { keyword: "while" }];

impl Shape {
    /// Wrap `payload` in a guard the compiler cannot decide.
    ///
    /// Single-line by construction: an injection must not move the code after
    /// it, or every source that reports a line of its own would drop out of
    /// the corpus.
    fn guard(&self, payload: &str) -> String {
        format!(
            "{} builtin::black_box(false) {{ {payload} }} ",
            self.keyword
        )
    }
}

// ---------------------------------------------------------------------------
// Corpus
// ---------------------------------------------------------------------------

/// Where the campaign draws its material from.
///
/// A root supplies what a `.wado` file does not state about itself: which files
/// under it are programs, and how one is run.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Root {
    /// The e2e fixtures — one file, one program, `__DATA__` carrying the spec.
    Fixtures,
    /// The standard library, whose `test` blocks are the observable output.
    Stdlib,
    /// The examples: CLI programs observed through stdout. Only the top-level
    /// files; the directories under it are packages.
    Example,
    /// A tree, by its directory: the `test` blocks of its sources, each
    /// compiled in the package its `wado.toml` files put it in.
    Tree(&'static str),
    /// The benchmarks, a tree whose `test "fuel"` blocks are left out: each is
    /// sized for measuring at `-O2`, and reads fuel through a host this
    /// harness does not provide.
    Benchmark,
}

/// The packages are the ones whose code shapes are worth their compile time
/// every night. The rest cost far more for what they add: Gale's and Loam's
/// generated code, Grog through Gale, and `SurfaceDom`'s tests. The
/// benchmarks reach Gale's generated code too, but one parser each.
const ROOTS: [Root; 7] = [
    Root::Fixtures,
    Root::Stdlib,
    Root::Example,
    Root::Tree("package-cm-catalog"),
    Root::Tree("package-jade"),
    Root::Tree("package-marl"),
    Root::Benchmark,
];

impl Root {
    fn name(self) -> &'static str {
        match self {
            Root::Fixtures => "fixtures",
            Root::Stdlib => "stdlib",
            Root::Example => "example",
            Root::Tree(dir) => dir,
            Root::Benchmark => "benchmark",
        }
    }

    /// The root's directory, relative to the repository root — which is also
    /// the prefix every name under it carries.
    fn rel_dir(self) -> &'static str {
        match self {
            Root::Fixtures => "wado-compiler/tests/fixtures",
            Root::Stdlib => "wado-compiler/lib",
            Root::Example => "example",
            Root::Tree(dir) => dir,
            Root::Benchmark => "benchmark",
        }
    }

    /// The `test` blocks a compile here keeps.
    fn test_selection(self) -> TestSelection {
        let skipped = match self {
            Root::Benchmark => vec!["fuel".to_string()],
            Root::Fixtures | Root::Stdlib | Root::Example | Root::Tree(_) => Vec::new(),
        };
        TestSelection {
            skipped,
            ..TestSelection::default()
        }
    }

    /// What a profile measures here: the package and its dependencies, and the
    /// standard library only where it is the code under test. A profile
    /// naming a `core:` module rebuilds the stdlib snapshot for each compile.
    fn coverage_scope(self) -> CoverageScope {
        CoverageScope {
            include_deps: true,
            stdlib: self == Root::Stdlib,
        }
    }

    fn dir(self) -> PathBuf {
        repository_root().join(self.rel_dir())
    }

    /// The fixtures and the examples are flat; the rest are trees.
    fn is_recursive(self) -> bool {
        !matches!(self, Root::Fixtures | Root::Example)
    }

    /// Whether a source here is compiled in the package its `wado.toml` puts it
    /// in, rather than on its own.
    fn reads_manifests(self) -> bool {
        matches!(self, Root::Tree(_) | Root::Benchmark)
    }

    /// How a source here runs when it carries no `__DATA__` section.
    ///
    /// An example is a `wasi:cli/command` program — the world it declares
    /// `export fn run()` for. Everything else is run under the test world, the
    /// e2e harness's default.
    fn default_spec(self) -> Spec {
        Spec {
            test_world: self != Root::Example,
            allocator: "debug".to_string(),
            root: self,
        }
    }

    /// Can an injection into this file be observed at all? Only what the world
    /// enters can move an output, and a library it cannot enter is not material.
    ///
    /// A fixture is a program by construction. A stdlib module or an example
    /// with neither a `test` block nor `export fn run` would fail its baseline
    /// compile, landing in the report where a regression belongs.
    fn is_subject(self, path: &Path) -> bool {
        if self == Root::Fixtures {
            return true;
        }
        let source = std::fs::read_to_string(path)
            .unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
        let Ok(spec) = Spec::parse(self, &source) else {
            // A `__DATA__` key the harness does not understand is an exclusion
            // to report, not material to hide.
            return true;
        };
        let items = wado_compiler::parse(&source).ast.items;
        let selection = self.test_selection();
        items.iter().any(|item| {
            if spec.test_world {
                matches!(item, Item::Test(test) if !selection.skips(test.name.as_deref()))
            } else {
                matches!(item, Item::Function(f) if f.is_export && f.name == "run")
            }
        })
    }
}

/// One program in the corpus.
struct Source {
    path: PathBuf,
    root: Root,
    /// The guard shapes this source is an oracle for, as `corpus.txt` records
    /// them. Before calibration has ruled, every shape is a candidate.
    shapes: Vec<&'static Shape>,
}

impl Source {
    fn new(root: Root, path: PathBuf) -> Self {
        Self {
            path,
            root,
            shapes: SHAPES.iter().collect(),
        }
    }

    /// The corpus identity: the path relative to the repository root. A bare
    /// file name would not do — `json_test.wado` names two programs.
    fn name(&self) -> String {
        self.path
            .strip_prefix(repository_root())
            .expect("a corpus path is under the repository root")
            .to_string_lossy()
            .to_string()
    }

    /// Recover a source from the name [`Source::name`] wrote.
    fn from_name(name: &str) -> Self {
        let root = ROOTS
            .into_iter()
            .find(|root| Path::new(name).starts_with(root.rel_dir()))
            .unwrap_or_else(|| panic!("`{name}` is under no corpus root"));
        Self::new(root, repository_root().join(name))
    }

    /// The shapes named in a `corpus.txt` column, `if,while`.
    fn with_shapes(mut self, spec: &str) -> Self {
        let table: Vec<&'static Shape> = SHAPES.iter().collect();
        self.shapes = selected(spec, &table, |shape| shape.keyword, "guard shape");
        self
    }
}

/// Is this `__DATA__` key one the harness understands?
///
/// `test` and `allocator` select the world and the allocator. Every other
/// understood key states an expectation, which the baseline run supersedes: EMI
/// compares a mutant against the program it came from, not against the source's
/// recorded output. An unlisted key either feeds the runner an input the
/// comparison does not reproduce (a request, a preopen, stdin, a compile-time
/// parameter), says the program is never run (`compile_only`), or was added
/// after this list was written. Each leaves the source out of the corpus rather
/// than running it with the input silently missing.
fn key_is_understood(key: &str) -> bool {
    matches!(
        key,
        "test"
            | "allocator"
            | "stdout"
            | "stdout_contains"
            | "stderr"
            | "stderr_contains"
            | "trapped"
            | "exit_code"
            | "skip_os"
            | "warnings_contains"
            | "warnings_not_contains"
            | "wat_lines"
            | "wir_scope"
            | "remarks"
    ) || key.starts_with("wir_expect:")
        || key.starts_with("wir_not_expect:")
}

/// How a source must be compiled and run.
struct Spec {
    test_world: bool,
    allocator: String,
    /// What the source is compiled under: its package, and the tests left out.
    root: Root,
}

impl Spec {
    /// A source with no `__DATA__` section runs the way its root says.
    fn parse(root: Root, source: &str) -> Result<Self, Excluded> {
        let Some(data) = wado_host::fixture::data_section(source) else {
            return Ok(root.default_spec());
        };
        let value: serde_json::Value =
            serde_json::from_str(data).map_err(|e| Excluded::MalformedData(e.to_string()))?;
        let object = value
            .as_object()
            .ok_or_else(|| Excluded::MalformedData("__DATA__ is not an object".to_string()))?;
        for key in object.keys() {
            if !key_is_understood(key) {
                return Err(Excluded::UnsupportedDataKey(key.clone()));
            }
        }
        // A list names allocators that must each give the recorded output, so
        // any one of them is a baseline a mutant can be compared against.
        let allocator = match object.get("allocator") {
            None => "debug",
            Some(serde_json::Value::String(one)) => one,
            Some(serde_json::Value::Array(many)) => many
                .first()
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| {
                    Excluded::MalformedData(
                        "`allocator` list does not start with a name".to_string(),
                    )
                })?,
            Some(other) => {
                return Err(Excluded::MalformedData(format!(
                    "`allocator` is {other}, not a name or a list of names"
                )));
            }
        };
        Ok(Self {
            test_world: object.contains_key("test"),
            allocator: allocator.to_string(),
            root,
        })
    }

    fn compiler_options(&self, opt_level: OptLevel) -> CompilerOptions {
        CompilerOptions {
            opt_level,
            target_world: self.test_world.then(|| "test".to_string()),
            allocator: Some(self.allocator.clone()),
            test_selection: self.root.test_selection(),
            ..Default::default()
        }
    }
}

/// Why a source cannot serve as an EMI oracle.
#[derive(Debug)]
enum Excluded {
    MalformedData(String),
    UnsupportedDataKey(String),
    Todo,
    FormatFailed(String),
    NoInjectionSite,
    /// Nothing in scope at any site, so no payload has anything to name.
    NoBindingInScope,
    BaselineCompileFailed {
        level: OptLevel,
        detail: String,
    },
    BaselineUnhealthy {
        level: OptLevel,
        detail: String,
    },
    BaselineOutOfBudget {
        level: OptLevel,
        detail: String,
    },
    GuardRejected {
        level: OptLevel,
        detail: String,
    },
    /// The empty guard moved the program's output — the source observes
    /// something an injection perturbs, so a real mutation could not be told
    /// apart from that.
    GuardChangedOutput {
        level: OptLevel,
        detail: String,
    },
    /// The empty guard made the program trap or a test fail, or stop doing
    /// so. Kept apart from a changed text, which a source that prints its own
    /// source or positions explains: this one is a trap to read.
    GuardTrapped {
        level: OptLevel,
        detail: String,
    },
    /// The guard's own cost pushed the run past the harness's budget.
    GuardOutOfBudget {
        level: OptLevel,
        detail: String,
    },
    /// The source's own output moves between runs, so no mutant can be
    /// compared against it.
    Nondeterministic {
        level: OptLevel,
        detail: String,
    },
    /// Not an exclusion but a finding: an unreachable guard crashed the
    /// compiler or the runtime. The campaign reports these separately and
    /// fails on them.
    GuardCrashed {
        level: OptLevel,
        detail: String,
    },
    /// A profile's counts come from the probes only the test world carries.
    NotTestWorld,
    /// The instrumented compile or its run failed, so no plan keys a profile.
    MeasureFailed(String),
    /// The tests enter no function the root measures, so a profile has
    /// nothing to judge.
    NothingProfiled,
    /// The findings of the profile stage: a profile moved the output, the trap
    /// or test verdict, or made the compile fail or crash.
    ProfileChangedOutput {
        level: OptLevel,
        detail: String,
    },
    ProfileTrapped {
        level: OptLevel,
        detail: String,
    },
    ProfileCrashed {
        level: OptLevel,
        detail: String,
    },
    /// A profile moves what a program costs, so it may push a run past the
    /// harness's budget without computing anything else.
    ProfileOutOfBudget {
        level: OptLevel,
        detail: String,
    },
}

impl Excluded {
    /// Bucket name for the grouped report.
    fn kind(&self) -> &'static str {
        match self {
            Excluded::MalformedData(_) => "malformed __DATA__",
            Excluded::UnsupportedDataKey(_) => "unsupported __DATA__ key",
            Excluded::Todo => "TODO module",
            Excluded::FormatFailed(_) => "formatter rejected the source",
            Excluded::NoInjectionSite => "no injection site",
            Excluded::NoBindingInScope => "no binding in scope",
            Excluded::BaselineCompileFailed { .. } => "baseline failed to compile",
            Excluded::BaselineUnhealthy { .. } => "baseline did not pass",
            Excluded::BaselineOutOfBudget { .. } => "baseline ran out of budget",
            Excluded::GuardRejected { .. } => "guard failed to compile",
            Excluded::GuardChangedOutput { .. } => "guard changed the output",
            Excluded::GuardTrapped { .. } => "guard changed whether it traps",
            Excluded::GuardOutOfBudget { .. } => "guard ran out of budget",
            Excluded::Nondeterministic { .. } => "source is nondeterministic",
            Excluded::GuardCrashed { .. } => "guard crashed the compiler",
            Excluded::NotTestWorld => "not run under the test world",
            Excluded::MeasureFailed(_) => "its tests could not be measured",
            Excluded::NothingProfiled => "its tests enter no measured function",
            Excluded::ProfileChangedOutput { .. } => "profile changed the output",
            Excluded::ProfileTrapped { .. } => "profile changed whether it traps",
            Excluded::ProfileCrashed { .. } => "profile crashed the compiler",
            Excluded::ProfileOutOfBudget { .. } => "profile ran out of budget",
        }
    }

    fn detail(&self) -> String {
        match self {
            Excluded::MalformedData(d) | Excluded::FormatFailed(d) | Excluded::MeasureFailed(d) => {
                d.clone()
            }
            Excluded::UnsupportedDataKey(k) => k.clone(),
            Excluded::Todo
            | Excluded::NoInjectionSite
            | Excluded::NoBindingInScope
            | Excluded::NotTestWorld
            | Excluded::NothingProfiled => String::new(),
            Excluded::BaselineCompileFailed { level, detail }
            | Excluded::BaselineUnhealthy { level, detail }
            | Excluded::BaselineOutOfBudget { level, detail }
            | Excluded::GuardRejected { level, detail }
            | Excluded::GuardChangedOutput { level, detail }
            | Excluded::GuardTrapped { level, detail }
            | Excluded::GuardOutOfBudget { level, detail }
            | Excluded::Nondeterministic { level, detail }
            | Excluded::GuardCrashed { level, detail }
            | Excluded::ProfileChangedOutput { level, detail }
            | Excluded::ProfileTrapped { level, detail }
            | Excluded::ProfileCrashed { level, detail }
            | Excluded::ProfileOutOfBudget { level, detail } => {
                format!("[{}] {detail}", common::opt_level_name(*level))
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Injection sites
// ---------------------------------------------------------------------------

/// A position a guard may be inserted at, and what stands there.
#[derive(Clone, Default)]
struct Site {
    offset: usize,
    kind: &'static str,
    /// The bindings in scope here a payload may write to.
    mutables: Vec<String>,
    /// The bindings in scope here a payload may read: all of them, but for a
    /// [`Self::swapped`] name a closure would capture.
    readables: Vec<String>,
    /// The names the body's element swaps read. `[c[i], c[j]] = [c[j], c[i]]`
    /// is `c.index_swap(i, j)` only where the body references and captures none
    /// of them, so a payload doing either would select another program.
    swapped: IndexSet<String>,
    /// Whether `self` names a method's receiver here.
    receiver: bool,
    /// The bindings in scope here a closure would capture, empty outside one.
    captures: Vec<String>,
}

/// A binding a payload may name, and whether it may be assigned to.
#[derive(Clone)]
struct Binding {
    name: String,
    is_mut: bool,
}

fn stmt_kind(stmt: &Stmt) -> &'static str {
    match stmt {
        Stmt::Let(_) => "let",
        Stmt::Expr(_) => "expr",
        Stmt::Return(_) => "return",
        Stmt::TaskReturn(_) => "task-return",
        Stmt::If(_) => "if",
        Stmt::While(_) => "while",
        Stmt::For(_) => "for",
        Stmt::ForOf(_) => "for-of",
        Stmt::Loop(_) => "loop",
        Stmt::Match(_) => "match",
        Stmt::Break(_) => "break",
        Stmt::Continue(_) => "continue",
        Stmt::Assert(_) => "assert",
        Stmt::LabeledBlock(_) => "labeled-block",
        Stmt::Item(_) => "item",
        Stmt::Error(_) => "error",
    }
}

/// Collects the positions at which a guard may be inserted.
///
/// A site is the start of a statement inside a function or `test` body. Only
/// positions *before* a statement qualify: the end of a block may be the
/// block's value, and a guard there would change it. Bodies are the only place
/// collected — a guard in a global initializer or another compile-time context
/// stops it being constant, which is a compile error rather than a mutant.
struct SiteCollector {
    sites: Vec<Site>,
    body_depth: u32,
    /// Bindings per open block, innermost last.
    scopes: Vec<Vec<Binding>>,
    /// Where the innermost body's own scopes start. Below it stands a closure
    /// capture: readable, but not assignable.
    capture_floor: usize,
    /// Whether the innermost function body is a method's. A closure keeps it.
    receiver: bool,
    /// [`Site::swapped`] of the innermost function body, so far.
    swapped: IndexSet<String>,
}

/// The names an expression reads.
struct Names<'a>(&'a mut IndexSet<String>);

impl AstVisitor<'_> for Names<'_> {
    fn visit_expr(&mut self, expr: &Expr) {
        if let Expr::Ident(ident) = expr {
            self.0.insert(ident.name.clone());
        }
        walk_expr(self, expr);
    }
}

impl SiteCollector {
    fn collect(module: &Module) -> Vec<Site> {
        let mut collector = Self {
            sites: Vec::new(),
            body_depth: 0,
            scopes: Vec::new(),
            capture_floor: 0,
            receiver: false,
            swapped: IndexSet::default(),
        };
        for item in &module.items {
            collector.visit_item(item);
        }
        collector.sites.sort_by_key(|site| site.offset);
        collector.sites.dedup_by_key(|site| site.offset);
        collector.sites
    }

    /// The bindings in scope, a shadowed name answered for by the one that
    /// shadows it: an outer `let mut` an inner `let` shadows is not assignable
    /// through that name.
    fn visible(&self) -> IndexMap<&str, (usize, bool)> {
        let mut visible = IndexMap::default();
        for (depth, scope) in self.scopes.iter().enumerate() {
            for binding in scope {
                visible.insert(binding.name.as_str(), (depth, binding.is_mut));
            }
        }
        visible
    }

    fn visible_mutables(&self) -> Vec<String> {
        self.visible()
            .iter()
            .filter(|(_, (depth, is_mut))| *is_mut && *depth >= self.capture_floor)
            .map(|(name, _)| (*name).to_string())
            .collect()
    }

    fn visible_captures(&self) -> Vec<String> {
        self.visible()
            .iter()
            .filter(|(_, (depth, _))| *depth < self.capture_floor)
            .map(|(name, _)| (*name).to_string())
            .collect()
    }

    fn visible_readables(&self) -> Vec<String> {
        self.visible()
            .keys()
            .map(|name| (*name).to_string())
            .collect()
    }

    /// Enter a function or `test` body with its own scope stack, seeded with
    /// its parameters, so a nested body does not inherit bindings it cannot
    /// name.
    fn in_body(&mut self, params: Vec<Binding>, receiver: bool, walk: impl FnOnce(&mut Self)) {
        self.body_depth += 1;
        let outer = std::mem::take(&mut self.scopes);
        let floor = std::mem::replace(&mut self.capture_floor, 0);
        let outer_receiver = std::mem::replace(&mut self.receiver, receiver);
        let outer_swapped = std::mem::take(&mut self.swapped);
        let first_site = self.sites.len();
        self.scopes.push(params);
        walk(self);
        let swapped = std::mem::replace(&mut self.swapped, outer_swapped);
        for site in &mut self.sites[first_site..] {
            let captures = &site.captures;
            site.readables
                .retain(|name| !(swapped.contains(name) && captures.contains(name)));
            site.swapped.extend(swapped.iter().cloned());
        }
        self.scopes = outer;
        self.capture_floor = floor;
        self.receiver = outer_receiver;
        self.body_depth -= 1;
    }

    /// Enter a closure body, which keeps the enclosing scopes: a capture is a
    /// name the body may read. The floor rises so the write payload does not
    /// reach one.
    fn in_closure(&mut self, params: Vec<Binding>, walk: impl FnOnce(&mut Self)) {
        self.body_depth += 1;
        let floor = std::mem::replace(&mut self.capture_floor, self.scopes.len());
        self.scopes.push(params);
        walk(self);
        self.scopes.pop();
        self.capture_floor = floor;
        self.body_depth -= 1;
    }

    /// Walk what a binding construct — a loop, a `match` arm, an `if let` —
    /// scopes its bindings over.
    fn in_scope(&mut self, bindings: Vec<Binding>, walk: impl FnOnce(&mut Self)) {
        self.scopes.push(bindings);
        walk(self);
        self.scopes.pop();
    }
}

/// The bindings a statement introduces.
///
/// An uninitialized `let mut x: i32;` is left out: a payload that reads it
/// before its first assignment would not compile.
fn let_bindings(stmt: &Stmt) -> Vec<Binding> {
    let Stmt::Let(let_stmt) = stmt else {
        return Vec::new();
    };
    if let_stmt.value.is_none() {
        return Vec::new();
    }
    // `let mut x` carries the `mut` on the statement; `MutIdent` is what a
    // nested pattern binds.
    let mut bindings = Vec::new();
    pattern_bindings(&let_stmt.pattern, let_stmt.is_mut, &mut bindings);
    bindings
}

fn pattern_bindings(pattern: &Pattern, is_mut: bool, out: &mut Vec<Binding>) {
    let recurse = |pattern, out: &mut Vec<Binding>| {
        pattern_bindings(pattern, is_mut, out);
    };
    match pattern {
        Pattern::Ident { name, .. } => out.push(Binding {
            name: name.clone(),
            is_mut,
        }),
        Pattern::MutIdent { name, .. } => out.push(Binding {
            name: name.clone(),
            is_mut: true,
        }),
        Pattern::Tuple(patterns, _) => {
            for pattern in patterns {
                recurse(pattern, out);
            }
        }
        Pattern::Variant { bindings, .. } => {
            for pattern in bindings {
                recurse(pattern, out);
            }
        }
        Pattern::Struct { fields, .. } => {
            for field in fields {
                recurse(&field.pattern, out);
            }
        }
        Pattern::Typed { pattern, .. } => recurse(pattern, out),
        // An `|` alternative binds the same names in each branch, so the first
        // answers for all of them; the rest bind nothing new.
        Pattern::Or(patterns) => {
            if let Some(first) = patterns.first() {
                recurse(first, out);
            }
        }
        Pattern::Literal { .. }
        | Pattern::Wildcard
        | Pattern::Range { .. }
        | Pattern::Equal { .. }
        | Pattern::Error(_) => {}
    }
}

/// What a `let` chain binds over the body it guards. A `mut` leaf carries its
/// own mutability; the chain itself declares none.
fn condition_bindings(condition: &Condition) -> Vec<Binding> {
    let Condition::LetChain { elements, .. } = condition else {
        return Vec::new();
    };
    let mut bindings = Vec::new();
    for element in elements {
        if let ConditionElement::Let { pattern, .. } = element {
            pattern_bindings(pattern, false, &mut bindings);
        }
    }
    bindings
}

fn params_of(params: &[Param]) -> Vec<Binding> {
    params
        .iter()
        // A `self` receiver is not a name a payload may write to, and reading
        // it is what `self.field` already does.
        .filter(|param| param.self_kind == SelfKind::None)
        .map(|param| Binding {
            name: param.name.clone(),
            is_mut: param.is_mut,
        })
        .collect()
}

impl AstVisitor<'_> for SiteCollector {
    fn visit_item(&mut self, item: &Item) {
        // A `test` body is a function body in every way that matters here; the
        // rest reach their bodies through `visit_function`.
        if matches!(item, Item::Test(_)) {
            self.in_body(Vec::new(), false, |s| walk_item(s, item));
        } else {
            walk_item(self, item);
        }
    }

    fn visit_function(&mut self, func: &Function) {
        let receiver = func
            .params
            .iter()
            .any(|param| param.self_kind != SelfKind::None);
        self.in_body(params_of(&func.params), receiver, |s| {
            walk_function(s, func);
        });
    }

    /// A closure body keeps the enclosing scopes: it may read a capture, while
    /// one assigning to a variable is lent it, so a closure called through a
    /// plain `let` or kept would stop compiling.
    fn visit_expr(&mut self, expr: &Expr) {
        if let Expr::Assign(assign) = expr
            && let AssignTarget::Destructuring { places, .. } = &assign.target
            && let [Expr::Index(_), Expr::Index(_)] = places.as_slice()
            && let Expr::TupleLiteral(value) = &assign.value
            && let [Expr::Index(_), Expr::Index(_)] = value.elements.as_slice()
        {
            for place in places {
                Names(&mut self.swapped).visit_expr(place);
            }
        }
        let Expr::Closure(closure) = expr else {
            walk_expr(self, expr);
            return;
        };
        let params = closure
            .params
            .iter()
            .map(|param| Binding {
                name: param.name.clone(),
                is_mut: param.is_mut,
            })
            .collect();
        self.in_closure(params, |s| walk_expr(s, expr));
    }

    /// The statements that scope a binding over a body. An `else if` is an
    /// `else` block holding one `If`, and a guard injected in front of it would
    /// split the chain, so that `If` is visited directly instead.
    fn visit_stmt(&mut self, stmt: &Stmt) {
        match stmt {
            Stmt::If(if_stmt) => {
                self.visit_condition(&if_stmt.condition);
                let bound = condition_bindings(&if_stmt.condition);
                self.in_scope(bound, |s| s.visit_block(&if_stmt.then_block));
                let Some(else_block) = &if_stmt.else_block else {
                    return;
                };
                match else_block.stmts.as_slice() {
                    [nested @ Stmt::If(_)] => self.visit_stmt(nested),
                    _ => self.visit_block(else_block),
                }
            }
            Stmt::While(while_stmt) => {
                self.visit_condition(&while_stmt.condition);
                let bound = condition_bindings(&while_stmt.condition);
                self.in_scope(bound, |s| s.visit_block(&while_stmt.body));
            }
            Stmt::For(for_stmt) => {
                let bound = for_stmt.init.as_deref().map_or(Vec::new(), |init| {
                    self.visit_stmt(init);
                    let_bindings(init)
                });
                self.in_scope(bound, |s| {
                    if let Some(condition) = &for_stmt.condition {
                        s.visit_condition(condition);
                    }
                    if let Some(update) = &for_stmt.update {
                        s.visit_expr(update);
                    }
                    s.visit_block(&for_stmt.body);
                });
            }
            Stmt::ForOf(for_of) => {
                self.visit_expr(&for_of.iterable);
                let mut bound = Vec::new();
                pattern_bindings(&for_of.binding, for_of.is_mut, &mut bound);
                self.in_scope(bound, |s| s.visit_block(&for_of.body));
            }
            _ => walk_stmt(self, stmt),
        }
    }

    /// An arm's pattern is in scope in its guard and its body, and nowhere else.
    fn visit_match_expr(&mut self, match_expr: &MatchExpr) {
        self.visit_expr(&match_expr.expr);
        for arm in &match_expr.arms {
            let mut bound = Vec::new();
            pattern_bindings(&arm.pattern, false, &mut bound);
            self.in_scope(bound, |s| {
                if let Some(guard) = &arm.guard {
                    s.visit_expr(guard);
                }
                s.visit_expr(&arm.body);
            });
        }
    }

    fn visit_block(&mut self, block: &Block) {
        if self.body_depth == 0 {
            walk_block(self, block);
            return;
        }
        self.scopes.push(Vec::new());
        for stmt in &block.stmts {
            // A local item carries its attributes outside its span, so the
            // start offset would land between `#[...]` and the declaration.
            if !matches!(stmt, Stmt::Item(_)) {
                self.sites.push(Site {
                    offset: stmt.span().range().start,
                    kind: stmt_kind(stmt),
                    mutables: self.visible_mutables(),
                    readables: self.visible_readables(),
                    swapped: IndexSet::default(),
                    receiver: self.receiver,
                    captures: self.visible_captures(),
                });
            }
            self.visit_stmt(stmt);
            for binding in let_bindings(stmt) {
                self.scopes
                    .last_mut()
                    .expect("a scope is open")
                    .push(binding);
            }
        }
        self.scopes.pop();
    }
}

/// Collect the sites of `source`, keeping only those a guard can actually be
/// written at.
///
/// A statement's span is not proof of a position: the parser re-lexes a
/// template interpolation on its own, so a node inside `${…}` carries an offset
/// relative to the fragment rather than to the file, and inserting there splices
/// a guard into unrelated text. Rather than enumerate which spans to distrust,
/// every span is required to start a token, and the survivors are checked
/// against the parser — all at once, since a fixture normally has nothing wrong
/// with it, and site by site only when that fails.
fn injection_sites(source: &str) -> Vec<Site> {
    let starts = token_starts(source);
    let sites: Vec<Site> = SiteCollector::collect(&wado_compiler::parse(source).ast)
        .into_iter()
        .filter(|site| starts.contains(&site.offset))
        .collect();
    if guards_parse(source, &sites) {
        return sites;
    }
    sites
        .into_iter()
        .filter(|site| guards_parse(source, std::slice::from_ref(site)))
        .collect()
}

/// Every shape must parse at every site, so all of them inject at the same set.
/// A site only one shape parses at would cost the others their whole mutant.
fn guards_parse(source: &str, sites: &[Site]) -> bool {
    SHAPES
        .iter()
        .all(|shape| parses(&inject(source, shape, sites, "")))
}

/// The offsets a token starts at.
///
/// A site that is not one lands inside a token — inside a string literal, say,
/// where a spliced guard still parses and so survives [`parses`] below. A
/// template string is one token, so this gives up the statement positions
/// inside its `${…}` too rather than tell them from the literal text around
/// them: 6 sites of 23408, against a class of false finding.
fn token_starts(source: &str) -> IndexSet<usize> {
    wado_compiler::lex(source)
        .tokens
        .iter()
        .map(|token| token.span.range().start)
        .collect()
}

fn parses(source: &str) -> bool {
    wado_compiler::format(source).is_ok()
}

fn inject(source: &str, shape: &Shape, sites: &[Site], payload: &str) -> String {
    inject_each(source, shape, sites, |_| payload.to_string())
}

/// Insert a guard at each of `sites`, its body written for that site.
///
/// Offsets are consumed back to front so the earlier ones stay valid.
fn inject_each(
    source: &str,
    shape: &Shape,
    sites: &[Site],
    payload: impl Fn(&Site) -> String,
) -> String {
    let mut mutant = source.to_string();
    for site in sites.iter().rev() {
        mutant.insert_str(site.offset, &shape.guard(&payload(site)));
    }
    mutant
}

/// What the dead region does to the live program.
///
/// A payload reaching no binding renders empty, and the site is not one it can
/// be injected at.
struct Payload {
    name: &'static str,
    render: fn(&Site) -> String,
}

/// Ordered by the analysis family each attacks: alias and mod/ref for the
/// write, liveness and escape for the read, the boxing rewrite and
/// scalarization for the reference.
static PAYLOADS: [Payload; 3] = [
    Payload {
        name: "write",
        render: opaque_writes,
    },
    Payload {
        name: "read",
        render: opaque_reads,
    },
    Payload {
        name: "reference",
        render: opaque_references,
    },
];

/// An opaque write to every binding the dead region can name.
///
/// `black_box` is generic and the assignment is the identity, so this needs no
/// type inference.
fn opaque_writes(site: &Site) -> String {
    render(&site.mutables, |name| {
        format!("{name} = builtin::black_box({name});")
    })
}

/// An opaque read of every binding the dead region can name. It demands no
/// mutability, so it reaches sites [`opaque_writes`] leaves empty.
fn opaque_reads(site: &Site) -> String {
    render(&site.readables, |name| {
        format!("builtin::black_box({name});")
    })
}

/// An opaque reference to every binding the dead region can name, which makes
/// each a referenced place. Unlike a read, taking a reference moves nothing, so
/// it reaches the resources the read payload is refused at. A receiver takes
/// `&`, the one reference every receiver kind admits. A [`Site::swapped`] name
/// takes none.
fn opaque_references(site: &Site) -> String {
    let referable = |name: &str| !site.swapped.contains(name);
    let receiver =
        (site.receiver && referable("self")).then(|| "builtin::black_box(&self);".to_string());
    let bindings = site.readables.iter().filter(|name| referable(name));
    let bindings = bindings.map(|name| {
        let reference = if site.mutables.contains(name) {
            "&mut "
        } else {
            "&"
        };
        format!("builtin::black_box({reference}{name});")
    });
    receiver
        .into_iter()
        .chain(bindings)
        .collect::<Vec<_>>()
        .join(" ")
}

fn render(names: &[String], one: impl Fn(&String) -> String) -> String {
    names.iter().map(one).collect::<Vec<_>>().join(" ")
}

// ---------------------------------------------------------------------------
// Evaluation
// ---------------------------------------------------------------------------

/// What a program did, restricted to what an injection must not change.
///
/// `stderr` is deliberately absent: an assertion diagnostic and a trap
/// backtrace both carry positions and function indices that move for reasons
/// that are not wrong code.
struct Outcome {
    stdout: String,
    trapped: bool,
    exit_code: Option<i32>,
    /// Test world: whether any exported test failed. The message is not part
    /// of the comparison — a trap backtrace differs between two builds of the
    /// same program — so only the fact is compared, and the text is reported.
    test_failed: bool,
    /// Diagnostic text (stderr, or the test-world failure). Reported, never
    /// compared.
    detail: String,
}

impl Outcome {
    /// What `mutant` did that this baseline did not: a flipped trap or test
    /// verdict is `Trapped` even when its output moved too.
    fn misbehaviour(&self, mutant: &Self) -> Option<Misbehaviour> {
        if self.trapped != mutant.trapped || self.test_failed != mutant.test_failed {
            Some(Misbehaviour::Trapped)
        } else if self.differences(mutant).is_empty() {
            None
        } else {
            Some(Misbehaviour::Diverged)
        }
    }

    fn differences(&self, other: &Self) -> Vec<String> {
        let mut out = Vec::new();
        if self.stdout != other.stdout {
            out.push(format!(
                "stdout: {:?} -> {:?}",
                truncate(&self.stdout),
                truncate(&other.stdout)
            ));
        }
        if self.trapped != other.trapped {
            out.push(format!("trapped: {} -> {}", self.trapped, other.trapped));
        }
        if self.exit_code != other.exit_code {
            out.push(format!(
                "exit_code: {:?} -> {:?}",
                self.exit_code, other.exit_code
            ));
        }
        if self.test_failed != other.test_failed {
            out.push(format!(
                "test failure: {} -> {} ({})",
                self.test_failed,
                other.test_failed,
                truncate(&other.detail)
            ));
        }
        out
    }
}

fn truncate(text: &str) -> String {
    const LIMIT: usize = 300;
    if text.len() <= LIMIT {
        return text.to_string();
    }
    let mut end = LIMIT;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}… ({} bytes)", &text[..end], text.len())
}

enum Evaluation {
    Ran(Outcome),
    CompileError(String),
    /// The compiler panicked, or the runtime refused to run what it produced.
    /// On a mutant this is a finding, not an exclusion: an injection that is
    /// unreachable at run time must not be able to crash the compiler.
    Crashed(String),
    /// The run spent the harness's fuel or time budget, which says how heavy
    /// the program is at this level, not what it computes.
    OutOfBudget(String),
}

/// Compile and run `source`, catching a panic so one bad subject cannot take
/// the campaign down with it.
fn evaluate(path: &Path, source: &str, spec: &Spec, opt_level: OptLevel) -> Evaluation {
    evaluate_under(path, source, spec, spec.compiler_options(opt_level))
}

fn evaluate_under(path: &Path, source: &str, spec: &Spec, options: CompilerOptions) -> Evaluation {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        run_once(path, source, spec, options)
    }));
    match result {
        Ok(evaluation) => evaluation,
        Err(payload) => Evaluation::Crashed(format!(
            "panic: {}",
            common::panic_message(payload.as_ref())
        )),
    }
}

fn compile(
    path: &Path,
    source: &str,
    spec: &Spec,
    options: CompilerOptions,
) -> Result<wado_compiler::CompileResult, String> {
    let compiled = if spec.root.reads_manifests() {
        common::compile_in_package(path, source, options)
    } else {
        common::compile_source_with_compiler_options(path, source, options)
    };
    compiled.map_err(|e| e.to_string())
}

fn run_once(path: &Path, source: &str, spec: &Spec, options: CompilerOptions) -> Evaluation {
    let compiled = match compile(path, source, spec, options) {
        Ok(compiled) => compiled,
        Err(e) => return Evaluation::CompileError(e),
    };

    if spec.test_world {
        // A constant id keeps the runner's messages comparable across runs.
        return match common::run_test_world(
            &compiled.wasm,
            "emi",
            indexmap::IndexMap::new(),
            indexmap::IndexMap::new(),
        ) {
            Ok(result) => Evaluation::Ran(Outcome {
                stdout: result.stdout,
                trapped: result.trapped,
                exit_code: result.exit_code,
                test_failed: false,
                detail: String::new(),
            }),
            Err(e) if e.is::<common::BudgetExhausted>() => {
                Evaluation::OutOfBudget(format!("{e:#}"))
            }
            Err(e) => Evaluation::Ran(Outcome {
                stdout: String::new(),
                trapped: false,
                exit_code: None,
                test_failed: true,
                detail: format!("{e:#}"),
            }),
        };
    }

    match common::run_wasm(compiled.wasm) {
        Ok(result) => Evaluation::Ran(Outcome {
            stdout: result.stdout,
            trapped: result.trapped,
            exit_code: result.exit_code,
            test_failed: false,
            detail: result.stderr,
        }),
        Err(e) if e.is::<common::BudgetExhausted>() => Evaluation::OutOfBudget(format!("{e:#}")),
        Err(e) => Evaluation::Crashed(format!("runtime error: {e}")),
    }
}

// ---------------------------------------------------------------------------
// Calibration
// ---------------------------------------------------------------------------

/// A source that survived a stage, with what it brings — the guards it
/// accepted, or in the profile stage the functions its profiles judge — and
/// the shapes that brought them.
struct Eligible {
    name: String,
    sites: usize,
    /// How many sites each surviving shape reached. A shape that lost a payload
    /// the others kept reaches fewer than `sites`, which is the union.
    shapes: IndexMap<&'static str, usize>,
    /// What the combinations that fell out were refused for. The source is a
    /// subject under the rest, so a drop is coverage lost, not an exclusion.
    dropped: Vec<Excluded>,
}

/// The refusals a source collected while at least one combination still stood.
#[derive(Default)]
struct Refusals(Vec<Excluded>);

impl Refusals {
    fn note(&mut self, excluded: Excluded) {
        self.0.push(excluded);
    }

    /// The reason to report once nothing survived: the last refusal, which is
    /// the verdict on the last combination standing.
    fn into_reason(mut self) -> Excluded {
        self.0
            .pop()
            .expect("a combination that dropped out left its reason")
    }

    fn into_inner(self) -> Vec<Excluded> {
        self.0
    }
}

/// One report line: what the source was, and what it was refused for.
fn refusal_line(name: &str, excluded: &Excluded) -> String {
    format!("{name} ({}) {}\n", excluded.kind(), excluded.detail())
}

/// What the program did before any injection, at one level. A source that does
/// not run here answers for nothing, whichever stage asked.
fn baseline(
    path: &Path,
    canonical: &str,
    spec: &Spec,
    level: OptLevel,
) -> Result<Outcome, Excluded> {
    match evaluate(path, canonical, spec, level) {
        Evaluation::Ran(outcome) => Ok(outcome),
        Evaluation::CompileError(detail) => Err(Excluded::BaselineCompileFailed { level, detail }),
        Evaluation::Crashed(detail) => Err(Excluded::BaselineUnhealthy { level, detail }),
        Evaluation::OutOfBudget(detail) => Err(Excluded::BaselineOutOfBudget { level, detail }),
    }
}

/// Re-run the baseline: reached only on a divergence, so a source whose own
/// output moves is not charged to the guard.
fn baseline_moved(
    path: &Path,
    canonical: &str,
    spec: &Spec,
    level: OptLevel,
    first: &Outcome,
) -> Option<String> {
    match evaluate(path, canonical, spec, level) {
        Evaluation::Ran(second) => {
            let differences = first.differences(&second);
            (!differences.is_empty()).then(|| differences.join("; "))
        }
        Evaluation::CompileError(detail)
        | Evaluation::Crashed(detail)
        | Evaluation::OutOfBudget(detail) => {
            Some(format!("the baseline stopped running: {detail}"))
        }
    }
}

/// Delta-debug `sites` to a subset that still diverges: the guards of a mutant,
/// or the functions of a profile.
///
/// A mutant carries every site at once — one site per compile is tens of
/// thousands of runs — so this is what makes a finding readable.
fn reduce<T: Clone>(mut sites: Vec<T>, diverges: &dyn Fn(&[T]) -> bool) -> Vec<T> {
    let mut granularity = 2;
    while sites.len() > 1 {
        let chunk = sites.len().div_ceil(granularity);
        let bounds: Vec<(usize, usize)> = (0..sites.len())
            .step_by(chunk)
            .map(|start| (start, (start + chunk).min(sites.len())))
            .collect();

        if let Some(part) = bounds
            .iter()
            .map(|&(start, end)| sites[start..end].to_vec())
            .find(|part| diverges(part))
        {
            sites = part;
            granularity = 2;
            continue;
        }

        let complement = bounds
            .iter()
            .map(|&(start, end)| {
                let mut rest = sites[..start].to_vec();
                rest.extend_from_slice(&sites[end..]);
                rest
            })
            .find(|rest| !rest.is_empty() && diverges(rest));

        if let Some(rest) = complement {
            granularity = (granularity - 1).max(2);
            sites = rest;
            continue;
        }

        if granularity >= sites.len() {
            break;
        }
        granularity = (granularity * 2).min(sites.len());
    }
    sites
}

/// Delta-debug a finding's injection set and describe what is left.
fn narrow(
    canonical: &str,
    sites: Vec<Site>,
    reproduces: &dyn Fn(&[Site]) -> bool,
) -> (Vec<Site>, String) {
    let total = sites.len();
    let reduced = reduce(sites, reproduces);
    let detail = format!(
        "reduced to {} of {total} sites at {}",
        reduced.len(),
        site_positions(canonical, &reduced)
    );
    (reduced, detail)
}

/// `line:column kind` for each site, on one line.
fn site_positions(source: &str, sites: &[Site]) -> String {
    sites
        .iter()
        .map(|site| {
            let before = &source[..site.offset];
            let line = before.matches('\n').count() + 1;
            let column = before.len() - before.rfind('\n').map_or(0, |i| i + 1) + 1;
            format!("{line}:{column} {}", site.kind)
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// What a mutant did that an unreachable guard is not allowed to do.
#[derive(Clone, Copy, PartialEq)]
enum Misbehaviour {
    /// The output text or exit code moved.
    Diverged,
    /// Whether it traps, or fails a test, moved.
    Trapped,
    Crashed,
}

/// The sites `payload` has something to say at.
fn sites_for(sites: &[Site], payload: &Payload) -> Vec<Site> {
    sites
        .iter()
        .filter(|site| !(payload.render)(site).is_empty())
        .cloned()
        .collect()
}

fn is_finding(excluded: &Excluded) -> bool {
    matches!(
        excluded,
        Excluded::GuardCrashed { .. }
            | Excluded::GuardChangedOutput { .. }
            | Excluded::GuardTrapped { .. }
    )
}

/// At calibration an empty guard that moves the output disqualifies the shape
/// instead: only a crash is wrong code there.
fn is_calibration_finding(excluded: &Excluded) -> bool {
    matches!(excluded, Excluded::GuardCrashed { .. })
}

/// Inject each payload at every site it reaches, and compare the result against
/// the program it came from.
///
/// A payload the compiler refuses is dropped rather than the source, which
/// stays a subject as long as one payload survives.
fn mutate(subject: &Source, source: &str, knobs: &Knobs) -> Result<Eligible, Excluded> {
    let name = subject.name();
    let spec = Spec::parse(subject.root, source)?;
    let canonical =
        wado_compiler::format(source).map_err(|e| Excluded::FormatFailed(e.to_string()))?;

    let all = injection_sites(&canonical);
    let mut alive: Vec<(&Shape, &Payload)> = subject
        .shapes
        .iter()
        .flat_map(|shape| PAYLOADS.iter().map(move |payload| (*shape, payload)))
        .filter(|(_, payload)| !sites_for(&all, payload).is_empty())
        .collect();
    if alive.is_empty() {
        return Err(Excluded::NoBindingInScope);
    }
    let mut refusals = Refusals::default();
    let path = &subject.path;

    for &level in &knobs.levels {
        let baseline = baseline(path, &canonical, &spec, level)?;
        let mut survivors = Vec::new();
        for (shape, payload) in alive {
            let sites = sites_for(&all, payload);
            let injection = Injection {
                path,
                canonical: &canonical,
                spec: &spec,
                level,
                baseline: &baseline,
                shape,
                render: &payload.render,
                label: format!("{} guard, {} payload", shape.keyword, payload.name),
                finding: format!("{}-{}-{name}", shape.keyword, payload.name),
                is_finding,
            };
            match injection.run(&sites) {
                Ok(()) => survivors.push((shape, payload)),
                Err(excluded) if is_finding(&excluded) => return Err(excluded),
                Err(excluded) => refusals.note(excluded),
            }
        }
        alive = survivors;
        if alive.is_empty() {
            return Err(refusals.into_reason());
        }
    }

    let covered = |only: Option<&str>| {
        all.iter()
            .filter(|site| {
                alive.iter().any(|(shape, payload)| {
                    only.is_none_or(|keyword| shape.keyword == keyword)
                        && !(payload.render)(site).is_empty()
                })
            })
            .count()
    };
    Ok(Eligible {
        name,
        sites: covered(None),
        shapes: alive
            .iter()
            .map(|(shape, _)| (shape.keyword, covered(Some(shape.keyword))))
            .collect(),
        dropped: refusals.into_inner(),
    })
}

/// One guard injected at every site of one program at one level. Calibration
/// and mutation differ only in what the guard body says and what it is called.
struct Injection<'a> {
    path: &'a Path,
    canonical: &'a str,
    spec: &'a Spec,
    level: OptLevel,
    baseline: &'a Outcome,
    shape: &'a Shape,
    /// The guard body at a site — empty at calibration, the payload at mutation.
    render: &'a dyn Fn(&Site) -> String,
    /// Opens every `Excluded` detail: the guard, and the payload if there is one.
    label: String,
    /// Names the file a finding is written to.
    finding: String,
    /// What this stage calls wrong code — the same predicate it hands
    /// [`campaign`], so the two never drift.
    is_finding: fn(&Excluded) -> bool,
}

impl Injection<'_> {
    /// Inject at every site at once, and reduce what misbehaves back to the
    /// guards that cause it.
    fn run(&self, sites: &[Site]) -> Result<(), Excluded> {
        let level = self.level;
        match evaluate(self.path, &self.mutant(sites), self.spec, level) {
            Evaluation::Ran(outcome) => {
                let Some(what) = self.baseline.misbehaviour(&outcome) else {
                    return Ok(());
                };
                if let Some(detail) =
                    baseline_moved(self.path, self.canonical, self.spec, level, self.baseline)
                {
                    return Err(Excluded::Nondeterministic {
                        level,
                        detail: self.report(&detail),
                    });
                }
                let differences = self.baseline.differences(&outcome).join("; ");
                Err(self.excluded(what, sites, &differences))
            }
            // A guard is valid wherever a statement is, except where the
            // surrounding value must stay constant; that is a rejection, not a
            // divergence.
            Evaluation::CompileError(detail) => Err(Excluded::GuardRejected {
                level,
                detail: self.report(&detail),
            }),
            Evaluation::Crashed(detail) => {
                Err(self.excluded(Misbehaviour::Crashed, sites, &detail))
            }
            Evaluation::OutOfBudget(detail) => Err(Excluded::GuardOutOfBudget {
                level,
                detail: self.report(&detail),
            }),
        }
    }

    fn mutant(&self, sites: &[Site]) -> String {
        inject_each(self.canonical, self.shape, sites, self.render)
    }

    fn report(&self, detail: &str) -> String {
        format!("{}: {detail}", self.label)
    }

    fn reproduces(&self, subset: &[Site], what: Misbehaviour) -> bool {
        match evaluate(self.path, &self.mutant(subset), self.spec, self.level) {
            Evaluation::Ran(outcome) => self.baseline.misbehaviour(&outcome) == Some(what),
            Evaluation::Crashed(_) => what == Misbehaviour::Crashed,
            Evaluation::CompileError(_) | Evaluation::OutOfBudget(_) => false,
        }
    }

    /// How `what` is reported: a stage that calls it wrong code gets it reduced
    /// to the guards that carry it and written out as re-runnable source, and a
    /// stage that only disqualifies the shape pays neither.
    fn excluded(&self, what: Misbehaviour, sites: &[Site], seen: &str) -> Excluded {
        let level = self.level;
        let build = |detail: String| match what {
            Misbehaviour::Diverged => Excluded::GuardChangedOutput { level, detail },
            Misbehaviour::Trapped => Excluded::GuardTrapped { level, detail },
            Misbehaviour::Crashed => Excluded::GuardCrashed { level, detail },
        };
        let reported = build(self.report(seen));
        if !(self.is_finding)(&reported) {
            return reported;
        }
        let (reduced, narrowed) = narrow(self.canonical, sites.to_vec(), &|subset| {
            self.reproduces(subset, what)
        });
        write_finding(&self.finding, &self.mutant(&reduced));
        build(self.report(&format!("{narrowed} — {seen}")))
    }
}

/// Write the reduced mutant so a finding can be read, and re-run, as source.
fn write_finding(name: &str, mutant: &str) {
    let dir = out_dir().join("findings");
    std::fs::create_dir_all(&dir)
        .unwrap_or_else(|e| panic!("cannot create {}: {e}", dir.display()));
    std::fs::write(dir.join(flat_name(name)), mutant).expect("cannot write the reduced mutant");
}

/// A corpus name as one path component, for a file named after a source.
fn flat_name(name: &str) -> String {
    name.replace('/', "-")
}

fn calibrate(subject: &Source, source: &str, knobs: &Knobs) -> Result<Eligible, Excluded> {
    let name = subject.name();
    let path = &subject.path;
    let spec = Spec::parse(subject.root, source)?;
    if wado_compiler::parse(source).ast.has_todo() || source.contains("#[TODO]") {
        return Err(Excluded::Todo);
    }

    // The baseline is the source as the formatter renders it, not the file on
    // disk: mutants are produced the same way, so any difference the formatter
    // itself introduces is charged to the formatter and not to the optimizer.
    let canonical =
        wado_compiler::format(source).map_err(|e| Excluded::FormatFailed(e.to_string()))?;

    let sites = injection_sites(&canonical);
    if sites.is_empty() {
        return Err(Excluded::NoInjectionSite);
    }

    // A shape the source is no oracle for drops out alone: the campaign keeps
    // it under the shapes it does answer for, as it does for a payload.
    let mut alive: Vec<&Shape> = subject.shapes.clone();
    let mut refusals = Refusals::default();

    for &level in &knobs.levels {
        let baseline = baseline(path, &canonical, &spec, level)?;
        if baseline.test_failed {
            return Err(Excluded::BaselineUnhealthy {
                level,
                detail: truncate(&baseline.detail),
            });
        }

        let mut survivors = Vec::new();
        for shape in alive {
            let injection = Injection {
                path,
                canonical: &canonical,
                spec: &spec,
                level,
                baseline: &baseline,
                shape,
                render: &|_| String::new(),
                label: format!("{} guard", shape.keyword),
                finding: format!("{}-{name}", shape.keyword),
                is_finding: is_calibration_finding,
            };
            match injection.run(&sites) {
                Ok(()) => survivors.push(shape),
                Err(excluded) if is_calibration_finding(&excluded) => return Err(excluded),
                Err(excluded) => refusals.note(excluded),
            }
        }
        alive = survivors;
        if alive.is_empty() {
            return Err(refusals.into_reason());
        }
    }

    Ok(Eligible {
        name,
        sites: sites.len(),
        shapes: alive
            .iter()
            .map(|shape| (shape.keyword, sites.len()))
            .collect(),
        dropped: refusals.into_inner(),
    })
}

// ---------------------------------------------------------------------------
// Profiles
// ---------------------------------------------------------------------------

/// How many random profiles each program is compiled under, beside the one its
/// own tests record.
fn random_profiles() -> u64 {
    selection("WADO_EMI_PROFILES").map_or(2, |n| {
        n.parse().expect("WADO_EMI_PROFILES must be a number")
    })
}

/// A function a profile can judge: its module's key, and its place in that
/// module's plan.
type ProfiledFn = (String, usize);

/// One profile, as the counts [`pgo::to_text`] renders.
struct Counts {
    /// Names it in a report and in a finding's file name.
    key: String,
    coverage: Coverage,
}

impl Counts {
    /// The functions this profile judges: the ones it records a run of.
    fn judged(&self) -> Vec<ProfiledFn> {
        self.coverage
            .files
            .iter()
            .flat_map(|(module, file)| {
                file.plan
                    .functions
                    .iter()
                    .enumerate()
                    .filter(|(_, function)| file.ran(function.region))
                    .map(move |(index, _)| (module.clone(), index))
            })
            .collect()
    }

    /// This profile with every function outside `kept` never entered, which a
    /// compile treats as unprofiled.
    fn only(&self, kept: &[ProfiledFn]) -> Coverage {
        let kept: IndexSet<(&str, usize)> = kept
            .iter()
            .map(|(module, index)| (module.as_str(), *index))
            .collect();
        let mut coverage = self.coverage.clone();
        for (module, file) in &mut coverage.files {
            for (index, ids) in file.plan.regions_by_function().into_iter().enumerate() {
                if !kept.contains(&(module.as_str(), index)) {
                    for id in ids {
                        file.counts.remove(&id);
                    }
                }
            }
        }
        coverage
    }

    fn function_name(&self, (module, index): &ProfiledFn) -> String {
        format!(
            "{module}::{}",
            self.coverage.files[module].plan.functions[*index].name
        )
    }
}

fn parsed(coverage: &Coverage) -> Arc<pgo::Profile> {
    Arc::new(pgo::parse(&pgo::to_text(coverage)).expect("a rendered profile parses"))
}

/// A count spread evenly over its magnitude, from 1 to 2^20, so one region may
/// run a million times as often as another.
fn random_count(rng: &mut ChaCha12Rng) -> i64 {
    let base = 1i64 << rng.random_range(0..20);
    base + rng.random_range(0..base)
}

/// SHA-256 rather than `DefaultHasher`, whose algorithm Rust may change in any
/// release, so a seed rebuilds the same profile on every toolchain.
fn seed(parts: &[&str]) -> u64 {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(parts.join("\0"));
    u64::from_le_bytes(digest[..8].try_into().expect("a digest holds eight bytes"))
}

/// Counts no workload would record, under `measured`'s plans: a function is
/// entered seven times in eight, a region inside it never runs one time in
/// three, and the rest run whatever count, its parent's notwithstanding. A
/// profile, consistent or not, must not change what a program computes.
fn random_counts(measured: &Coverage, seed: u64) -> Coverage {
    let mut rng = ChaCha12Rng::seed_from_u64(seed);
    let mut coverage = measured.clone();
    for file in coverage.files.values_mut() {
        file.counts.clear();
        for (function, ids) in file
            .plan
            .functions
            .iter()
            .zip(file.plan.regions_by_function())
        {
            if rng.random_ratio(1, 8) {
                continue;
            }
            for id in ids {
                if id == function.region || !rng.random_ratio(1, 3) {
                    file.counts.insert(id, random_count(&mut rng));
                }
            }
        }
    }
    coverage
}

/// What `text`'s own tests ran at `level`, under the plans a profile is keyed
/// by. The plans and the counts are the same at every level.
fn measure(path: &Path, text: &str, spec: &Spec, level: OptLevel) -> Result<Coverage, String> {
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let options = CompilerOptions {
            coverage: Some(spec.root.coverage_scope()),
            ..spec.compiler_options(level)
        };
        let compiled = compile(path, text, spec, options)?;
        let plans = read_from_component(&compiled.wasm)
            .ok_or("the component carries no coverage section")?;
        let result = common::run_test_world(
            &compiled.wasm,
            "emi",
            indexmap::IndexMap::new(),
            indexmap::IndexMap::new(),
        )
        .map_err(|e| format!("{e:#}"))?;
        let mut coverage = Coverage::default();
        let registered = coverage
            .register(&plans, |plan| plan.name.clone())
            .map_err(|mismatch| format!("plans disagree on {}", mismatch.path))?;
        for counts in &result.coverage_counts {
            coverage.record(&registered, counts, None);
        }
        Ok(coverage)
    }));
    caught.unwrap_or_else(|payload| {
        Err(format!(
            "panic: {}",
            common::panic_message(payload.as_ref())
        ))
    })
}

/// One program the profile stage compiles: the source, or an empty-guard
/// mutant, with the profiles it is compiled under.
struct Program {
    /// `source`, or the guard's keyword.
    key: &'static str,
    text: String,
    profiles: Vec<Counts>,
}

/// Compile the source, and each empty-guard mutant calibration kept it for,
/// under the profile its tests record and under random ones, at every level.
/// The output must be the source's own. An empty guard is a region no run
/// enters, which a profile marks cold.
fn profile(subject: &Source, source: &str, knobs: &Knobs) -> Result<Eligible, Excluded> {
    let name = subject.name();
    let path = &subject.path;
    let spec = Spec::parse(subject.root, source)?;
    if !spec.test_world {
        return Err(Excluded::NotTestWorld);
    }
    let canonical =
        wado_compiler::format(source).map_err(|e| Excluded::FormatFailed(e.to_string()))?;
    let sites = injection_sites(&canonical);
    let texts = std::iter::once(("source", canonical.clone())).chain(
        subject
            .shapes
            .iter()
            .map(|shape| (shape.keyword, inject(&canonical, shape, &sites, ""))),
    );
    let levels = &knobs.levels;
    let mut refusals = Refusals::default();
    let mut programs = Vec::new();
    for (key, text) in texts {
        let measured = match measure(path, &text, &spec, levels[0]) {
            Ok(coverage) => Counts {
                key: "measured".to_string(),
                coverage,
            },
            // The source decides whether the source is a subject; a mutant
            // that does not measure drops out alone.
            Err(detail) if programs.is_empty() => return Err(Excluded::MeasureFailed(detail)),
            Err(detail) => {
                refusals.note(Excluded::MeasureFailed(format!("{key}: {detail}")));
                continue;
            }
        };
        if programs.is_empty() && measured.judged().is_empty() {
            return Err(Excluded::NothingProfiled);
        }
        let random: Vec<Counts> = (0..knobs.random_profiles)
            .map(|index| Counts {
                key: format!("random{index}"),
                coverage: random_counts(
                    &measured.coverage,
                    seed(&[&name, key, &index.to_string()]),
                ),
            })
            .collect();
        let profiles = std::iter::once(measured).chain(random).collect();
        programs.push(Program {
            key,
            text,
            profiles,
        });
    }

    let mut alive: Vec<(usize, usize)> = programs
        .iter()
        .enumerate()
        .flat_map(|(p, program)| (0..program.profiles.len()).map(move |c| (p, c)))
        .collect();
    for &level in levels {
        let baseline = baseline(path, &canonical, &spec, level)?;
        let mut survivors = Vec::new();
        for (p, c) in alive {
            let program = &programs[p];
            let counts = &program.profiles[c];
            let run = ProfiledRun {
                path,
                program,
                spec: &spec,
                level,
                baseline: &baseline,
                counts,
                label: format!("{}, {} profile", program.key, counts.key),
                finding: format!(
                    "profile-{}-{}-{}-{name}",
                    program.key,
                    counts.key,
                    common::opt_level_name(level)
                ),
            };
            match run.run() {
                Ok(()) => survivors.push((p, c)),
                Err(excluded) if is_profile_finding(&excluded) => return Err(excluded),
                Err(excluded) => refusals.note(excluded),
            }
        }
        alive = survivors;
        if alive.is_empty() {
            return Err(refusals.into_reason());
        }
    }

    let mut covered: Vec<&Program> = alive.iter().map(|&(p, _)| &programs[p]).collect();
    covered.dedup_by_key(|program| program.key);
    let judged = |program: &&Program| program.profiles[0].judged().len();
    Ok(Eligible {
        name,
        sites: covered.iter().map(judged).sum(),
        shapes: covered
            .iter()
            .filter(|program| program.key != "source")
            .map(|program| (program.key, judged(program)))
            .collect(),
        dropped: refusals.into_inner(),
    })
}

fn is_profile_finding(excluded: &Excluded) -> bool {
    matches!(
        excluded,
        Excluded::ProfileChangedOutput { .. }
            | Excluded::ProfileTrapped { .. }
            | Excluded::ProfileCrashed { .. }
    )
}

/// One program under one profile at one level.
struct ProfiledRun<'a> {
    path: &'a Path,
    program: &'a Program,
    spec: &'a Spec,
    level: OptLevel,
    /// The source's output, which calibration found each mutant's to match.
    baseline: &'a Outcome,
    counts: &'a Counts,
    label: String,
    finding: String,
}

impl ProfiledRun<'_> {
    fn evaluate(&self, coverage: &Coverage) -> Evaluation {
        let options = CompilerOptions {
            profile: Some(parsed(coverage)),
            ..self.spec.compiler_options(self.level)
        };
        evaluate_under(self.path, &self.program.text, self.spec, options)
    }

    fn report(&self, detail: &str) -> String {
        format!("{}: {detail}", self.label)
    }

    /// Compile under the whole profile, and reduce what misbehaves back to
    /// the functions whose counts cause it.
    fn run(&self) -> Result<(), Excluded> {
        let level = self.level;
        let (what, seen) = match self.evaluate(&self.counts.coverage) {
            Evaluation::Ran(outcome) => {
                let Some(what) = self.baseline.misbehaviour(&outcome) else {
                    return Ok(());
                };
                // The program without the profile: a difference there is the
                // program's own, not the profile's.
                if let Some(detail) = baseline_moved(
                    self.path,
                    &self.program.text,
                    self.spec,
                    level,
                    self.baseline,
                ) {
                    return Err(Excluded::Nondeterministic {
                        level,
                        detail: self.report(&detail),
                    });
                }
                (what, self.baseline.differences(&outcome).join("; "))
            }
            // Where the program compiles and runs without the profile, a
            // profile that makes the compile fail is as wrong as one that
            // crashes it. Calibration checked that only at the levels it ran.
            Evaluation::CompileError(detail) | Evaluation::Crashed(detail) => {
                baseline(self.path, &self.program.text, self.spec, level)?;
                (Misbehaviour::Crashed, detail)
            }
            Evaluation::OutOfBudget(detail) => {
                return Err(Excluded::ProfileOutOfBudget {
                    level,
                    detail: self.report(&detail),
                });
            }
        };
        let judged = self.counts.judged();
        let total = judged.len();
        let reduced = reduce(judged, &|kept| self.reproduces(kept, what));
        write_finding(&format!("{}.wado", self.finding), &self.program.text);
        write_finding(
            &format!("{}.pgo", self.finding),
            &pgo::to_text(&self.counts.only(&reduced)),
        );
        let functions: Vec<String> = reduced
            .iter()
            .map(|function| self.counts.function_name(function))
            .collect();
        let detail = self.report(&format!(
            "reduced to {} of {total} functions ({}) — {seen}",
            reduced.len(),
            functions.join(", ")
        ));
        Err(match what {
            Misbehaviour::Diverged => Excluded::ProfileChangedOutput { level, detail },
            Misbehaviour::Trapped => Excluded::ProfileTrapped { level, detail },
            Misbehaviour::Crashed => Excluded::ProfileCrashed { level, detail },
        })
    }

    fn reproduces(&self, kept: &[ProfiledFn], what: Misbehaviour) -> bool {
        match self.evaluate(&self.counts.only(kept)) {
            Evaluation::Ran(outcome) => self.baseline.misbehaviour(&outcome) == Some(what),
            Evaluation::CompileError(_) | Evaluation::Crashed(_) => what == Misbehaviour::Crashed,
            Evaluation::OutOfBudget(_) => false,
        }
    }
}

// ---------------------------------------------------------------------------
// Campaign
// ---------------------------------------------------------------------------

/// Keep the `k`-th of `n` interleaved slices of `paths`, as `WADO_EMI_SHARD=k/n`.
///
/// Interleaved, so a shard's cost does not depend on where the expensive
/// sources cluster alphabetically.
fn take_shard<T>(items: Vec<T>, spec: &str) -> Vec<T> {
    let (index, count) = spec
        .split_once('/')
        .unwrap_or_else(|| panic!("WADO_EMI_SHARD must read `k/n`, got `{spec}`"));
    let index: usize = index
        .parse()
        .unwrap_or_else(|e| panic!("WADO_EMI_SHARD index `{index}`: {e}"));
    let count: usize = count
        .parse()
        .unwrap_or_else(|e| panic!("WADO_EMI_SHARD count `{count}`: {e}"));
    assert!(
        index < count,
        "WADO_EMI_SHARD index {index} is out of range for {count} shard(s)"
    );
    items
        .into_iter()
        .enumerate()
        .filter(|(i, _)| i % count == index)
        .map(|(_, item)| item)
        .collect()
}

/// Every `.wado` file under `dir`, the tree below it included when `recursive`.
fn wado_files(dir: &Path, recursive: bool) -> Vec<PathBuf> {
    let entries =
        std::fs::read_dir(dir).unwrap_or_else(|e| panic!("cannot read {}: {e}", dir.display()));
    let mut paths = Vec::new();
    for entry in entries {
        let path = entry.expect("directory entry").path();
        if path.is_dir() {
            // Both hold what a generator wrote, not the package's own source.
            let generated = path.ends_with("build") || path.ends_with("generated");
            if recursive && !generated {
                paths.extend(wado_files(&path, true));
            }
        } else if path.extension().is_some_and(|ext| ext == "wado") {
            paths.push(path);
        }
    }
    paths
}

/// The roots `WADO_EMI_ROOTS` selects by name, all of them by default.
fn selected_roots() -> Vec<Root> {
    let Some(spec) = selection("WADO_EMI_ROOTS") else {
        return ROOTS.to_vec();
    };
    selected(&spec, &ROOTS, Root::name, "corpus root")
}

fn corpus_sources() -> Vec<Source> {
    let filter = selection("WADO_EMI_FILTER").unwrap_or_default();
    let mut sources: Vec<Source> = selected_roots()
        .into_iter()
        .flat_map(|root| {
            wado_files(&root.dir(), root.is_recursive())
                .into_iter()
                .filter(move |path| root.is_subject(path))
                .map(move |path| Source::new(root, path))
        })
        .filter(|source| filter.is_empty() || source.name().contains(filter.as_str()))
        .collect();
    sources.sort_by_key(Source::name);
    if let Some(shard) = selection("WADO_EMI_SHARD") {
        sources = take_shard(sources, &shard);
    }
    if let Some(limit) = selection("WADO_EMI_LIMIT") {
        let limit: usize = limit.parse().expect("WADO_EMI_LIMIT must be a number");
        sources.truncate(limit);
    }
    sources
}

/// The sources the calibration left in `corpus.txt`, all of them.
///
/// The selection knobs act on the calibration, which is what writes this file,
/// so applying them again here would shard an already-sharded list.
fn corpus_subjects() -> Vec<Source> {
    let path = out_dir().join("corpus.txt");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("cannot read {} — calibrate first: {e}", path.display()));
    text.lines()
        .map(|line| {
            let columns: Vec<&str> = line.split_whitespace().collect();
            let [name, _sites, shapes] = columns[..] else {
                panic!("a corpus line reads `name sites shapes`, got `{line}`")
            };
            Source::from_name(name).with_shapes(shapes)
        })
        .collect()
}

/// How many sources to work on at once.
//
// A worker holds a whole compile, and the stdlib's modules peak past a gigabyte
// each, so cores alone oversubscribe a machine with more of them than spare
// memory: 15 workers took 15.4 GB here and the OOM killer ended the run.
fn jobs() -> usize {
    if let Some(jobs) = selection("WADO_EMI_JOBS") {
        return jobs.parse().expect("WADO_EMI_JOBS must be a number");
    }
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get().saturating_sub(1));
    let by_memory = available_gigabytes().map_or(cores, |gigabytes| gigabytes / 2);
    cores.min(by_memory).max(1)
}

/// The memory a worker may be given, in whole gigabytes. `None` where the
/// platform does not answer, which leaves the core count to decide alone.
fn available_gigabytes() -> Option<usize> {
    let meminfo = std::fs::read_to_string("/proc/meminfo").ok()?;
    let line = meminfo
        .lines()
        .find(|line| line.starts_with("MemAvailable:"))?;
    let kilobytes: usize = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kilobytes / (1024 * 1024))
}

#[derive(Default)]
struct Results {
    eligible: Vec<Eligible>,
    excluded: Vec<(String, Excluded)>,
    findings: Vec<(String, Excluded)>,
    /// What each source cost the stage, so material can be weighed against
    /// the sites it brings.
    costs: Vec<(String, Duration)>,
}

/// Silences the panic hook for as long as it is alive.
///
/// The campaign's workers are meant to panic: a mutant that crashes the
/// compiler is a finding, and [`evaluate`] catches it, so the default hook
/// would print a backtrace for every one. Restoring the hook is what keeps a
/// panic raised outside a worker reportable at all.
struct SilencedPanics(Option<Box<dyn Fn(&std::panic::PanicHookInfo<'_>) + Sync + Send + 'static>>);

impl SilencedPanics {
    fn install() -> Self {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| {}));
        Self(Some(previous))
    }
}

impl Drop for SilencedPanics {
    fn drop(&mut self) {
        if let Some(previous) = self.0.take() {
            std::panic::set_hook(previous);
        }
    }
}

/// Run `stage` over `paths` on a pool of workers, and sort what comes back.
///
/// `is_finding` is where the two stages differ: an empty guard that moves the
/// output disqualifies a source, while a payload that moves it is wrong code.
fn campaign(
    subjects: &[Source],
    stage: impl Fn(&Source, &str, &Knobs) -> Result<Eligible, Excluded> + Sync,
    is_finding: impl Fn(&Excluded) -> bool + Sync,
) -> Results {
    let knobs = Knobs::read();
    let total = subjects.len();
    assert!(
        total > 0,
        "no sources left after WADO_EMI_ROOTS / WADO_EMI_FILTER / WADO_EMI_SHARD"
    );

    let results = Mutex::new(Results::default());
    let next = AtomicUsize::new(0);
    let done = AtomicUsize::new(0);

    let _silenced = SilencedPanics::install();

    std::thread::scope(|scope| {
        for _ in 0..jobs().min(total) {
            scope.spawn(|| {
                loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    let Some(subject) = subjects.get(index) else {
                        break;
                    };
                    let source =
                        std::fs::read_to_string(&subject.path).expect("source is readable");
                    let name = subject.name();

                    let started = Instant::now();
                    let outcome = stage(subject, &source, &knobs);
                    let cost = started.elapsed();
                    let finished = done.fetch_add(1, Ordering::Relaxed) + 1;
                    if finished.is_multiple_of(50) {
                        eprintln!("[emi] {finished}/{total}");
                    }

                    let mut results = results.lock().expect("results lock");
                    results.costs.push((name.clone(), cost));
                    match outcome {
                        Ok(eligible) => results.eligible.push(eligible),
                        Err(excluded) if is_finding(&excluded) => {
                            results.findings.push((name, excluded));
                        }
                        Err(excluded) => results.excluded.push((name, excluded)),
                    }
                }
            });
        }
    });

    // Restore the hook before the verdict: an assertion raised under the
    // workers' silence aborts the process instead of failing the test.
    drop(_silenced);

    let mut results = results.into_inner().expect("results lock");
    results.eligible.sort_by(|a, b| a.name.cmp(&b.name));
    results.excluded.sort_by(|a, b| a.0.cmp(&b.0));
    results.findings.sort_by(|(a, _), (b, _)| a.cmp(b));
    results
        .costs
        .sort_by(|(a, a_cost), (b, b_cost)| b_cost.cmp(a_cost).then(a.cmp(b)));
    results
}

/// Calibrate the corpus: keep the sources an empty guard leaves alone.
///
/// `#[ignore]`d because it compiles and runs the whole corpus several times
/// over; run it on demand with `mise run emi-calibrate`.
#[test]
#[ignore = "EMI campaign — minutes to hours over the full corpus"]
fn calibrate_corpus() {
    let subjects = corpus_sources();
    let results = campaign(&subjects, calibrate, is_calibration_finding);
    write_corpus(&results);
    write_report(&results, &subjects, "calibration", INJECTION_SITES);

    assert!(
        results.findings.is_empty(),
        "an unreachable guard crashed the compiler on {} source(s); see the report",
        results.findings.len()
    );
    assert!(
        !results.eligible.is_empty(),
        "calibration left no sources in the corpus"
    );
}

/// Mutate the calibrated corpus: every dead region writes to and reads every
/// binding it can name, and the program must not notice.
///
/// Reads `corpus.txt`, so the calibration runs first.
#[test]
#[ignore = "EMI campaign — minutes to hours over the calibrated corpus"]
fn mutate_corpus() {
    let subjects = corpus_subjects();
    let results = campaign(&subjects, mutate, is_finding);
    write_report(&results, &subjects, "mutation", INJECTION_SITES);

    assert!(
        results.findings.is_empty(),
        "a payload behind an undecidable guard changed {} source(s); see the report",
        results.findings.len()
    );
}

/// Compile the calibrated corpus under profiles, and the program must not
/// notice: a profile moves only what a program costs.
///
/// Reads `corpus.txt`, so the calibration runs first.
#[test]
#[ignore = "EMI campaign — minutes to hours over the calibrated corpus"]
fn profile_corpus() {
    let subjects = corpus_subjects();
    let results = campaign(&subjects, profile, is_profile_finding);
    write_report(&results, &subjects, "profile", "profiled functions");

    assert!(
        results.findings.is_empty(),
        "a profile changed {} source(s); see the report",
        results.findings.len()
    );
}

fn out_dir() -> PathBuf {
    selection("WADO_EMI_OUT").map_or_else(|| repository_root().join("target/emi"), PathBuf::from)
}

fn write_corpus(results: &Results) {
    let dir = out_dir();
    std::fs::create_dir_all(&dir)
        .unwrap_or_else(|e| panic!("cannot create {}: {e}", dir.display()));
    let mut corpus = String::new();
    for eligible in &results.eligible {
        corpus.push_str(&format!(
            "{} {} {}\n",
            eligible.name,
            eligible.sites,
            eligible
                .shapes
                .keys()
                .copied()
                .collect::<Vec<_>>()
                .join(",")
        ));
    }
    std::fs::write(dir.join("corpus.txt"), &corpus).expect("cannot write corpus.txt");
}

const INJECTION_SITES: &str = "injection sites";

/// `unit` names what [`Eligible::sites`] counts in this stage.
fn write_report(results: &Results, subjects: &[Source], stage: &str, unit: &str) {
    let dir = out_dir();
    std::fs::create_dir_all(&dir)
        .unwrap_or_else(|e| panic!("cannot create {}: {e}", dir.display()));

    let total = subjects.len();
    let mut report = String::new();
    let sites: usize = results.eligible.iter().map(|e| e.sites).sum();
    report.push_str(&format!(
        "sources scanned: {total}\neligible: {} ({sites} {unit})\nexcluded: {}\nfindings: {}\n",
        results.eligible.len(),
        results.excluded.len(),
        results.findings.len(),
    ));
    report.push_str(&per_reason(results));
    report.push_str(&per_root(results, subjects, unit));
    report.push_str(&costliest(results, unit));
    report.push_str(&per_shape(results, unit));
    report.push_str(&dropped(results));

    if !results.findings.is_empty() {
        report.push_str("\n=== findings ===\n");
        for (name, excluded) in &results.findings {
            report.push_str(&refusal_line(name, excluded));
        }
    }

    let mut kinds: Vec<&str> = results.excluded.iter().map(|(_, e)| e.kind()).collect();
    kinds.sort_unstable();
    kinds.dedup();
    for kind in kinds {
        let group: Vec<&(String, Excluded)> = results
            .excluded
            .iter()
            .filter(|(_, e)| e.kind() == kind)
            .collect();
        report.push_str(&format!("\n=== {kind} ({}) ===\n", group.len()));
        for (name, excluded) in group {
            report.push_str(&format!("{name}: {}\n", excluded.detail()));
        }
    }

    let path = dir.join(format!("{stage}.txt"));
    std::fs::write(&path, &report).expect("cannot write the report");
    eprintln!(
        "[emi] {} eligible / {total} scanned, {sites} {unit} — {}",
        results.eligible.len(),
        path.display()
    );
}

/// How many sources each reason excluded, most first, so the loss worth
/// winning back leads the report.
fn per_reason(results: &Results) -> String {
    let mut counts: IndexMap<&str, usize> = IndexMap::default();
    for (_, excluded) in &results.excluded {
        *counts.entry(excluded.kind()).or_default() += 1;
    }
    counts.sort_by(|kind_a, a, kind_b, b| b.cmp(a).then(kind_a.cmp(kind_b)));
    let mut out = String::from("\n=== excluded by reason ===\n");
    for (kind, count) in counts {
        out.push_str(&format!("{count:>5}  {kind}\n"));
    }
    out
}

/// What each root contributed, so material that pays for its compile time can
/// be told from material that does not.
fn per_root(results: &Results, subjects: &[Source], unit: &str) -> String {
    let mut out = String::from("\n=== corpus ===\n");
    for root in ROOTS {
        let scanned = subjects.iter().filter(|s| s.root == root).count();
        if scanned == 0 {
            continue;
        }
        let drawn = |name: &str| Source::from_name(name).root == root;
        let eligible: Vec<&Eligible> = results.eligible.iter().filter(|e| drawn(&e.name)).collect();
        let sites: usize = eligible.iter().map(|e| e.sites).sum();
        let excluded = results
            .excluded
            .iter()
            .filter(|(name, _)| drawn(name))
            .count();
        let findings = results.findings.iter().filter(|(n, _)| drawn(n)).count();
        let cost: Duration = results
            .costs
            .iter()
            .filter(|(name, _)| drawn(name))
            .map(|(_, cost)| *cost)
            .sum();
        out.push_str(&format!(
            "{}: {}/{scanned} eligible ({sites} {unit}), {excluded} excluded, {findings} finding(s), {:.0}s\n",
            root.name(),
            eligible.len(),
            cost.as_secs_f64(),
        ));
    }
    out
}

/// The sources that cost the stage most, with the sites each brought: a
/// source dear for its sites is the first to sample or drop.
fn costliest(results: &Results, unit: &str) -> String {
    const SHOWN: usize = 20;
    let mut out = String::from("\n=== costliest sources ===\n");
    for (name, cost) in results.costs.iter().take(SHOWN) {
        let sites = results
            .eligible
            .iter()
            .find(|e| &e.name == name)
            .map_or_else(|| "excluded".to_string(), |e| format!("{} {unit}", e.sites));
        out.push_str(&format!("{:>7.1}s  {name} ({sites})\n", cost.as_secs_f64()));
    }
    out
}

/// What each guard shape survived on, so a shape that costs its compile time
/// without reaching anything is visible.
fn per_shape(results: &Results, unit: &str) -> String {
    let mut out = String::from("\n=== guard shapes ===\n");
    for shape in &SHAPES {
        let reached: Vec<usize> = results
            .eligible
            .iter()
            .filter_map(|e| e.shapes.get(shape.keyword).copied())
            .collect();
        out.push_str(&format!(
            "{}: {} source(s) ({} {unit})\n",
            shape.keyword,
            reached.len(),
            reached.iter().sum::<usize>(),
        ));
    }
    out
}

/// The combinations that fell out of a source the rest carried. The per-shape
/// counts say a shape reached fewer sources; this says which, and why.
fn dropped(results: &Results) -> String {
    let lines: Vec<String> = results
        .eligible
        .iter()
        .flat_map(|e| {
            e.dropped
                .iter()
                .map(move |excluded| refusal_line(&e.name, excluded))
        })
        .collect();
    if lines.is_empty() {
        return String::new();
    }
    format!("\n=== dropped combinations ===\n{}", lines.concat())
}

/// One line per site: offset, the line and column it lands on, the statement
/// kind, and the text that follows it. A site whose text does not look like the
/// statement it claims to be is a span the collector should not have trusted.
fn describe_sites(source: &str, sites: &[Site]) -> String {
    let mut out = String::new();
    for site in sites {
        let before = &source[..site.offset];
        let line = before.matches('\n').count() + 1;
        let column = before.len() - before.rfind('\n').map_or(0, |i| i + 1) + 1;
        let tail: String = source[site.offset..].chars().take(48).collect();
        out.push_str(&format!(
            "{:>7}  {line}:{column}  {:<14} {:?}\n",
            site.offset, site.kind, tail
        ));
    }
    out
}

/// Write the canonical form and the empty-guard mutant of every source
/// `WADO_EMI_FILTER` selects, so a rejection or a divergence can be read as
/// source instead of inferred from a line and column.
///
/// ```sh
/// WADO_EMI_FILTER=if_expression cargo test --workspace --test emi -- --ignored --nocapture dump_mutants
/// ```
#[test]
#[ignore = "inspection aid — writes files, asserts nothing"]
fn dump_mutants() {
    let dir = out_dir().join("dump");
    for subject in corpus_sources() {
        let name = flat_name(&subject.name());
        let source = std::fs::read_to_string(&subject.path).expect("source is readable");
        let Ok(canonical) = wado_compiler::format(&source) else {
            eprintln!("[emi] {name}: the formatter rejected it");
            continue;
        };
        let sites = injection_sites(&canonical);

        let into = dir.join(&name);
        std::fs::create_dir_all(&into)
            .unwrap_or_else(|e| panic!("cannot create {}: {e}", into.display()));
        std::fs::write(into.join("canonical.wado"), &canonical).expect("cannot write canonical");
        for shape in &SHAPES {
            let mutant = inject(&canonical, shape, &sites, "");
            std::fs::write(into.join(format!("mutant-{}.wado", shape.keyword)), &mutant)
                .expect("cannot write mutant");
        }
        std::fs::write(into.join("sites.txt"), describe_sites(&canonical, &sites))
            .expect("cannot write sites");
        eprintln!("[emi] {name}: {} sites — {}", sites.len(), into.display());
    }
}

// ---------------------------------------------------------------------------
// Harness self-tests
// ---------------------------------------------------------------------------

/// The profile stage end to end on one program: its tests' counts key a
/// profile, a reduction keeps only the functions it names, a random profile
/// is rebuilt from its seed, and the program under each computes what it did.
#[test]
fn a_profile_keys_reduces_and_leaves_the_output_alone() {
    const SOURCE: &str = "fn pick(x: i32) -> i32 {
    if x > 100 {
        return 1;
    }
    return 0;
}

fn twice(x: i32) -> i32 {
    return x * 2;
}

test \"pick\" {
    let mut sum = 0;
    for let i of 1..=100 {
        sum += twice(pick(i));
    }
    assert sum == 0;
}
";
    let path = repository_root().join("wado-compiler/tests/fixtures/emi_profile.wado");
    let spec = Root::Fixtures.default_spec();
    let measured = Counts {
        key: "measured".to_string(),
        coverage: measure(&path, SOURCE, &spec, OptLevel::O0).expect("the program measures"),
    };

    let judged = measured.judged();
    let pick = judged
        .iter()
        .find(|function| measured.function_name(function).ends_with("::pick"))
        .expect("the test entered `pick`")
        .clone();
    assert_eq!(judged.len(), 2, "`twice` is judged too");
    let only_pick = Counts {
        key: "reduced".to_string(),
        coverage: measured.only(std::slice::from_ref(&pick)),
    };
    assert_eq!(only_pick.judged(), vec![pick]);

    let marked = |coverage: &Coverage| {
        let options = CompilerOptions {
            profile: Some(parsed(coverage)),
            ..spec.compiler_options(OptLevel::O2)
        };
        compile(&path, SOURCE, &spec, options)
            .expect("the program compiles")
            .marked_regions
    };
    assert!(
        !marked(&measured.coverage).is_empty(),
        "the compile reads the profile under the plans' keys"
    );

    let text = |coverage: &Coverage| pgo::to_text(coverage);
    let random = random_counts(&measured.coverage, 7);
    assert_eq!(text(&random), text(&random_counts(&measured.coverage, 7)));
    assert_ne!(text(&random), text(&random_counts(&measured.coverage, 8)));

    let program = Program {
        key: "source",
        text: SOURCE.to_string(),
        profiles: Vec::new(),
    };
    let level = OptLevel::O2;
    let baseline = baseline(&path, SOURCE, &spec, level).expect("the program runs");
    for counts in [
        measured,
        Counts {
            key: "random".to_string(),
            coverage: random,
        },
    ] {
        let run = ProfiledRun {
            path: &path,
            program: &program,
            spec: &spec,
            level,
            baseline: &baseline,
            counts: &counts,
            label: counts.key.clone(),
            finding: String::new(),
        };
        if let Err(excluded) = run.run() {
            panic!("{}: {}", excluded.kind(), excluded.detail());
        }
    }
}

#[test]
fn every_guard_shape_is_single_line() {
    for shape in &SHAPES {
        assert!(!shape.guard("let x = 1;").contains('\n'));
    }
}

/// The loop shape is what reaches the loop passes, and it must reach them with
/// the payload inside the loop rather than beside it.
#[test]
fn the_loop_shape_puts_the_payload_in_a_loop_body() {
    let source = "fn f(mut n: i32) -> i32 {\n    return n;\n}\n";
    let sites = injection_sites(source);
    let loop_shape = SHAPES
        .iter()
        .find(|shape| shape.keyword == "while")
        .expect("the loop shape");
    let mutant = inject_each(source, loop_shape, &sites, opaque_writes);
    assert!(
        mutant.contains("while builtin::black_box(false) { n = builtin::black_box(n); }"),
        "{mutant}"
    );
    assert_eq!(source.lines().count(), mutant.lines().count());
    wado_compiler::format(&mutant).expect("a mutant must still parse");
}

/// A corpus line carries the shapes calibration left, so the mutation stage
/// does not re-run a shape the source is no oracle for.
#[test]
fn a_corpus_line_names_the_shapes_it_was_calibrated_for() {
    let source = Source::from_name("example/fizzbuzz.wado").with_shapes("while");
    let shapes: Vec<&str> = source.shapes.iter().map(|s| s.keyword).collect();
    assert_eq!(shapes, vec!["while"]);
}

/// A shape that lost a payload the other kept reaches fewer sites, and the
/// report must not credit it with the union.
#[test]
fn the_shape_report_counts_each_shape_s_own_sites() {
    let results = Results {
        eligible: vec![Eligible {
            name: "one.wado".to_string(),
            sites: 10,
            shapes: [("if", 10), ("while", 4)].into_iter().collect(),
            dropped: Vec::new(),
        }],
        ..Results::default()
    };
    let report = per_shape(&results, INJECTION_SITES);
    assert!(
        report.contains("if: 1 source(s) (10 injection sites)"),
        "{report}"
    );
    assert!(
        report.contains("while: 1 source(s) (4 injection sites)"),
        "{report}"
    );
}

#[test]
fn sites_cover_statements_in_bodies_only() {
    let source = r#"global G: i32 = 1;

fn f() -> i32 {
    let a = 1;
    return a;
}

test "t" {
    assert true;
}
"#;
    let sites = injection_sites(source);
    let kinds: Vec<&str> = sites.iter().map(|site| site.kind).collect();
    assert_eq!(kinds, vec!["let", "return", "assert"]);
}

/// A node inside a template interpolation carries a fragment-relative offset
/// (the parser re-lexes `${…}` on its own), so its span is not a position in
/// the file. Such a site must not reach the mutant.
#[test]
fn interpolation_relative_spans_are_dropped() {
    let source = r#"use { println, Stdout } from "core:cli";

fn f(n: i32) with Stdout {
    println(`v: ${if n > 0 { `pos` } else { `neg` }}`);
}
"#;
    assert!(
        guards_parse(source, &injection_sites(source)),
        "a mutant must still parse"
    );
}

/// A guard in front of the `if` an `else if` desugars to would split the chain,
/// so that one position is not a site — while the branches it joins still are.
#[test]
fn else_if_keyword_is_not_a_site() {
    let source = r#"fn f(n: i32) -> i32 {
    if n < 10 {
        return 1;
    } else if n < 20 {
        return 2;
    } else {
        return 3;
    }
}
"#;
    let kinds: Vec<&str> = injection_sites(source).iter().map(|s| s.kind).collect();
    assert_eq!(
        kinds,
        vec!["if", "return", "return", "return"],
        "the statement the chain starts with and each arm's body, but not the \
         `if` an `else if` holds"
    );
}

#[test]
fn injection_preserves_line_count_and_parses() {
    let source = r#"fn f() -> i32 {
    let a = 1;
    return a;
}
"#;
    let sites = injection_sites(source);
    for shape in &SHAPES {
        let mutant = inject(source, shape, &sites, "");
        assert_eq!(source.lines().count(), mutant.lines().count());
        assert_eq!(mutant.matches("black_box").count(), sites.len());
        wado_compiler::format(&mutant).expect("a mutant must still parse");
    }
}

#[test]
fn unsupported_data_key_leaves_the_corpus() {
    let source = "fn f() {}\n\n__DATA__\n{\"stdin\": \"x\"}\n";
    let excluded = Spec::parse(Root::Fixtures, source)
        .err()
        .expect("stdin is not understood");
    assert_eq!(excluded.kind(), "unsupported __DATA__ key");
}

#[test]
fn missing_data_section_runs_the_root_s_world() {
    let fixture = Spec::parse(Root::Fixtures, "fn f() {}\n").expect("a fixture is eligible");
    assert!(fixture.test_world);
    let example = Spec::parse(Root::Example, "fn f() {}\n").expect("an example is eligible");
    assert!(
        !example.test_world,
        "an example exports `run()` for the CLI world"
    );
}

/// The corpus spans roots, so a bare file name no longer identifies a source —
/// `json_test.wado` is both a fixture and a stdlib module.
#[test]
fn a_corpus_name_names_its_root() {
    let source = Source::new(Root::Stdlib, Root::Stdlib.dir().join("core/json_test.wado"));
    assert_eq!(source.name(), "wado-compiler/lib/core/json_test.wado");
    let recovered = Source::from_name(&source.name());
    assert_eq!(recovered.root, Root::Stdlib);
    assert_eq!(recovered.path, source.path);
}

/// Every root must reach the disk: a typo in a directory would otherwise show
/// up as a quietly smaller corpus.
#[test]
fn every_root_draws_material() {
    for root in ROOTS {
        assert!(
            !wado_files(&root.dir(), root.is_recursive()).is_empty(),
            "{} drew nothing from {}",
            root.name(),
            root.dir().display()
        );
    }
}

/// Jade's generated conformance suite is one program of over a thousand tests:
/// the dearest source to calibrate, and out of budget in the stages after.
#[test]
fn generated_sources_are_no_material() {
    let root = Root::Tree("package-jade");
    let generated = root.dir().join("tests/generated");
    assert!(generated.join("suite_test.wado").is_file());
    let files = wado_files(&root.dir(), root.is_recursive());
    assert!(files.iter().all(|path| !path.starts_with(&generated)));
}

/// A stdlib module is material only if the test world runs something in it.
#[test]
fn a_stdlib_module_is_material_only_with_a_test_block() {
    let dir = Root::Stdlib.dir();
    assert!(
        Root::Stdlib.is_subject(&dir.join("core/base64_test.wado")),
        "a module with `test` blocks is a subject"
    );
    assert!(
        !Root::Stdlib.is_subject(&dir.join("core/rt.wado")),
        "a module the test world runs nothing in cannot show a divergence"
    );
}

/// An example is material only if a world enters it — otherwise its baseline
/// fails to compile and the report cannot tell that apart from a regression.
#[test]
fn an_example_is_material_only_if_a_world_enters_it() {
    let dir = Root::Example.dir();
    assert!(
        Root::Example.is_subject(&dir.join("fizzbuzz.wado")),
        "a program with `export fn run` is a subject"
    );
    assert!(
        !Root::Example.is_subject(&dir.join("router_common.wado")),
        "a library the CLI world cannot enter is not material"
    );
    assert!(
        !Root::Example.is_subject(&dir.join("http_server.wado")),
        "a `wasi:http/service` program is not one the CLI world enters"
    );
}

/// The premise of drawing from the stdlib: a module compiled from its own path,
/// rather than as the built-in `core:*` it also is, still runs.
#[test]
fn a_stdlib_module_runs_from_its_own_path() {
    let subject = Source::new(
        Root::Stdlib,
        Root::Stdlib.dir().join("core/base64_test.wado"),
    );
    let source = std::fs::read_to_string(&subject.path).expect("source is readable");
    let spec = Spec::parse(subject.root, &source).expect("the stdlib carries no __DATA__");
    match evaluate(&subject.path, &source, &spec, OptLevel::O0) {
        Evaluation::Ran(outcome) => assert!(
            !outcome.test_failed,
            "the stdlib's own tests must pass: {}",
            outcome.detail
        ),
        Evaluation::CompileError(detail)
        | Evaluation::Crashed(detail)
        | Evaluation::OutOfBudget(detail) => {
            panic!("a stdlib module must compile and run from its own path: {detail}")
        }
    }
}

/// The mutation stage reports a divergence as a finding, so a source whose own
/// output moves has to be told apart from a guard's doing before it becomes one.
#[test]
fn nondeterminism_is_told_apart_from_a_guard_divergence() {
    let source = r#"use { println, Stdout } from "core:cli";
use { MonotonicClock } from "wasi:clocks";

export fn run() with (Stdout, MonotonicClock) {
    let t = MonotonicClock::now();
    println(`${t}`);
}

__DATA__
{}
"#;
    let subject = Source::new(
        Root::Fixtures,
        Root::Fixtures.dir().join("emi_clock_nondeterminism.wado"),
    );
    let excluded = calibrate(&subject, source, &Knobs::read())
        .err()
        .expect("a printed clock reading cannot be an oracle");
    assert_eq!(excluded.kind(), "source is nondeterministic");
}

/// `WADO_EMI_FILTER` selects by substring and `WADO_EMI_LIMIT` truncates the
/// sorted list, so neither can express "the k-th of n". The matrix needs that.
#[test]
fn shards_partition_the_corpus() {
    let paths: Vec<PathBuf> = (0..10)
        .map(|i| PathBuf::from(format!("{i}.wado")))
        .collect();
    let shards: Vec<Vec<PathBuf>> = (0..4)
        .map(|k| take_shard(paths.clone(), &format!("{k}/4")))
        .collect();

    assert_eq!(shards[0], ["0.wado", "4.wado", "8.wado"].map(PathBuf::from));
    let mut union = shards.concat();
    union.sort();
    assert_eq!(union, paths, "every source lands in exactly one shard");
}

/// A statement's span is a claim about the AST, not about the text. An offset
/// that lands inside a string literal still parses once a guard is spliced in,
/// so the parse check cannot see it; a token start can.
#[test]
fn a_position_inside_a_string_literal_is_not_a_token_start() {
    let source = "fn f() -> String {\n    return \"return x;\";\n}\n";
    let starts = token_starts(source);
    assert!(starts.contains(&source.find("return").expect("the statement")));
    assert!(!starts.contains(&source.find("return x;").expect("the text in the literal")));
}

#[test]
fn every_site_is_a_token_start() {
    let source = r#"use { println, Stdout } from "core:cli";

fn f(n: i32) with Stdout {
    println("return n;");
    let s = "let x = 1;";
    println(s);
}
"#;
    let starts = token_starts(source);
    for site in injection_sites(source) {
        assert!(
            starts.contains(&site.offset),
            "site at {} lands inside a token",
            site.offset
        );
    }
}

/// The payload writes to the bindings the dead region can name, so a site has
/// to know which `let mut` are live where it stands — and which have gone out
/// of scope again.
#[test]
fn a_site_sees_the_mutable_bindings_in_scope() {
    let source = r#"fn f(n: i32) -> i32 {
    let mut a = 0;
    let b = 1;
    if n > 0 {
        let mut c = 2;
        a = a + c;
    }
    return a + b;
}
"#;
    let seen: Vec<(&str, Vec<String>)> = injection_sites(source)
        .iter()
        .map(|site| (site.kind, site.mutables.clone()))
        .collect();
    let expected: Vec<(&str, Vec<String>)> = vec![
        ("let", vec![]),
        ("let", vec!["a".into()]),
        ("if", vec!["a".into()]),
        ("let", vec!["a".into()]),
        ("expr", vec!["a".into(), "c".into()]),
        ("return", vec!["a".into()]),
    ];
    assert_eq!(seen, expected);
}

/// The read payload demands no mutability, so a site has to know every binding
/// it may name and not only the assignable ones.
#[test]
fn a_site_sees_the_readable_bindings_in_scope() {
    let source = r#"fn f(n: i32) -> i32 {
    let a = 1;
    let mut b = 2;
    return n + a + b;
}
"#;
    let seen: Vec<(Vec<String>, Vec<String>)> = injection_sites(source)
        .iter()
        .map(|site| (site.mutables.clone(), site.readables.clone()))
        .collect();
    let expected: Vec<(Vec<String>, Vec<String>)> = vec![
        (vec![], vec!["n".into()]),
        (vec![], vec!["n".into(), "a".into()]),
        (vec!["b".into()], vec!["n".into(), "a".into(), "b".into()]),
    ];
    assert_eq!(seen, expected);
}

/// The reference payload makes every binding in scope a referenced place, and
/// takes a `&mut` to an assignable one, the stronger claim the passes must
/// honour.
#[test]
fn the_reference_payload_takes_a_mutable_reference_to_an_assignable_binding() {
    let source = r#"fn f(n: i32) -> i32 {
    let a = 1;
    let mut b = 2;
    return n + a + b;
}
"#;
    let last = injection_sites(source)
        .pop()
        .expect("the return statement is a site");
    assert_eq!(
        opaque_references(&last),
        "builtin::black_box(&n); builtin::black_box(&a); builtin::black_box(&mut b);"
    );
}

/// Referencing or capturing a name an element swap reads would turn the swap
/// back into its desugaring, before the swap and after it.
#[test]
fn no_payload_references_or_captures_a_swapped_name() {
    let source = r#"fn f(mut xs: List<i32>, n: i32) {
    let i = 0;
    [xs[i], xs[1]] = [xs[1], xs[i]];
    let g = || {
        return n;
    };
    let h = |i: i32| {
        return i;
    };
    [n, xs[n]] = [1, 9];
}
"#;
    let sites = injection_sites(source);
    let seen: Vec<(String, String)> = sites
        .iter()
        .map(|site| (opaque_reads(site), opaque_references(site)))
        .collect();
    let read = |names: &str| {
        names
            .split(' ')
            .map(|name| format!("builtin::black_box({name});"))
            .collect::<Vec<_>>()
            .join(" ")
    };
    assert_eq!(
        seen,
        [
            (read("xs n"), read("&n")),
            (read("xs n i"), read("&n")),
            (read("xs n i"), read("&n")),
            (read("n"), read("&n")),
            (read("xs n i g"), read("&n &g")),
            (read("n i g"), read("&n &g")),
            (read("xs n i g h"), read("&n &g &h")),
        ]
    );
}

/// A receiver is a reference parameter like any other to the reference
/// payload, inside the method and the closures it holds, and taken by `&`
/// whatever its kind. The read and write payloads leave it alone.
#[test]
fn the_reference_payload_takes_a_reference_to_the_receiver() {
    let source = r#"struct P { x: i32 }
impl P {
    fn add(&mut self, n: i32) -> i32 {
        let f = || { return self.x + n; };
        return f();
    }
}
"#;
    let sites = injection_sites(source);
    let seen: Vec<(Vec<String>, String)> = sites
        .iter()
        .map(|site| (site.readables.clone(), opaque_references(site)))
        .collect();
    let expected: Vec<(Vec<String>, String)> = vec![
        (
            vec!["n".into()],
            "builtin::black_box(&self); builtin::black_box(&n);".into(),
        ),
        (
            vec!["n".into()],
            "builtin::black_box(&self); builtin::black_box(&n);".into(),
        ),
        (
            vec!["n".into(), "f".into()],
            "builtin::black_box(&self); builtin::black_box(&n); builtin::black_box(&f);".into(),
        ),
    ];
    assert_eq!(seen, expected);
}

/// A name reaches the binding that shadows it, so an outer `let mut` an inner
/// `let` shadows is not assignable — writing to it would not compile.
#[test]
fn a_shadowed_binding_is_answered_for_by_the_one_that_shadows_it() {
    let source = r#"fn f() -> i32 {
    let mut x = 1;
    if x > 0 {
        let x = x + 10;
        assert x == 11;
    }
    return x;
}
"#;
    let site = injection_sites(source)
        .into_iter()
        .find(|site| site.kind == "assert")
        .expect("the assert is a site");
    assert!(site.mutables.is_empty(), "{:?}", site.mutables);
    assert_eq!(site.readables, vec!["x"]);
}

/// A destructuring pattern binds names the same way a plain `let` does, and a
/// `mut` leaf inside one is assignable.
#[test]
fn a_destructured_binding_is_named_by_its_leaves() {
    let source = r#"fn f(p: [i32, i32]) -> i32 {
    let [a, mut b] = p;
    return a + b;
}
"#;
    let last = injection_sites(source)
        .pop()
        .expect("the return statement is a site");
    assert_eq!(last.mutables, vec!["b".to_string()]);
    assert_eq!(last.readables, vec!["p", "a", "b"]);
}

/// A loop, a `match` arm and an `if let` each bind over a body, and those
/// bodies are where the passes the payloads attack do their work.
#[test]
fn a_binding_a_body_is_entered_with_is_in_scope_inside_it() {
    let source = r#"fn f(l: List<i32>, o: Option<i32>) -> i32 {
    for let x of l {
        assert x >= 0;
    }
    match o {
        Some(v) => { assert v >= 0; },
        null => { assert true; },
    }
    if let Some(w) = o {
        assert w >= 0;
    }
    return 0;
}
"#;
    let inner: Vec<Vec<String>> = injection_sites(source)
        .iter()
        .filter(|site| site.kind == "assert")
        .map(|site| site.readables.clone())
        .collect();
    assert_eq!(
        inner,
        vec![
            vec!["l", "o", "x"],
            vec!["l", "o", "v"],
            vec!["l", "o"],
            vec!["l", "o", "w"],
        ]
    );
}

/// A closure may read what it captured — that is just a use — but assigning to
/// a variable has the closure lent it, and one called through a plain `let` or
/// kept then stops compiling, so the write payload stays inside the closure's own scope.
#[test]
fn a_closure_reads_its_captures_and_writes_only_its_own_bindings() {
    let source = r#"fn f(mut n: i32) -> i32 {
    let g = |mut k: i32| -> i32 {
        return k + n;
    };
    return g(1);
}
"#;
    let inside = injection_sites(source)
        .into_iter()
        .find(|site| site.kind == "return" && site.readables.contains(&"k".to_string()))
        .expect("the closure body has a site");
    assert_eq!(inside.mutables, vec!["k".to_string()]);
    assert_eq!(
        inside.readables,
        vec!["n", "k"],
        "`g` is not in scope inside its own initializer"
    );
}

/// The payload the roadmap adds: it reaches a site the write payload leaves
/// empty, which is most of the corpus.
#[test]
fn the_read_payload_reaches_a_site_the_write_payload_cannot() {
    let source = "fn f(n: i32) -> i32 {\n    return n;\n}\n";
    let site = &injection_sites(source)[0];
    assert_eq!(opaque_writes(site), "");
    assert_eq!(opaque_reads(site), "builtin::black_box(n);");
}

/// A finding arrives as a mutant carrying every site at once, so the reduction
/// is what names the guards that actually moved the output.
#[test]
fn reduction_keeps_only_the_sites_that_matter() {
    let sites: Vec<Site> = (0..16)
        .map(|offset| Site {
            offset,
            kind: "let",
            ..Site::default()
        })
        .collect();
    let culprits = [3, 11];
    let reduced = reduce(sites, &|subset| {
        culprits
            .iter()
            .all(|c| subset.iter().any(|site| site.offset == *c))
    });
    assert_eq!(
        reduced.iter().map(|site| site.offset).collect::<Vec<_>>(),
        culprits
    );
}

/// A `mut` parameter is a binding the body can write to just as much as a
/// `let mut`, and for a small function it is often the only one.
#[test]
fn a_mut_parameter_is_in_scope_from_the_first_site() {
    let source = "fn f(mut n: i32, k: i32) -> i32 {\n    n = n + k;\n    return n;\n}\n";
    let seen: Vec<Vec<String>> = injection_sites(source)
        .iter()
        .map(|site| site.mutables.clone())
        .collect();
    assert_eq!(seen, vec![vec!["n".to_string()], vec!["n".to_string()]]);
}

/// A finding arrives as a mutant carrying every site; the guards left after
/// narrowing are the ones a person has to read.
#[test]
fn narrowing_names_the_guards_that_carry_a_finding() {
    let source = "fn f() {\n    let a = 1;\n    let b = 2;\n    let c = 3;\n}\n";
    let sites: Vec<Site> = [13, 28, 43]
        .into_iter()
        .map(|offset| Site {
            offset,
            kind: "let",
            ..Site::default()
        })
        .collect();

    let (reduced, detail) = narrow(source, sites, &|subset| {
        subset.iter().any(|site| site.offset == 28)
    });

    assert_eq!(reduced.len(), 1);
    assert_eq!(reduced[0].offset, 28);
    assert!(detail.contains("1 of 3 sites"), "{detail}");
    assert!(detail.contains("3:5 let"), "{detail}");
}

/// A stage reduces and writes out only what it calls wrong code. Calibration
/// disqualifies a shape whose empty guard moves the output, and reducing one
/// costs a delta-debug per shape and leaves a file that reads as a bug.
#[test]
fn a_stage_reduces_only_what_it_calls_a_finding() {
    let baseline = Outcome {
        stdout: String::new(),
        trapped: false,
        exit_code: Some(0),
        test_failed: false,
        detail: String::new(),
    };
    let spec = Spec {
        test_world: false,
        allocator: "freelist".to_string(),
        root: Root::Fixtures,
    };
    let injection = Injection {
        path: Path::new("never-read.wado"),
        canonical: "fn f() {}\n",
        spec: &spec,
        level: OptLevel::O2,
        baseline: &baseline,
        shape: &SHAPES[0],
        render: &|_| String::new(),
        label: "if guard".to_string(),
        finding: "never-written".to_string(),
        is_finding: is_calibration_finding,
    };

    let excluded = injection.excluded(Misbehaviour::Diverged, &[], "stdout differs");

    let Excluded::GuardChangedOutput { detail, .. } = excluded else {
        panic!("a moved output excludes the shape: {excluded:?}");
    };
    assert_eq!(detail, "if guard: stdout differs");
    assert!(!out_dir().join("findings/never-written").exists());
}

/// A test asserting on a closure's rendered source fails once a guard lands in
/// that source: a verdict the guard flips is reported apart from moved text.
#[test]
fn a_guard_that_flips_a_verdict_is_reported_as_a_trap() {
    let source = r#"fn show(f: fn() -> i32) -> String {
    return `${f:#?}`;
}

test {
    let f = || {
        let n = 1;
        return n;
    };
    assert show(f) == "|| {\n    let n: i32 = 1;\n    return n;\n}";
}
"#;
    let canonical = wado_compiler::format(source).expect("the source formats");
    let spec = Root::Fixtures.default_spec();
    let path = Path::new("closure_source.wado");
    let level = OptLevel::O0;
    let baseline = baseline(path, &canonical, &spec, level).expect("the baseline runs");
    assert!(!baseline.test_failed, "{}", baseline.detail);
    let injection = Injection {
        path,
        canonical: &canonical,
        spec: &spec,
        level,
        baseline: &baseline,
        shape: &SHAPES[0],
        render: &|_| String::new(),
        label: "if guard".to_string(),
        finding: "never-written".to_string(),
        is_finding: is_calibration_finding,
    };

    let excluded = injection
        .run(&injection_sites(&canonical))
        .expect_err("the rendered source moves");
    assert!(
        matches!(excluded, Excluded::GuardTrapped { .. }),
        "{excluded:?}"
    );
}

#[test]
fn a_run_that_spends_its_budget_is_told_apart() {
    let source = "#[timeout(seconds = 1)]\ntest {\n    while builtin::black_box(true) {}\n}\n";
    let spec = Root::Fixtures.default_spec();
    let excluded = baseline(Path::new("never_ends.wado"), source, &spec, OptLevel::O0)
        .err()
        .expect("the baseline never finishes");
    assert!(
        matches!(excluded, Excluded::BaselineOutOfBudget { .. }),
        "{excluded:?}"
    );
}

/// A key that only states what the compiler emits says nothing about the run,
/// so it keeps a fixture in the corpus.
#[test]
fn a_compile_time_expectation_keeps_the_fixture() {
    let source =
        "fn f() {}\n\n__DATA__\n{\"stdout\": \"\", \"wir_scope\": \"f\", \"remarks\": {}}\n";
    assert!(Spec::parse(Root::Fixtures, source).is_ok());
}

/// A benchmark whose every test is skipped has nothing left to run.
#[test]
fn a_source_with_only_skipped_tests_is_no_subject() {
    let tmp = tempfile::tempdir().expect("a temporary directory");
    let fuel_only = tmp.path().join("fuel_only.wado");
    std::fs::write(&fuel_only, "test \"fuel\" {\n    assert 1 == 1;\n}\n").expect("written");
    assert!(!Root::Benchmark.is_subject(&fuel_only));
    assert!(Root::Benchmark.is_subject(&Root::Benchmark.dir().join("sieve/sieve.wado")));
}

/// Reduction keeps the misbehaviour it reduces: a subset whose output moved
/// and whose trap flipped is a trap, never a divergence.
#[test]
fn an_outcome_that_flips_a_trap_is_never_a_divergence() {
    let outcome = |stdout: &str, trapped: bool| Outcome {
        stdout: stdout.to_string(),
        trapped,
        exit_code: None,
        test_failed: false,
        detail: String::new(),
    };
    let baseline = outcome("a", false);
    assert!(baseline.misbehaviour(&outcome("a", false)).is_none());
    assert!(baseline.misbehaviour(&outcome("b", false)) == Some(Misbehaviour::Diverged));
    assert!(baseline.misbehaviour(&outcome("b", true)) == Some(Misbehaviour::Trapped));
}
