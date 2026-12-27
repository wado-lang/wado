//! Output-format abstraction for `wado test`.
//!
//! The pipeline (`test.rs`) drives compile/load/execute purely on data; it
//! reports progress through a [`TestReporter`] rather than printing
//! directly, so different `--format` values can render the same event
//! stream differently (a human-readable log, a tailable heartbeat digest,
//! a TAP document, ...).
//!
//! Events fire live as the pipeline discovers them (per file compiled,
//! per file loaded, per test executed). Totals used for the exit code are
//! always computed by the pipeline itself, independent of which reporter
//! is active — a reporter only decides how to *display* the run, never
//! what counts as success or failure.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use wado_compiler::hashmap::IndexMap;

use crate::markdown_examples;
use crate::rss::live_suffix;
use crate::test::{
    self, CompileFailure, LoadFailure, PackageRun, PackageTotals, TestOutcome, TestResult,
    TodoCompileError,
};
use crate::test_cache::Tally;
use wado_host::sync::lock;
use wado_host::ticker::Ticker;

/// How often the heartbeat reporter re-prints progress while
/// otherwise quiet. A failure/resolved-TODO notice resets this window
/// (see `HeartbeatReporter::announce`) so the next heartbeat doesn't immediately
/// repeat what was just reported.
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(5);

/// Outcome of compiling one file, as seen by a reporter.
pub(crate) enum CompileEvent {
    Ok,
    /// A `#![TODO]` module whose compile error fired as expected.
    TodoModule,
    /// `detail` carries a message for the rare host-side failures (no compile
    /// runtime) that have no per-file compiler diagnostic of their own.
    Failed {
        detail: Option<String>,
    },
}

/// Outcome of loading one compiled file into wasmtime, as seen by a reporter.
pub(crate) enum LoadEvent {
    Ok { test_count: usize },
    Failed { detail: Option<String> },
}

/// What a streaming reporter names again at the end of the run: every
/// compile, load and test outcome that fails it, so the end of a long log
/// says which one did. Sorted, since outcomes arrive in completion order.
#[derive(Default)]
struct FailureRecap {
    compile: Mutex<Vec<(String, Option<String>)>>,
    load: Mutex<Vec<(String, Option<String>)>>,
    test: Mutex<Vec<String>>,
    todo_resolved: Mutex<Vec<String>>,
}

impl FailureRecap {
    fn record_compile(&self, path: &str, detail: Option<&str>) {
        lock(&self.compile).push((path.to_owned(), detail.map(str::to_owned)));
    }

    fn record_load(&self, path: &str, detail: Option<&str>) {
        lock(&self.load).push((path.to_owned(), detail.map(str::to_owned)));
    }

    /// Names the test only: its message, a backtrace as often as not, is
    /// already in its own report.
    fn record_test(&self, result: &TestResult) {
        let section = match result.outcome {
            TestOutcome::Fail => &self.test,
            TestOutcome::TodoResolved => &self.todo_resolved,
            TestOutcome::Pass | TestOutcome::TodoPending => return,
        };
        lock(section).push(format!("{} :: {}", result.file_path, result.display_name));
    }

    fn lines(&self) -> Vec<String> {
        let mut lines = recap_section("compile failures:", &self.compile);
        lines.extend(recap_section("load failures:", &self.load));
        lines.extend(recap_section("test failures:", &self.test));
        lines.extend(recap_section(
            "unexpectedly passed TODO tests:",
            &self.todo_resolved,
        ));
        lines
    }
}

/// A recap entry: what it names, and the detail shown under it.
trait RecapEntry: Ord {
    fn entry(&self) -> (&str, Option<&str>);
}

impl RecapEntry for (String, Option<String>) {
    fn entry(&self) -> (&str, Option<&str>) {
        (&self.0, self.1.as_deref())
    }
}

impl RecapEntry for String {
    fn entry(&self) -> (&str, Option<&str>) {
        (self, None)
    }
}

fn recap_section<T: RecapEntry>(header: &str, section: &Mutex<Vec<T>>) -> Vec<String> {
    let mut section = lock(section);
    section.sort();
    let entries: Vec<(&str, Option<&str>)> = section.iter().map(RecapEntry::entry).collect();
    test::failure_recap_lines(header, &entries)
}

/// Everything a reporter needs to render one package's final result.
/// `totals` is already-computed and authoritative (drives the exit code);
/// the rest is the raw material a batch-style reporter needs to lay out
/// per-file/per-test detail.
pub(crate) struct PackageDoneArgs<'a> {
    pub(crate) pkg_run: &'a PackageRun,
    /// Whether the run tests more than one package, so a batch names its own.
    pub(crate) show_banner: bool,
    pub(crate) totals: &'a PackageTotals,
    pub(crate) test_results: &'a [TestResult],
    pub(crate) todo_compile_errors: &'a [TodoCompileError],
    pub(crate) compile_failures: &'a [CompileFailure],
    pub(crate) load_failures: &'a [LoadFailure],
    pub(crate) no_run: bool,
}

/// Sink for the pipeline's progress events. One instance is constructed
/// per `wado test` invocation and shared (via `Arc`) across every package
/// run and every pipeline worker task. The packages run at once, so the
/// events of one interleave with another's until it is done.
pub(crate) trait TestReporter: Send + Sync {
    fn on_compile(&self, path: &str, event: CompileEvent, duration: Duration);
    fn on_load(&self, path: &str, event: LoadEvent, duration: Duration);
    fn on_test_result(&self, result: &TestResult);
    /// `path` went as `tally` says before, and nothing it read has changed, so
    /// it neither compiles nor runs.
    fn on_cached(&self, path: &str, tally: Tally);
    /// `path` has no `test` block, and the compile of a file importing it
    /// answers for it.
    fn on_imported(&self, path: &str);
    fn on_package_done(&self, args: PackageDoneArgs);
    fn on_run_done(&self, grand: &PackageTotals, multi_pkg: bool, wall: Duration);
    /// The last output of the run, after every summary.
    fn on_recap(&self) {}
    /// The Markdown files the run read, after the tests' recap. The default
    /// recaps the examples that break a rule.
    fn on_markdown(&self, audits: &[markdown_examples::Audit]) {
        let entries: Vec<(&str, Option<&str>)> = audits
            .iter()
            .flat_map(|a| &a.findings)
            .map(|f| (f.at.as_str(), Some(f.why.as_str())))
            .collect();
        for line in test::failure_recap_lines("markdown example failures:", &entries) {
            println!("{line}");
        }
    }
    /// The run's results describe no single tree, because of `why`. Only TAP
    /// has a form for this; the others leave it to the error the caller
    /// prints on stderr.
    fn on_bail_out(&self, _why: &str) {}
    /// The `--coverage` summary, or the profiles `--pgo` wrote, after the run
    /// is done.
    fn on_measured(&self, summary: &str) {
        print!("{summary}");
    }
}

/// Reproduces `wado test`'s original output: per-file compile/load lines
/// streamed live, per-test results and summary sections printed as one
/// batch per package once its pipeline drains.
pub(crate) struct VerboseReporter {
    overall_start: Instant,
}

impl VerboseReporter {
    pub(crate) fn new(overall_start: Instant) -> Self {
        Self { overall_start }
    }

    fn elapsed(&self) -> String {
        test::format_duration(self.overall_start.elapsed())
    }
}

impl TestReporter for VerboseReporter {
    fn on_compile(&self, path: &str, event: CompileEvent, duration: Duration) {
        let elapsed = self.elapsed();
        let dur = test::format_duration(duration);
        match event {
            CompileEvent::Ok => println!("[{elapsed}] Compiled {path} ({dur})"),
            CompileEvent::TodoModule => {
                println!(
                    "[{elapsed}] Compiled {path} (TODO module, compile error expected, {dur})"
                );
            }
            CompileEvent::Failed { detail: None } => {
                eprintln!("[{elapsed}] FAILED to compile {path} ({dur})");
            }
            CompileEvent::Failed { detail: Some(msg) } => {
                eprintln!("[{elapsed}] FAILED to compile {path} ({dur}): {msg}");
            }
        }
    }

    fn on_load(&self, path: &str, event: LoadEvent, duration: Duration) {
        let elapsed = self.elapsed();
        let dur = test::format_duration(duration);
        match event {
            LoadEvent::Ok { .. } => println!("[{elapsed}] Loaded {path} ({dur})"),
            LoadEvent::Failed { detail: None } => {
                eprintln!("[{elapsed}] FAILED to load {path} ({dur})");
            }
            LoadEvent::Failed { detail: Some(msg) } => {
                eprintln!("[{elapsed}] FAILED to load {path} ({dur}): {msg}");
            }
        }
    }

    fn on_test_result(&self, _result: &TestResult) {
        // Verbose prints test results in one batch per package, in
        // `on_package_done` — see the module doc for why.
    }

    fn on_cached(&self, path: &str, tally: Tally) {
        println!("[{}] Cached {path} ({})", self.elapsed(), tally.describe());
    }

    fn on_imported(&self, path: &str) {
        println!("[{}] Imported {path}", self.elapsed());
    }

    fn on_package_done(&self, args: PackageDoneArgs) {
        if args.show_banner {
            println!();
            println!("=== package: {} ===", args.pkg_run.label);
        }
        if args.no_run {
            let todo_entries: Vec<test::TodoEntry> = args
                .todo_compile_errors
                .iter()
                .map(|e| test::TodoEntry {
                    file_path: e.path.clone(),
                    display_name: "#![TODO] module".to_string(),
                    resolved: false,
                })
                .collect();
            test::print_compile_failures_section(args.compile_failures);
            test::print_todo_section(&todo_entries, 0);
            println!();
            test::print_three_axis(args.totals, None);
            return;
        }

        let mut results_by_file: wado_compiler::hashmap::IndexMap<&str, Vec<&TestResult>> =
            wado_compiler::hashmap::IndexMap::default();
        for result in args.test_results {
            results_by_file
                .entry(result.file_path.as_str())
                .or_default()
                .push(result);
        }
        let todo_error_by_path: wado_compiler::hashmap::IndexMap<&str, &TodoCompileError> = args
            .todo_compile_errors
            .iter()
            .map(|e| (e.path.as_str(), e))
            .collect();

        let report =
            test::display_test_results(&args.pkg_run.paths, &results_by_file, &todo_error_by_path);
        test::print_failure_section(&report.fail_entries);
        test::print_todo_section(&report.todo_entries, report.todo_resolved);
        test::print_compile_failures_section(args.compile_failures);
        test::print_load_failures_section(args.load_failures);

        println!();
        test::print_three_axis(args.totals, None);
    }

    fn on_run_done(&self, grand: &PackageTotals, multi_pkg: bool, wall: Duration) {
        let total_dur = test::format_duration(wall);
        if multi_pkg {
            println!();
            println!("=== aggregate ===");
            test::print_three_axis(grand, Some(&total_dur));
        } else {
            for line in test::resource_summary_lines(&total_dur) {
                println!("{line}");
            }
        }
    }
}

/// Shared, atomically-updated counters the heartbeat ticker reads and
/// every trait method writes to. A file counts as "done" the moment its
/// outcome is fully known: immediately on a compile/load failure or a
/// `#![TODO]` compile error, immediately on load with zero test blocks
/// (a SKIP), or once its last test result arrives (tracked via
/// `pending_tests`).
struct HeartbeatState {
    overall_start: Instant,
    total_files: usize,
    files_done: AtomicUsize,
    tests_seen: AtomicU32,
    tests_failed: AtomicU32,
    todo_pending: AtomicU32,
    todo_resolved: AtomicU32,
    skip_files: AtomicUsize,
    pending_tests: Mutex<IndexMap<String, usize>>,
}

impl HeartbeatState {
    fn mark_file_done(&self) {
        self.files_done.fetch_add(1, Ordering::Relaxed);
    }
}

fn print_heartbeat(state: &HeartbeatState) {
    let elapsed = state.overall_start.elapsed();
    let done = state.files_done.load(Ordering::Relaxed);
    let total = state.total_files;
    let tests = state.tests_seen.load(Ordering::Relaxed);
    let failed = state.tests_failed.load(Ordering::Relaxed);
    let todo = state.todo_pending.load(Ordering::Relaxed);
    let resolved = state.todo_resolved.load(Ordering::Relaxed);
    let skip = state.skip_files.load(Ordering::Relaxed);

    let pct = done
        .checked_mul(100)
        .and_then(|p| p.checked_div(total))
        .map_or_else(String::new, |p| format!(" ({p}%)"));
    // File-count-based ETA only: total test count isn't known upfront
    // (a file's test blocks are discovered when it loads), so files are
    // the only axis with a stable denominator to extrapolate from.
    let eta = if done > 0 && done < total {
        let remaining = elapsed.as_secs_f64() / done as f64 * (total - done) as f64;
        format!(" · ETA ~{}s", remaining.round() as u64)
    } else {
        String::new()
    };

    let mut counts = format!("{tests} tests, {failed} failed");
    if todo > 0 {
        counts.push_str(&format!(", {todo} todo"));
    }
    if resolved > 0 {
        counts.push_str(&format!(", {resolved} unexpectedly passed"));
    }
    if skip > 0 {
        counts.push_str(&format!(", {skip} skip"));
    }

    println!(
        "[{}] {done}/{total} files{pct} · {counts}{eta}{}",
        test::format_duration(elapsed),
        live_suffix().unwrap_or_default()
    );
}

/// Tailable default: immediate one-line notices for anything that needs
/// attention (failures, resolved TODOs), a periodic heartbeat digest
/// otherwise, and a final three-axis summary.
pub(crate) struct HeartbeatReporter {
    state: Arc<HeartbeatState>,
    /// Dropped when the run is done, so no heartbeat lands inside the final
    /// output.
    ticker: Mutex<Option<Ticker>>,
    failures: FailureRecap,
}

impl HeartbeatReporter {
    pub(crate) fn new(overall_start: Instant, total_files: usize) -> Self {
        let state = Arc::new(HeartbeatState {
            overall_start,
            total_files,
            files_done: AtomicUsize::new(0),
            tests_seen: AtomicU32::new(0),
            tests_failed: AtomicU32::new(0),
            todo_pending: AtomicU32::new(0),
            todo_resolved: AtomicU32::new(0),
            skip_files: AtomicUsize::new(0),
            pending_tests: Mutex::new(IndexMap::default()),
        });

        print_heartbeat(&state);

        let ticker = Ticker::start(HEARTBEAT_INTERVAL, {
            let state = Arc::clone(&state);
            move || print_heartbeat(&state)
        });

        Self {
            state,
            ticker: Mutex::new(Some(ticker)),
            failures: FailureRecap::default(),
        }
    }

    /// Print an immediate one-line notice and restart the heartbeat's
    /// interval so it doesn't immediately repeat the same information.
    fn announce(&self, line: &str) {
        println!("{line}");
        if let Some(ticker) = lock(&self.ticker).as_ref() {
            ticker.restart();
        }
    }

    fn finish_file_if_done(&self, path: &str) {
        let mut pending = lock(&self.state.pending_tests);
        if let Some(remaining) = pending.get_mut(path) {
            *remaining -= 1;
            if *remaining == 0 {
                pending.swap_remove(path);
                drop(pending);
                self.state.mark_file_done();
            }
        }
    }
}

impl TestReporter for HeartbeatReporter {
    fn on_compile(&self, path: &str, event: CompileEvent, _duration: Duration) {
        match event {
            CompileEvent::Ok => {}
            CompileEvent::TodoModule => self.state.mark_file_done(),
            CompileEvent::Failed { detail } => {
                self.state.mark_file_done();
                self.failures.record_compile(path, detail.as_deref());
                let suffix = detail.map(|d| format!(": {d}")).unwrap_or_default();
                self.announce(&format!("not ok  {path} (compile failed){suffix}"));
            }
        }
    }

    fn on_load(&self, path: &str, event: LoadEvent, _duration: Duration) {
        match event {
            LoadEvent::Ok { test_count: 0 } => {
                self.state.mark_file_done();
                self.state.skip_files.fetch_add(1, Ordering::Relaxed);
            }
            LoadEvent::Ok { test_count } => {
                let mut pending = lock(&self.state.pending_tests);
                pending.insert(path.to_string(), test_count);
            }
            LoadEvent::Failed { detail } => {
                self.state.mark_file_done();
                self.failures.record_load(path, detail.as_deref());
                let suffix = detail.map(|d| format!(": {d}")).unwrap_or_default();
                self.announce(&format!("not ok  {path} (load failed){suffix}"));
            }
        }
    }

    fn on_test_result(&self, result: &TestResult) {
        self.state.tests_seen.fetch_add(1, Ordering::Relaxed);
        self.failures.record_test(result);
        // A reading asked for is shown, even where the digest would stay quiet.
        let announce_metered = |label: &str| {
            if result.fuel.is_some() {
                self.announce(&format!(
                    "{label:<8}{} :: {} ({})",
                    result.file_path,
                    result.display_name,
                    result.cost()
                ));
            }
        };
        match result.outcome {
            TestOutcome::Pass => announce_metered("ok"),
            TestOutcome::Fail => {
                self.state.tests_failed.fetch_add(1, Ordering::Relaxed);
                let cost = result.cost();
                let mut detail = result
                    .error
                    .as_ref()
                    .map(|e| format!("\n  {e}"))
                    .unwrap_or_default();
                if let Some(captured) =
                    test::format_captured_output(&result.stdout, &result.stderr, "  ")
                {
                    detail.push('\n');
                    detail.push_str(&captured);
                }
                self.announce(&format!(
                    "not ok  {} :: {} ({cost}){detail}",
                    result.file_path, result.display_name
                ));
            }
            TestOutcome::TodoPending => {
                self.state.todo_pending.fetch_add(1, Ordering::Relaxed);
                announce_metered("todo");
            }
            TestOutcome::TodoResolved => {
                self.state.todo_resolved.fetch_add(1, Ordering::Relaxed);
                self.announce(&format!(
                    "unexpectedly passed {} :: {} ({})\n  {}",
                    result.file_path,
                    result.display_name,
                    result.cost(),
                    result.resolved_advice()
                ));
            }
        }
        self.finish_file_if_done(&result.file_path);
    }

    /// A cached file is no part of `total_files`, which counts the work the
    /// estimate is made of.
    fn on_cached(&self, _path: &str, tally: Tally) {
        let state = &self.state;
        state
            .tests_seen
            .fetch_add(tally.passed + tally.todo_pending, Ordering::Relaxed);
        state
            .todo_pending
            .fetch_add(tally.todo_pending, Ordering::Relaxed);
    }

    fn on_imported(&self, _path: &str) {
        // The final summary counts it.
    }

    fn on_package_done(&self, _args: PackageDoneArgs) {
        // Everything relevant already streamed live via the other hooks;
        // the authoritative totals are rendered once in `on_run_done`.
    }

    fn on_run_done(&self, grand: &PackageTotals, _multi_pkg: bool, wall: Duration) {
        drop(lock(&self.ticker).take());
        println!();
        test::print_three_axis(grand, Some(&test::format_duration(wall)));
    }

    fn on_recap(&self) {
        for line in self.failures.lines() {
            println!("{line}");
        }
    }
}

/// One YAML diagnostic block (TAP13/14 `---` … `...`), rendered as a
/// literal block scalar so multi-line error text (assertion diagnostics,
/// wasm backtraces) needs no escaping. `indent` is the Test Point's own
/// indentation — the block markers sit at `indent` + 2 spaces, matching
/// the spec's "YAML indented 2 spaces past its Test Point" rule.
fn yaml_block(indent: &str, fields: &[(&str, &str)]) -> Vec<String> {
    let mut lines = vec![format!("{indent}  ---")];
    for (key, value) in fields {
        lines.push(format!("{indent}  {key}: |"));
        for line in value.lines() {
            lines.push(format!("{indent}    {line}"));
        }
    }
    lines.push(format!("{indent}  ..."));
    lines
}

/// `# stdout:`/`# stderr:` comment lines for a test's captured output
/// (see `runtime::create_test_store`) — used for outcomes that don't
/// already carry a YAML diagnostic block (only a `not ok` Fail does).
fn captured_output_comments(stdout: &str, stderr: &str) -> Vec<String> {
    let mut lines = Vec::new();
    if !stdout.is_empty() {
        lines.push("# stdout:".to_string());
        lines.extend(stdout.lines().map(|l| format!("# {l}")));
    }
    if !stderr.is_empty() {
        lines.push("# stderr:".to_string());
        lines.extend(stderr.lines().map(|l| format!("# {l}")));
    }
    lines
}

/// One file's subtest bookkeeping: its declared test count (known once it
/// loads, before any test runs), how many results have arrived, whether
/// any counted as a failure, and its body lines — printed immediately if
/// this file is the active subtest, buffered otherwise.
struct TapFileState {
    test_count: usize,
    seen: usize,
    any_failed: bool,
    opened: bool,
    lines: Vec<String>,
}

/// Serializes concurrent files into one valid nested TAP document.
///
/// TAP's subtest nesting is indentation-based, so only one subtest can be
/// "open" in the output stream at a time — a top-level Test Point from a
/// different, concurrently-finishing file can't be interleaved into the
/// middle of another file's indented block without corrupting the
/// structure. `active` names the file currently allowed to print; every
/// other file's lines buffer in `entries`/`standalone` until their turn.
/// This only serializes *printing* — compilation/loading/execution keep
/// running fully concurrently underneath.
struct TapDoc {
    /// Subtest-bearing files, insertion-ordered. Order of *printing*
    /// doesn't have to match registration order (TAP has no such
    /// requirement) — `advance` just picks the first unopened entry.
    entries: IndexMap<String, TapFileState>,
    /// Fully-formed single-shot Test Points (compile/load failure, skip,
    /// TODO-module) ready to print as soon as it's their turn.
    standalone: VecDeque<String>,
    active: Option<String>,
}

impl TapDoc {
    fn new() -> Self {
        Self {
            entries: IndexMap::default(),
            standalone: VecDeque::new(),
            active: None,
        }
    }

    /// Make as much progress as possible: flush queued standalone points,
    /// then open the next unopened subtest, repeating while the document
    /// is idle. Stops as soon as something is active (waiting on more
    /// test results) or there's nothing left ready to print.
    fn advance(&mut self) {
        loop {
            if self.active.is_some() {
                return;
            }
            if let Some(block) = self.standalone.pop_front() {
                println!("{block}");
                continue;
            }
            let Some(path) = self
                .entries
                .iter()
                .find(|(_, e)| !e.opened)
                .map(|(k, _)| k.clone())
            else {
                return;
            };
            let entry = self.entries.get_mut(&path).expect("path was just found");
            entry.opened = true;
            println!("# Subtest: {path}");
            println!("    1..{}", entry.test_count);
            for line in &entry.lines {
                println!("{line}");
            }
            let done = entry.seen >= entry.test_count;
            self.active = Some(path);
            if done {
                self.close_active();
            }
        }
    }

    fn close_active(&mut self) {
        let Some(path) = self.active.take() else {
            return;
        };
        let entry = self
            .entries
            .swap_remove(&path)
            .expect("active entry exists");
        let point = if entry.any_failed { "not ok" } else { "ok" };
        println!("{point} - {path}");
    }

    fn register_subtest(&mut self, path: String, test_count: usize) {
        self.entries.insert(
            path,
            TapFileState {
                test_count,
                seen: 0,
                any_failed: false,
                opened: false,
                lines: Vec::new(),
            },
        );
        self.advance();
    }

    fn register_standalone(&mut self, block: String) {
        self.standalone.push_back(block);
        self.advance();
    }

    fn record_result(&mut self, path: &str, failed: bool, lines: Vec<String>) {
        let is_active = self.active.as_deref() == Some(path);
        let Some(entry) = self.entries.get_mut(path) else {
            return;
        };
        entry.seen += 1;
        if failed {
            entry.any_failed = true;
        }
        let done = entry.seen >= entry.test_count;
        if is_active {
            for line in &lines {
                println!("{line}");
            }
        } else {
            entry.lines.extend(lines);
        }
        if is_active && done {
            self.close_active();
            self.advance();
        }
    }
}

/// TAP14 output: `TAP version 14` and a leading `1..{file count}` plan
/// (the file count is known upfront from discovery, before anything
/// compiles), one top-level Test Point per file, Markdown included, and — for files with
/// `test` blocks — a `# Subtest:` block nesting each test's own Test
/// Point. `#[TODO]` maps onto TAP's own `TODO` directive (the feature it
/// was modeled on); a TODO test that unexpectedly passes is reported
/// honestly as `ok … # TODO unexpectedly passed` rather than forced to `not ok` —
/// whether that counts as a failure is `wado test`'s own policy (see
/// `on_run_done`/the exit code in `test::run`), not something the raw TAP
/// text should misrepresent. Compile/load progress, the final summary and
/// the `--coverage` summary are `#` comments, which TAP consumers ignore but a human or an agent
/// tailing the stream can still read.
pub(crate) struct TapReporter {
    overall_start: Instant,
    doc: Mutex<TapDoc>,
    failures: FailureRecap,
}

impl TapReporter {
    pub(crate) fn new(overall_start: Instant, total_files: usize) -> Self {
        println!("TAP version 14");
        println!("1..{total_files}");
        Self {
            overall_start,
            doc: Mutex::new(TapDoc::new()),
            failures: FailureRecap::default(),
        }
    }

    fn comment(&self, text: &str) {
        println!(
            "# [{}] {text}",
            test::format_duration(self.overall_start.elapsed())
        );
    }

    fn doc(&self) -> std::sync::MutexGuard<'_, TapDoc> {
        lock(&self.doc)
    }
}

impl TestReporter for TapReporter {
    fn on_compile(&self, path: &str, event: CompileEvent, duration: Duration) {
        let dur = test::format_duration(duration);
        let rss = live_suffix().unwrap_or_default();
        match event {
            CompileEvent::Ok => self.comment(&format!("Compiled {path} ({dur}){rss}")),
            CompileEvent::TodoModule => {
                self.comment(&format!(
                    "Compiled {path} (TODO module, compile error expected, {dur}){rss}"
                ));
                self.doc().register_standalone(format!(
                    "ok - {path} # TODO module compile error expected"
                ));
            }
            CompileEvent::Failed { detail } => {
                self.comment(&format!("FAILED to compile {path} ({dur}){rss}"));
                self.failures.record_compile(path, detail.as_deref());
                let mut block = vec![format!("not ok - {path} (compile failed)")];
                if let Some(msg) = detail {
                    block.extend(yaml_block("", &[("message", &msg)]));
                }
                self.doc().register_standalone(block.join("\n"));
            }
        }
    }

    fn on_load(&self, path: &str, event: LoadEvent, duration: Duration) {
        let dur = test::format_duration(duration);
        match event {
            LoadEvent::Ok { test_count: 0 } => {
                self.comment(&format!("Loaded {path} ({dur})"));
                self.doc()
                    .register_standalone(format!("ok - {path} # SKIP no test blocks"));
            }
            LoadEvent::Ok { test_count } => {
                self.comment(&format!("Loaded {path} ({dur})"));
                self.doc().register_subtest(path.to_string(), test_count);
            }
            LoadEvent::Failed { detail } => {
                self.comment(&format!("FAILED to load {path} ({dur})"));
                self.failures.record_load(path, detail.as_deref());
                let mut block = vec![format!("not ok - {path} (load failed)")];
                if let Some(msg) = detail {
                    block.extend(yaml_block("", &[("message", &msg)]));
                }
                self.doc().register_standalone(block.join("\n"));
            }
        }
    }

    fn on_test_result(&self, result: &TestResult) {
        self.failures.record_test(result);
        let cost = result.cost();
        let name = &result.display_name;
        let (mut lines, failed) = match result.outcome {
            TestOutcome::Pass => (vec![format!("ok - {name} ({cost})")], false),
            TestOutcome::Fail => {
                let mut l = vec![format!("not ok - {name} ({cost})")];
                let mut fields: Vec<(&str, &str)> = Vec::new();
                if let Some(ref msg) = result.error {
                    fields.push(("message", msg));
                }
                if !result.stdout.is_empty() {
                    fields.push(("stdout", &result.stdout));
                }
                if !result.stderr.is_empty() {
                    fields.push(("stderr", &result.stderr));
                }
                if !fields.is_empty() {
                    l.extend(yaml_block("", &fields));
                }
                (l, true)
            }
            TestOutcome::TodoPending => (vec![format!("not ok - {name} ({cost}) # TODO")], false),
            TestOutcome::TodoResolved => (
                vec![
                    format!("ok - {name} ({cost}) # TODO unexpectedly passed"),
                    format!("# {}", result.resolved_advice()),
                ],
                false,
            ),
        };
        // Non-failing outcomes have no YAML block to carry captured output,
        // so surface it as plain comments instead (Fail already folded it
        // into the block above, alongside the failure message).
        if !matches!(result.outcome, TestOutcome::Fail) {
            lines.extend(captured_output_comments(&result.stdout, &result.stderr));
        }
        // One subtest nesting level: 4-space indent on every body line,
        // diagnostic blocks included.
        for line in &mut lines {
            *line = format!("    {line}");
        }
        self.doc().record_result(&result.file_path, failed, lines);
    }

    fn on_cached(&self, path: &str, tally: Tally) {
        self.doc()
            .register_standalone(format!("ok - {path} # SKIP cached: {}", tally.describe()));
    }

    fn on_imported(&self, path: &str) {
        self.doc().register_standalone(format!(
            "ok - {path} # SKIP no test blocks; compiled with a file that imports it"
        ));
    }

    fn on_package_done(&self, _args: PackageDoneArgs) {
        // Everything streams live through the other hooks; there's no
        // per-package concept in a single TAP document.
    }

    fn on_run_done(&self, grand: &PackageTotals, _multi_pkg: bool, wall: Duration) {
        let wall_str = test::format_duration(wall);
        for line in test::format_three_axis_lines(grand, Some(&wall_str)) {
            self.comment(&line);
        }
    }

    fn on_recap(&self) {
        for line in self.failures.lines() {
            if !line.is_empty() {
                self.comment(&line);
            }
        }
    }

    fn on_markdown(&self, audits: &[markdown_examples::Audit]) {
        let mut doc = self.doc();
        for audit in audits {
            if audit.findings.is_empty() {
                doc.register_standalone(format!("ok - {}", audit.path));
                continue;
            }
            let message = audit
                .findings
                .iter()
                .map(|f| format!("{}: {}", f.at, f.why))
                .collect::<Vec<_>>()
                .join("\n");
            let mut block = vec![format!("not ok - {}", audit.path)];
            block.extend(yaml_block("", &[("message", &message)]));
            doc.register_standalone(block.join("\n"));
        }
    }

    fn on_bail_out(&self, why: &str) {
        println!("Bail out! {why}");
    }

    fn on_measured(&self, summary: &str) {
        for line in summary.lines() {
            self.comment(line);
        }
    }
}
