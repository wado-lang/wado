//! The library of the `wado-compiler-tests` package: utilities its test
//! targets share, for:
//! - Compiler hosts, re-exported: `in_memory_host` from `wado-lsp`, `StubHost`
//!   from `wado-host`
//! - Wasmtime engine configuration
//! - WASI context setup
//! - Test fixture parsing (__DATA__ sections)
//! - Tokio runtime management

use std::collections::BTreeMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use mimalloc::MiMalloc;
use wasmtime::component::{Component, ComponentExportIndex, Func, Instance, Linker, ResourceTable};
use wasmtime::{
    AsContextMut, Config, Engine, InstanceAllocationStrategy, PoolingAllocationConfig, Store,
};
use wasmtime_wasi::{FsPerms, WasiCtx, WasiCtxBuilder, WasiCtxView, WasiView};
use wasmtime_wasi_http::{
    Error as HttpError, RequestOptions, WasiBody, WasiHttpCtx, WasiHttpCtxView, WasiHttpHooks,
    WasiHttpView,
};
use wasmtime_wasi_tls::{
    Error as WasiTlsError, TlsProvider, TlsStream, TlsTransport, WasiTlsCtx, WasiTlsCtxBuilder,
    WasiTlsCtxView, WasiTlsView,
};

use wado_compiler::ast::TodoMark;
use wado_compiler::parallel::{STACK_SIZE, join_own_pool};
use wado_compiler::world_registry::WorldSurface;
use wado_compiler::{
    CompileError, CompileFailure, CompilerHost, CompilerOptions, Diagnostic, EntryName,
    InMemoryCompilerHost, OptLevel,
};
use wado_host::engine::{default_config, guest_store};
use wado_host::fixture::FIXTURE_THREADS;
pub use wado_host::fixture::opt_level_name;
use wado_host::fuel::meter_fuel;
use wado_host::kiln::local::run_local_generators;
use wado_host::random::fixed_seed;
use wado_host::read_log::ReadLog;
use wado_host::sync::current_thread_runtime;
pub use wado_host::test_host::TestReport;
use wado_host::test_host::add_coverage_to_linker;
use wado_host::timezone;
pub use wado_host::tls_trust::install_default_crypto_provider;
pub use wado_host::{HostStubs, StubHost};
pub use wado_lsp::test_support::in_memory_host;

/// The allocator `wado` compiles with, which costs these compiles far less than
/// the system's.
#[global_allocator]
static GLOBAL: MiMalloc = MiMalloc;

/// Whether a diagnostic of `severity` fails the compile.
fn is_error(severity: wado_compiler::Severity) -> bool {
    use wado_compiler::Severity;
    matches!(severity, Severity::Error | Severity::Fatal)
}

/// What the compile reports from one error on: the report it prints when that
/// error comes first, header and position on it, and every later error after.
/// Only the first error of a report carries the header, so reading each error
/// as the first reads them all alike.
pub struct ErrorReport {
    pub text: String,
    /// How much of `text` is the first error.
    pub own: usize,
    /// How much of `text` is the name of the file heading it.
    pub file: usize,
}

impl ErrorReport {
    /// Where `expected` first occurs in `text` past the file name heading it.
    /// An occurrence wholly inside that name is the fixture's own name, not
    /// what the compile reported.
    fn found_at(&self, expected: &str) -> Option<usize> {
        self.text
            .match_indices(expected)
            .map(|(at, _)| at)
            .find(|at| at + expected.len() > self.file)
    }

    /// Whether `expected` occurs in the report.
    pub fn contains(&self, expected: &str) -> bool {
        self.found_at(expected).is_some()
    }

    /// Whether `expected` first occurs in the report beginning at its first
    /// error. An expectation may span several errors, and is counted at the
    /// one it begins at.
    pub fn begins(&self, expected: &str) -> bool {
        self.found_at(expected).is_some_and(|at| at < self.own)
    }
}

/// The file a report headed by `d` names: the one its span is in (the actual
/// error location) over `filename` (the entry module).
fn report_file(d: &Diagnostic, filename: Option<&str>) -> Option<String> {
    d.span
        .as_ref()
        .map(|s| s.file.clone())
        .filter(|file| !file.is_empty())
        .or_else(|| filename.map(String::from))
}

/// Convert a `Bail` + host diagnostics into a `CompileError` for test backward compat
pub fn bail_to_compile_error(diagnostics: &[Diagnostic], filename: Option<&str>) -> CompileError {
    use wado_compiler::Code;

    // Filter to only error/fatal diagnostics (skip span tracking and debug messages)
    let errors: Vec<_> = diagnostics
        .iter()
        .filter(|d| is_error(d.severity))
        .collect();

    if let Some(d) = errors.first() {
        let fname = report_file(d, filename);
        let code = d.code;
        let message = d.message.clone();
        let line = d.span.as_ref().map_or(0, |s| s.line);
        let column = d.span.as_ref().map_or(0, |s| s.column);

        // Map diagnostic code to CompileError variant
        if code == Code::InvalidSyntax && message.starts_with("lexer error:") {
            CompileError::Lexer {
                message: message.trim_prefix("lexer error: ").to_string(),
                line,
                column,
                filename: fname,
            }
        } else if code == Code::InvalidSyntax && message.starts_with("parse error:") {
            CompileError::Parser {
                message: message.trim_prefix("parse error: ").to_string(),
                line,
                column,
                filename: fname,
                is_todo_module: false,
            }
        } else {
            // Only the first diagnostic's span reaches the header, so every
            // later one carries its own: two faults reading alike would
            // otherwise render as one message repeated.
            let all_messages: Vec<String> = errors
                .iter()
                .enumerate()
                .map(|(i, d)| match &d.span {
                    Some(s) if i > 0 => format!("{}:{}: {}", s.line, s.column, d.message),
                    _ => d.message.clone(),
                })
                .collect();
            CompileError::Analyzer {
                message: all_messages.join("; "),
                line,
                column,
                filename: fname,
            }
        }
    } else {
        CompileError::Analyzer {
            message: "compilation failed".to_string(),
            line: 0,
            column: 0,
            filename: filename.map(String::from),
        }
    }
}

/// Run `future` to completion on a pooled [`runtime`].
pub fn block_on<F: Future>(future: F) -> F::Output {
    runtime().block_on(future)
}

/// Runtimes returned by [`runtime`], waiting to be handed out again.
static RUNTIME_POOL: OnceLock<Mutex<Vec<tokio::runtime::Runtime>>> = OnceLock::new();

/// A runtime lent to one caller, returned to the pool when dropped.
pub struct PooledRuntime(Option<tokio::runtime::Runtime>);

impl std::ops::Deref for PooledRuntime {
    type Target = tokio::runtime::Runtime;

    fn deref(&self) -> &Self::Target {
        self.0.as_ref().expect("runtime is taken only on drop")
    }
}

impl Drop for PooledRuntime {
    fn drop(&mut self) {
        let rt = self.0.take().expect("runtime is taken only once");
        RUNTIME_POOL
            .get_or_init(Default::default)
            .lock()
            .expect("runtime pool is not poisoned")
            .push(rt);
    }
}

/// A runtime this caller has to itself for as long as it holds the handle.
///
/// Sharing one across tests serialises them on its scheduler core, and the core
/// owns the timer wheel: a caller without it can drive its own future but
/// cannot advance a timer, so a guest awaiting a 1 ms sleep waits on whichever
/// fixture holds the core.
///
/// Pooled because libtest gives each test its own thread: one per test rebuilds
/// a scheduler thousands of times, one per thread never frees them. The pool
/// settles at the runner's concurrency, and its lock is held only to hand a
/// runtime over.
pub fn runtime() -> PooledRuntime {
    let pooled = RUNTIME_POOL
        .get_or_init(Default::default)
        .lock()
        .expect("runtime pool is not poisoned")
        .pop();
    PooledRuntime(Some(pooled.unwrap_or_else(current_thread_runtime)))
}

// ---------------------------------------------------------------------------
// Compile worker pool
// ---------------------------------------------------------------------------

/// A closure a compile worker runs, having captured its own result channel.
type CompileJob = Box<dyn FnOnce() + Send>;

/// The handle a job is queued through; dropping every clone ends the thread.
type CompileWorker = std::sync::mpsc::Sender<CompileJob>;

/// The workers not currently running a job, most recently used last.
static IDLE_COMPILE_WORKERS: OnceLock<Mutex<Vec<CompileWorker>>> = OnceLock::new();

fn idle_compile_workers() -> std::sync::MutexGuard<'static, Vec<CompileWorker>> {
    IDLE_COMPILE_WORKERS
        .get_or_init(Default::default)
        .lock()
        .expect("compile worker pool is not poisoned")
}

/// Take a compile worker, spawning one if none is idle.
///
/// A compile seeds from a thread-local stdlib snapshot that is not cheap to
/// build, and libtest gives each test its own thread. A worker keeps its
/// snapshot for the rest of the run.
fn take_compile_worker() -> CompileWorker {
    if let Some(worker) = idle_compile_workers().pop() {
        return worker;
    }

    let (sender, receiver) = std::sync::mpsc::channel::<CompileJob>();
    std::thread::Builder::new()
        .name("wado-compile".to_string())
        .stack_size(STACK_SIZE)
        .spawn(move || {
            join_own_pool(FIXTURE_THREADS);
            while let Ok(job) = receiver.recv() {
                job();
            }
        })
        .expect("compile worker spawns");
    sender
}

/// Run `f` on a compile worker and hand back what it returned, re-raising a
/// panic on the calling thread so libtest still attributes it to the test.
pub fn on_compile_worker<R: Send + 'static>(f: impl FnOnce() -> R + Send + 'static) -> R {
    let worker = take_compile_worker();
    let returning = worker.clone();
    let (sender, receiver) = std::sync::mpsc::channel();
    let job: CompileJob = Box::new(move || {
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
        // Idle again before the caller wakes, so a caller that compiles twice
        // in a row reuses this worker. Not after a panic: the unwind left this
        // thread's snapshot in a state every later compile here would seed
        // from, so drop the sender and let the thread end with it.
        if outcome.is_ok() {
            idle_compile_workers().push(returning);
        }
        let _ = sender.send(outcome);
    });
    worker
        .send(job)
        .expect("a compile worker outlives the job handed to it");
    match receiver.recv().expect("a compile worker answers every job") {
        Ok(value) => value,
        Err(payload) => std::panic::panic_any(InternalCompilerError(
            panic_message(payload.as_ref()).to_string(),
        )),
    }
}

/// A panic in the compiler, raised as a typed payload so a `#![TODO]` module's
/// catch can tell it from the failure the mark expects: an ICE is never
/// pending. Whoever catches it re-panics with [`Display`], since libtest
/// captures output per thread and the worker's own message landed under no test.
#[derive(Debug)]
pub struct InternalCompilerError(pub String);

impl std::fmt::Display for InternalCompilerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "compile worker panicked: {}", self.0)
    }
}

/// The text a panic payload carries, for the two shapes `panic!` produces,
/// and a placeholder for anything else.
pub fn panic_message(payload: &(dyn std::any::Any + Send)) -> &str {
    payload
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| payload.downcast_ref::<&str>().copied())
        .unwrap_or("(non-string panic payload)")
}

/// What a fixture compile carries back off the worker.
///
/// [`wado_compiler::CompileResult`] is `!Send`, its AST and WIT snapshot holding
/// `Rc`s, so the worker keeps it and returns only what a fixture asserts on.
pub struct CompiledFixture {
    /// The component bytes, or the compile error as the fixture would print it.
    pub wasm: Result<Vec<u8>, String>,
    /// The WIR unparsed to text, when the compile was asked to retain it.
    pub wir_text: Option<String>,
    pub warnings: Vec<CapturedDiagnostic>,
    pub errors: Vec<CapturedDiagnostic>,
    /// [`CapturedCompile::error_reports`].
    pub error_reports: Vec<ErrorReport>,
    pub remarks: Vec<String>,
    /// [`wado_compiler::CompileResult::marked_regions`], empty on a failed
    /// compile.
    pub marked_regions: Vec<String>,
}

/// Compile a fixture on a compile worker, unparsing its WIR there when
/// [`CompilerOptions::retain_wir`] asked for it. `reads` records what the
/// compile reads beyond `source`.
pub fn compile_fixture_on_worker(
    path: PathBuf,
    source: String,
    options: CompilerOptions,
    stubs: HostStubs,
    reads: Arc<ReadLog>,
) -> CompiledFixture {
    let unparse_wir = options.retain_wir;
    on_compile_worker(move || {
        let host = StubHost::new(source_dir(&path))
            .with_stubs(stubs)
            .recording(reads);
        let CapturedCompile {
            result,
            warnings,
            errors,
            error_reports,
            remarks,
        } = compile_on(&host, &path, &source, options, None);
        let (wasm, wir_text, marked_regions) = match result {
            Ok(compiled) => {
                let wir_text = unparse_wir.then(|| {
                    wado_compiler::wir_unparse::unparse_wir(
                        compiled
                            .wir_package
                            .as_ref()
                            .expect("retain_wir keeps the WIR package"),
                    )
                });
                (Ok(compiled.wasm), wir_text, compiled.marked_regions)
            }
            Err(error) => (Err(error.to_string()), None, Vec::new()),
        };
        CompiledFixture {
            wasm,
            wir_text,
            warnings,
            errors,
            error_reports,
            remarks,
            marked_regions,
        }
    })
}

/// Shared wasmtime Engine for all tests (initialized once)
static ENGINE: OnceLock<Engine> = OnceLock::new();

/// Default timeout for e2e test execution (5 seconds).
pub const DEFAULT_TIMEOUT_MS: u64 = 5000;

/// Epoch tick interval for wasmtime's epoch-based interruption.
/// Coarser interval (1s) reduces thread wake-ups; up to 1s of overshoot is acceptable
/// since timeouts only fire on runaway tests.
const EPOCH_INTERVAL_MS: u64 = 1000;

/// Epoch ticks covering `timeout_ms` of wall time. The ticker is free-running,
/// so a store gets between `ticks - 1` and `ticks` intervals depending on where
/// its creation falls between two ticks. At least one tick, so a timeout under
/// the interval still bounds the run.
pub fn epoch_deadline_ticks(timeout_ms: u64) -> u64 {
    (timeout_ms / EPOCH_INTERVAL_MS).max(1)
}

/// Guest instructions a test may execute before wasmtime traps it.
///
/// Measured with `WADO_TEST_FUEL_REPORT=1` across every execution path: a test
/// world's heaviest spends 2.4M, a CLI world runs a whole program and reaches
/// 140M. Four times that ceiling still catches a loop that never ends.
pub const DEFAULT_FUEL: u64 = 600_000_000;

/// The share of [`DEFAULT_FUEL`] that `timeout_ms` buys, so a site raising its
/// budget raises both limits together.
pub fn fuel_for_timeout(timeout_ms: u64) -> u64 {
    DEFAULT_FUEL.saturating_mul(timeout_ms.max(1)) / DEFAULT_TIMEOUT_MS
}

/// Set `WADO_TEST_FUEL_REPORT=1` to print each test's fuel use. Calibrating
/// [`DEFAULT_FUEL`] needs the distribution, not a guess.
pub fn report_fuel(label: &str, consumed: u64) {
    if std::env::var_os("WADO_TEST_FUEL_REPORT").is_some() {
        println!("FUEL {consumed} {label}");
    }
}

/// Bound a store by `timeout_ms`: fuel for the guest's own work, the epoch for
/// a host call that never returns and so spends no fuel.
///
/// The engine turns on both mechanisms, and each traps a store that never sets
/// its limit — fuel starts at zero, an unset epoch deadline is already reached.
/// Every store goes through here so neither can be half-configured.
pub fn limit_store<T>(store: &mut Store<T>, timeout_ms: u64) {
    store
        .set_fuel(fuel_for_timeout(timeout_ms))
        .expect("fuel is enabled on the engine");
    store.set_epoch_deadline(epoch_deadline_ticks(timeout_ms));
}

/// The guest spent the budget [`limit_store`] gave it. Not a trap: a run that
/// never ends would otherwise satisfy an expected trap, so every runner returns
/// it as this error, and a caller that must tell it apart downcasts to it.
#[derive(Debug)]
pub struct BudgetExhausted(pub String);

impl std::fmt::Display for BudgetExhausted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "the guest ran out of its fuel or time budget: {}",
            self.0
        )
    }
}

impl std::error::Error for BudgetExhausted {}

/// Whether `e` is the trap one of [`limit_store`]'s limits raises.
fn is_budget_exhausted(e: &wasmtime::Error) -> bool {
    matches!(
        e.downcast_ref::<wasmtime::Trap>(),
        Some(wasmtime::Trap::OutOfFuel | wasmtime::Trap::Interrupt)
    )
}

/// Report what the guest spent of the budget `limit_store` gave it, given the
/// same `timeout_ms`.
pub fn report_fuel_used<T>(store: &mut Store<T>, label: &str, timeout_ms: u64) {
    let budget = fuel_for_timeout(timeout_ms);
    report_fuel(label, budget.saturating_sub(store.get_fuel().unwrap_or(0)));
}

/// What `wado` runs a program with, at minimal Cranelift optimization for
/// faster compilation. [`engine`] adds metering and backtraces on top,
/// [`capped_engine`] a pooling memory cap.
fn base_config() -> Config {
    default_config(wasmtime::OptLevel::None)
}

/// An engine whose guest linear memory is capped at `memory_cap` bytes, so an
/// unreclaimed payload cannot hide in address space. Under `freelist` it also
/// traps on double-free, catching an over-eager free.
pub fn capped_engine(memory_cap: usize) -> Engine {
    let mut pooling = PoolingAllocationConfig::default();
    pooling.max_memory_size(memory_cap);
    pooling.total_memories(16);
    pooling.total_core_instances(64);
    pooling.total_component_instances(16);

    let mut config = base_config();
    // The pool caps the GC heap too, which `default_config`'s start overruns.
    // Zero is wasmtime's own default.
    config.gc_heap_initial_size(0);
    config.allocation_strategy(InstanceAllocationStrategy::Pooling(pooling));
    Engine::new(&config).expect("build capped engine")
}

/// Get or initialize the shared wasmtime Engine for all tests.
/// The engine meters fuel and enables epoch interruption; a background thread
/// increments the epoch every `EPOCH_INTERVAL_MS`. Stores take both limits from
/// [`limit_store`].
pub fn engine() -> &'static Engine {
    ENGINE.get_or_init(|| {
        let mut config = base_config();
        config.wasm_backtrace_details(wasmtime::WasmBacktraceDetails::Enable);
        // Enable epoch-based interruption for timeout enforcement
        config.epoch_interruption(true);
        // Meter guest execution. Fuel prices the operators the guest actually
        // runs, so a test that waits on a host call spends none of it — the
        // budget bounds runaway guest work without charging for wall time the
        // guest did not consume.
        meter_fuel(&mut config);
        let engine = Engine::new(&config).expect("Failed to create wasmtime Engine");

        // Start background epoch ticker thread
        let engine_clone = engine.clone();
        std::thread::spawn(move || {
            loop {
                std::thread::sleep(std::time::Duration::from_millis(EPOCH_INTERVAL_MS));
                engine_clone.increment_epoch();
            }
        });

        engine
    })
}

/// Backward-compat aliases
pub fn cli_engine() -> &'static Engine {
    engine()
}

pub fn http_engine() -> &'static Engine {
    engine()
}

/// Mock spec for a single outgoing HTTP response
#[derive(Debug, Clone, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutgoingMockResponse {
    /// HTTP status code (default: 200)
    #[serde(default = "default_status_200")]
    pub status: u16,

    /// Response body as UTF-8 string (default: empty)
    #[serde(default)]
    pub body: String,

    /// Response headers as `[[name, value], ...]`
    #[serde(default)]
    pub headers: Vec<[String; 2]>,
}

fn default_status_200() -> u16 {
    200
}

impl Default for OutgoingMockResponse {
    fn default() -> Self {
        Self {
            status: 200,
            body: String::new(),
            headers: Vec::new(),
        }
    }
}

/// HTTP context for tests that supports outgoing request mocking.
///
/// Mock entries are keyed by URL pattern (matched against request URI).
pub struct TestHttpCtx {
    /// Mock responses keyed by URL (exact match against full request URI)
    pub mocks: indexmap::IndexMap<String, OutgoingMockResponse>,
}

impl Default for TestHttpCtx {
    fn default() -> Self {
        Self::new()
    }
}

impl TestHttpCtx {
    pub fn new() -> Self {
        Self {
            mocks: indexmap::IndexMap::new(),
        }
    }
}

impl WasiHttpHooks for TestHttpCtx {
    fn send_request(
        &mut self,
        request: http::Request<WasiBody>,
        _options: Option<RequestOptions>,
        _fut: Box<dyn Future<Output = Result<(), HttpError>> + Send>,
    ) -> Box<
        dyn Future<
                Output = Result<
                    (
                        http::Response<WasiBody>,
                        Box<dyn Future<Output = Result<(), HttpError>> + Send>,
                    ),
                    HttpError,
                >,
            > + Send,
    > {
        use http_body_util::BodyExt;

        let uri = request.uri().to_string();

        // Try exact URI match first, then try matching by path only
        let mock = self
            .mocks
            .get(&uri)
            .or_else(|| {
                let path = request
                    .uri()
                    .path_and_query()
                    .map(http::uri::PathAndQuery::as_str)
                    .unwrap_or("/");
                self.mocks.get(path)
            })
            .cloned();

        match mock {
            Some(mock_resp) => {
                let mut builder = http::Response::builder().status(mock_resp.status);
                for [name, value] in &mock_resp.headers {
                    builder = builder.header(name.as_str(), value.as_str());
                }
                let body =
                    http_body_util::Full::new(bytes::Bytes::from(mock_resp.body.into_bytes()))
                        .map_err(|never: !| -> HttpError { never })
                        .boxed_unsync();
                let resp = builder.body(body).unwrap();
                Box::new(async {
                    Ok((
                        resp,
                        Box::new(async { Ok(()) }) as Box<dyn Future<Output = _> + Send>,
                    ))
                })
            }
            None => Box::new(async move {
                Err(HttpError::InternalError(Some(format!(
                    "no mock configured for outgoing HTTP request to {uri}"
                ))))
            }),
        }
    }
}

/// Finish a fixture's [`WasiCtx`], granting socket *creation* but no network.
///
/// wasmtime makes creating a TCP/UDP socket a permission of its own, off by
/// default. A fixture that only constructs a socket — to pattern-match the
/// `Result` it comes back in, say — would otherwise fail before reaching what
/// it tests. Reaching the network stays denied: no `inherit_network`, so the
/// per-address check refuses every connection.
///
/// Insecure randomness is the same on every run, as under `wado test`: the
/// cache of passes takes it for one that decides no outcome.
fn fixture_wasi_ctx(builder: &mut WasiCtxBuilder) -> WasiCtx {
    fixed_seed(builder, 0)
        .arg("fixture.wasm")
        .allow_tcp(true)
        .allow_udp(true)
        .build()
}

/// Mock spec for a single `wasi:tls` handshake.
///
/// Keys in `tls_mocks` are matched against the `server_name` argument the
/// guest passes to `Connector::connect(this, server_name)`.
#[derive(Debug, Clone, serde::Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct TlsMockResponse {
    /// Cleartext bytes the mock delivers to the guest's `Connector::receive`
    /// stream as if they were decrypted from the server. Read-side closes
    /// (EOFs) once exhausted. Default: empty.
    #[serde(default)]
    pub recv: String,

    /// If set, the handshake fails with this error message and the guest's
    /// `Connector::connect()` future resolves to `Err`.
    #[serde(default)]
    pub error: Option<String>,
}

/// In-memory `TlsStream` used by `MockTlsProvider`.
///
/// Reads drain `recv_buf` (canned cleartext from the spec) and EOF once empty.
/// Writes are captured into `sent` so tests could later assert on what the
/// guest sent — currently we only need the read side, but the buffer is kept
/// in case fixtures want to inspect it via a host hook in the future.
struct MockTlsStream {
    recv_buf: std::io::Cursor<Vec<u8>>,
    sent: Vec<u8>,
}

impl MockTlsStream {
    fn new(recv: Vec<u8>) -> Self {
        Self {
            recv_buf: std::io::Cursor::new(recv),
            sent: Vec::new(),
        }
    }
}

impl tokio::io::AsyncRead for MockTlsStream {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        let remaining = self.recv_buf.get_ref().len() as u64 - self.recv_buf.position();
        if remaining == 0 {
            return std::task::Poll::Ready(Ok(())); // EOF
        }
        let want = buf.remaining().min(remaining as usize);
        let pos = self.recv_buf.position() as usize;
        let slice = &self.recv_buf.get_ref()[pos..pos + want];
        buf.put_slice(slice);
        self.recv_buf.set_position((pos + want) as u64);
        std::task::Poll::Ready(Ok(()))
    }
}

impl tokio::io::AsyncWrite for MockTlsStream {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        self.sent.extend_from_slice(buf);
        std::task::Poll::Ready(Ok(buf.len()))
    }

    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::task::Poll::Ready(Ok(()))
    }

    fn poll_shutdown(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::task::Poll::Ready(Ok(()))
    }
}

impl TlsStream for MockTlsStream {}

/// `TlsProvider` that returns canned in-memory streams keyed by `server_name`.
///
/// Mirrors the `TestHttpCtx` convention: any handshake whose `server_name` is
/// not in the mock table fails closed with a clear error so tests can't
/// silently reach the real network.
pub struct MockTlsProvider {
    mocks: indexmap::IndexMap<String, TlsMockResponse>,
}

impl MockTlsProvider {
    pub fn new(mocks: indexmap::IndexMap<String, TlsMockResponse>) -> Self {
        Self { mocks }
    }
}

impl TlsProvider for MockTlsProvider {
    fn connect(
        &self,
        server_name: String,
        _transport: Box<dyn TlsTransport>,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<Box<dyn TlsStream>, WasiTlsError>> + Send>>
    {
        let mock = self.mocks.get(&server_name).cloned();
        Box::pin(async move {
            match mock {
                Some(spec) => {
                    if let Some(err) = spec.error {
                        return Err(WasiTlsError::msg(err));
                    }
                    Ok(Box::new(MockTlsStream::new(spec.recv.into_bytes())) as Box<dyn TlsStream>)
                }
                None => Err(WasiTlsError::msg(format!(
                    "no TLS mock configured for server '{server_name}'"
                ))),
            }
        })
    }
}

/// Build a `WasiTlsCtx` whose provider is the mock provider seeded with `mocks`.
/// Always installs the rustls crypto provider first (idempotent).
pub fn build_tls_ctx(mocks: indexmap::IndexMap<String, TlsMockResponse>) -> WasiTlsCtx {
    install_default_crypto_provider();
    WasiTlsCtxBuilder::new()
        .provider(Box::new(MockTlsProvider::new(mocks)))
        .build()
}

/// Unified WASI state for all test worlds (CLI, test, HTTP service)
pub struct WasiState {
    pub ctx: WasiCtx,
    pub table: ResourceTable,
    pub http_ctx: WasiHttpCtx,
    pub http_hooks: TestHttpCtx,
    pub tls_ctx: WasiTlsCtx,
    /// What the guest reported under `CompilerOptions::coverage`.
    pub coverage: TestReport,
}

impl WasiView for WasiState {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView {
            ctx: &mut self.ctx,
            table: &mut self.table,
        }
    }
}

impl WasiHttpView for WasiState {
    fn http(&mut self) -> WasiHttpCtxView<'_> {
        WasiHttpCtxView {
            ctx: &mut self.http_ctx,
            table: &mut self.table,
            hooks: &mut self.http_hooks,
        }
    }
}

impl WasiTlsView for WasiState {
    fn tls(&mut self) -> WasiTlsCtxView<'_> {
        WasiTlsCtxView {
            ctx: &mut self.tls_ctx,
            table: &mut self.table,
        }
    }
}

impl WasiState {
    /// Create a new state with captured stdout/stderr
    pub fn new_with_pipes(
        stdout: wasmtime_wasi::p2::pipe::MemoryOutputPipe,
        stderr: wasmtime_wasi::p2::pipe::MemoryOutputPipe,
    ) -> Self {
        let ctx = fixture_wasi_ctx(WasiCtxBuilder::new().stdout(stdout).stderr(stderr));
        Self {
            ctx,
            table: ResourceTable::new(),
            http_ctx: WasiHttpCtx::new(),
            http_hooks: TestHttpCtx::new(),
            tls_ctx: build_tls_ctx(indexmap::IndexMap::new()),
            coverage: TestReport::default(),
        }
    }

    /// Create a basic state (no I/O capture)
    pub fn new() -> Self {
        let ctx = fixture_wasi_ctx(&mut WasiCtxBuilder::new());
        Self {
            ctx,
            table: ResourceTable::new(),
            http_ctx: WasiHttpCtx::new(),
            http_hooks: TestHttpCtx::new(),
            tls_ctx: build_tls_ctx(indexmap::IndexMap::new()),
            coverage: TestReport::default(),
        }
    }
}

impl Default for WasiState {
    fn default() -> Self {
        Self::new()
    }
}

/// Backward-compat alias
pub type CliWasiState = WasiState;

/// Set up a linker for all test worlds (WASI + HTTP + TLS)
pub fn linker(engine: &Engine) -> anyhow::Result<Linker<WasiState>> {
    let mut linker: Linker<WasiState> = Linker::new(engine);
    wasmtime_wasi::p3::add_to_linker(&mut linker)?;
    wasmtime_wasi_http::p3::add_to_linker(&mut linker)?;
    wasmtime_wasi_tls::p3::add_to_linker(&mut linker)?;
    timezone::add_to_linker(&mut linker)?;
    add_coverage_to_linker(&mut linker, |state: &mut WasiState| &mut state.coverage)?;
    Ok(linker)
}

/// [`linker`] for `component` as `wado` builds it, each import no host provides a trap.
pub fn host_linker(component: &Component) -> anyhow::Result<Linker<WasiState>> {
    let mut linker = linker(component.engine())?;
    linker.define_unknown_imports_as_traps(component)?;
    Ok(linker)
}

/// Compile `source` as the `world_fq` library world, under `allocator` where
/// one is named and the world's own default otherwise.
pub fn compile_lib_world(
    source: &str,
    world_fq: &str,
    opt_level: OptLevel,
    allocator: Option<&str>,
) -> Vec<u8> {
    let options = CompilerOptions {
        opt_level,
        lib_world: Some(world_fq.to_string()),
        allocator: allocator.map(str::to_string),
        ..Default::default()
    };
    compile_source_with_compiler_options(Path::new("lib.wado"), source, options)
        .expect("library failed to compile")
        .wasm
}

/// The function `name` in `iface`, or `None` where `iface` exports none.
pub fn lookup_func(
    mut store: impl AsContextMut,
    instance: &Instance,
    iface: &ComponentExportIndex,
    name: &str,
) -> Option<Func> {
    let (_, idx) = instance.get_export(&mut store, Some(iface), name)?;
    instance.get_func(&mut store, idx)
}

/// The interface `iface_fq` a component exports, as a library exports its
/// default interface, panicking where it is not there.
pub fn interface_index(
    mut store: impl AsContextMut,
    instance: &Instance,
    iface_fq: &str,
) -> ComponentExportIndex {
    let (_, iface) = instance
        .get_export(&mut store, None, iface_fq)
        .unwrap_or_else(|| panic!("interface `{iface_fq}` not exported"));
    iface
}

/// The export `name` of the interface `iface_fq` a component exports,
/// panicking where it is not there.
pub fn interface_export(
    mut store: impl AsContextMut,
    instance: &Instance,
    iface_fq: &str,
    name: &str,
) -> ComponentExportIndex {
    let iface = interface_index(&mut store, instance, iface_fq);
    let (_, idx) = instance
        .get_export(&mut store, Some(&iface), name)
        .unwrap_or_else(|| panic!("`{name}` not exported by `{iface_fq}`"));
    idx
}

/// The function `name` of the interface `iface_fq` a component exports,
/// panicking where it is not there.
pub fn lib_func(
    mut store: impl AsContextMut,
    instance: &Instance,
    iface_fq: &str,
    name: &str,
) -> Func {
    let iface = interface_index(&mut store, instance, iface_fq);
    lookup_func(&mut store, instance, &iface, name)
        .unwrap_or_else(|| panic!("`{name}` not exported by `{iface_fq}`"))
}

/// Backward-compat alias
pub fn cli_linker(engine: &Engine) -> anyhow::Result<Linker<WasiState>> {
    linker(engine)
}

/// What `host` reported, one `Code: message` line each.
pub fn diagnostic_messages(host: &InMemoryCompilerHost) -> Vec<String> {
    host.diagnostics()
        .into_iter()
        .map(|d| format!("{:?}: {}", d.code, d.message))
        .collect()
}

/// Everything a `wado check` would report: elaboration diagnostics and the
/// effect check that runs after it. Both, because a form the elaborator
/// accepts can still be rejected downstream.
pub fn check_diagnostics(source: &str) -> Vec<String> {
    let host = in_memory_host(&[]);
    let sem = runtime().block_on(wado_compiler::semantics::semantics(
        source,
        &host,
        Some("entry.wado"),
    ));
    let mut out = diagnostic_messages(&host);
    out.extend(
        wado_compiler::check_effects_semantic(&sem)
            .into_iter()
            .map(|e| format!("Effect: {}", Diagnostic::from(e).message)),
    );
    out
}

/// Compile source string using in-memory host
pub fn compile_source(source: &str) -> Result<wado_compiler::CompileResult, CompileError> {
    let host = in_memory_host(&[]);
    runtime()
        .block_on(wado_compiler::compile_with_host(
            source,
            &host,
            None,
            OptLevel::default(),
        ))
        .map_err(|_: CompileFailure| bail_to_compile_error(&host.diagnostics(), None))
}

fn entry_name(filename: &str) -> EntryName {
    EntryName::of_host(Path::new(filename)).unwrap_or_else(|e| panic!("{filename}: {e}"))
}

/// Compile a file using filesystem host
pub fn compile_file(path: &Path) -> Result<wado_compiler::CompileResult, CompileError> {
    compile_file_with_opts(path, OptLevel::default())
}

/// Compile a file with specific optimization level
pub fn compile_file_with_opts(
    path: &Path,
    opt_level: OptLevel,
) -> Result<wado_compiler::CompileResult, CompileError> {
    let source = std::fs::read_to_string(path).map_err(|e| CompileError::Io {
        path: path.to_string_lossy().to_string(),
        message: e.to_string(),
    })?;

    compile_source_with_opts(path, &source, opt_level)
}

/// Compile source code with a file path for module resolution
pub fn compile_source_with_opts(
    path: &Path,
    source: &str,
    opt_level: OptLevel,
) -> Result<wado_compiler::CompileResult, CompileError> {
    let base_path = path.parent().map(Path::to_path_buf).unwrap_or_default();
    let host = StubHost::new(base_path);
    let filename = path.to_string_lossy();

    runtime()
        .block_on(wado_compiler::compile_with_host(
            source,
            &host,
            entry_name(&filename),
            opt_level,
        ))
        .map_err(|_: CompileFailure| bail_to_compile_error(&host.diagnostics(), Some(&filename)))
}

/// The world surface `wado compile` embeds for `source` under `world_fq`: empty
/// where it compiles to no component, as the CLI's is.
pub fn world_surface(host: &impl CompilerHost, source: &str, world_fq: &str) -> WorldSurface {
    let options = wado_compiler::CompilerOptions {
        opt_level: OptLevel::O2,
        target_world: Some(world_fq.to_string()),
        ..wado_compiler::CompilerOptions::default()
    };
    match block_on(wado_compiler::dump_with_options(
        source,
        host,
        Some("entry.wado"),
        options,
        None,
    )) {
        Ok(dump) => dump
            .wir_package
            .map(|pkg| pkg.world_surface)
            .unwrap_or_default(),
        Err(_) => WorldSurface::default(),
    }
}

/// Compile source code with full compiler options (including WIR backend flag)
pub fn compile_source_with_compiler_options(
    path: &Path,
    source: &str,
    options: CompilerOptions,
) -> Result<wado_compiler::CompileResult, CompileError> {
    compile_source_with_compiler_options_and_filename(path, source, options, None)
}

/// Compile source code with full compiler options and an explicit display filename.
///
/// When `display_filename` is provided, it is used as the filename passed to the compiler
/// (for `#file` and assertion messages) instead of `path`. The `path` is still used for
/// module resolution (its parent directory becomes the filesystem host's base path).
pub fn compile_source_with_compiler_options_and_filename(
    path: &Path,
    source: &str,
    options: CompilerOptions,
    display_filename: Option<&str>,
) -> Result<wado_compiler::CompileResult, CompileError> {
    compile_capturing_diagnostics(
        path,
        source,
        options,
        display_filename,
        HostStubs::default(),
    )
    .result
}

/// One compile and every diagnostic it raised, by severity. `CompileError`
/// carries only the first error, so the ones behind it are reachable only here.
pub struct CapturedCompile {
    pub result: Result<wado_compiler::CompileResult, CompileError>,
    pub warnings: Vec<CapturedDiagnostic>,
    pub errors: Vec<CapturedDiagnostic>,
    /// One per error of `errors`, in order.
    pub error_reports: Vec<ErrorReport>,
    /// Each optimizer remark as `"file:line:col remark: …"`, so an expectation
    /// pins where it anchors as well as what it says.
    pub remarks: Vec<String>,
}

/// One diagnostic as a fixture reads it: the `Code` it was raised under, spelled
/// as `SCREAMING_SNAKE_CASE`, and the message it printed.
pub struct CapturedDiagnostic {
    pub code: String,
    pub message: String,
}

/// Compile and return the result alongside every diagnostic message the host
/// received, on both success and failure — what `warnings_contains` /
/// `warnings_not_contains` / `compile_errors_contains` assert against.
pub fn compile_capturing_diagnostics(
    path: &Path,
    source: &str,
    options: CompilerOptions,
    display_filename: Option<&str>,
    stubs: HostStubs,
) -> CapturedCompile {
    let host = StubHost::new(source_dir(path)).with_stubs(stubs);
    compile_on(&host, path, source, options, display_filename)
}

/// Compile `source`, at `path`, in the package the `wado.toml` files on disk
/// put it in, with the dependencies they declare.
pub fn compile_in_package(
    path: &Path,
    source: &str,
    options: CompilerOptions,
) -> Result<wado_compiler::CompileResult, CompileError> {
    let host = StubHost::reading_manifests(source_dir(path));
    compile_on(&host, path, source, options, None).result
}

fn source_dir(path: &Path) -> PathBuf {
    path.parent().map(Path::to_path_buf).unwrap_or_default()
}

fn compile_on(
    host: &StubHost,
    path: &Path,
    source: &str,
    options: CompilerOptions,
    display_filename: Option<&str>,
) -> CapturedCompile {
    use wado_compiler::Severity;
    assert!(
        options.invocations.is_empty(),
        "the harness runs the source's generators for its redirect index"
    );
    let filename = display_filename
        .map(std::borrow::Cow::Borrowed)
        .unwrap_or_else(|| path.to_string_lossy());
    let entry = entry_name(&filename);

    let result = runtime()
        .block_on(async {
            let invocations = run_local_generators(path, source, &entry, host)
                .await
                .ok_or(())?;
            wado_compiler::compile_with_options(
                source,
                host,
                entry,
                CompilerOptions {
                    invocations,
                    ..options
                },
            )
            .await
            .map_err(drop)
        })
        .map_err(|()| bail_to_compile_error(&host.diagnostics(), Some(&filename)));

    let diagnostics = host.diagnostics();
    let captured = |keep: fn(Severity) -> bool| -> Vec<CapturedDiagnostic> {
        diagnostics
            .iter()
            .filter(|d| keep(d.severity))
            .map(|d| CapturedDiagnostic {
                code: d.code.to_string(),
                message: d.message.clone(),
            })
            .collect()
    };

    CapturedCompile {
        result,
        warnings: captured(|s| s == Severity::Warning),
        // The same set `bail_to_compile_error` picks `compile_error` from.
        errors: captured(is_error),
        error_reports: {
            let errors: Vec<Diagnostic> = diagnostics
                .iter()
                .filter(|d| is_error(d.severity))
                .cloned()
                .collect();
            let render =
                |errors: &[Diagnostic]| bail_to_compile_error(errors, Some(&filename)).to_string();
            (0..errors.len())
                .map(|i| ErrorReport {
                    text: render(&errors[i..]),
                    own: render(&errors[i..=i]).len(),
                    file: report_file(&errors[i], Some(&filename)).map_or(0, |file| file.len()),
                })
                .collect()
        },
        remarks: diagnostics
            .iter()
            .filter(|d| d.message.starts_with("remark:"))
            .map(|d| {
                let span = d.span.as_ref().expect("a remark anchors to a span");
                format!("{}:{}:{} {}", span.file, span.line, span.column, d.message)
            })
            .collect(),
    }
}

/// The coordinate `package-web` publishes its bindings under, and the CM package they import.
pub const WEB_PACKAGE: &str = "wado-lang:web";

/// Stubs binding [`WEB_PACKAGE`] to `package-web`, relative to the repository
/// root.
fn web_stubs() -> HostStubs {
    HostStubs {
        dependencies: indexmap::IndexMap::from([(
            WEB_PACKAGE.to_string(),
            "package-web/src/lib.wado".to_string(),
        )]),
        ..HostStubs::default()
    }
}

/// The repository checkout, two levels above this package.
pub fn repository_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// A host at the repository root with `package-web` as [`WEB_PACKAGE`].
pub fn web_host() -> StubHost {
    StubHost::new(repository_root()).with_stubs(web_stubs())
}

/// Compile `source` with `package-web` as its [`WEB_PACKAGE`] dependency.
pub fn compile_against_web(source: &str) -> CapturedCompile {
    compile_capturing_diagnostics(
        &repository_root().join("entry.wado"),
        source,
        CompilerOptions::default(),
        None,
        web_stubs(),
    )
}

/// Compile a file asynchronously (for use within async context)
pub async fn compile_file_async(
    path: &Path,
    opt_level: OptLevel,
) -> Result<wado_compiler::CompileResult, CompileError> {
    let source = std::fs::read_to_string(path).map_err(|e| CompileError::Io {
        path: path.to_string_lossy().to_string(),
        message: e.to_string(),
    })?;

    let base_path = path.parent().map(Path::to_path_buf).unwrap_or_default();
    let host = StubHost::new(base_path);
    let filename = path.to_string_lossy();

    wado_compiler::compile_with_host(&source, &host, entry_name(&filename), opt_level)
        .await
        .map_err(|_: CompileFailure| bail_to_compile_error(&host.diagnostics(), Some(&filename)))
}

/// Parse JSON from __DATA__ section with helpful error message
pub fn parse_data_section<T: serde::de::DeserializeOwned>(data_section: &str, context: &str) -> T {
    serde_json::from_str(data_section).unwrap_or_else(|e| {
        panic!(
            "[{context}] Failed to parse __DATA__ section as JSON: {e}\nContent:\n{data_section}"
        );
    })
}

/// Result of running a Wasm component with captured output
#[derive(Debug)]
pub struct WasmRunResult {
    /// Captured stdout
    pub stdout: String,
    /// Captured stderr
    pub stderr: String,
    /// Whether the component trapped (e.g., from unreachable)
    pub trapped: bool,
    /// Set on a clean `wasi:cli/exit` (recorded here, not as a trap); `None`
    /// otherwise.
    pub exit_code: Option<i32>,
    /// The runs of each coverage region, one map per test, under
    /// `CompilerOptions::coverage`.
    pub coverage_counts: Vec<BTreeMap<u32, i64>>,
}

/// Run a compiled Wasm component and capture its output
pub fn run_wasm(wasm: Vec<u8>) -> anyhow::Result<WasmRunResult> {
    run_wasm_with_options(wasm, &[], None)
}

/// Run a compiled Wasm component with preopened directories and capture its output.
/// `dirs` is a list of `(host_path, guest_path)` pairs.
pub fn run_wasm_with_dirs(
    wasm: Vec<u8>,
    dirs: &[(String, String)],
) -> anyhow::Result<WasmRunResult> {
    run_wasm_with_options(wasm, dirs, None)
}

/// Run a compiled Wasm component with full options (dirs, stdin) and capture its output.
pub fn run_wasm_with_options(
    wasm: Vec<u8>,
    dirs: &[(String, String)],
    stdin_data: Option<&str>,
) -> anyhow::Result<WasmRunResult> {
    run_wasm_with_full_options(
        wasm,
        dirs,
        stdin_data,
        indexmap::IndexMap::new(),
        indexmap::IndexMap::new(),
    )
}

/// wasmtime returns `wasi:cli/exit` as `Err(I32Exit(code))` (not a process
/// exit); downcast it to a clean exit code rather than reporting a trap.
fn classify_run_error(e: wasmtime::Error) -> (bool, Option<i32>, String) {
    if let Some(wasmtime_wasi::I32Exit(code)) = e.downcast_ref::<wasmtime_wasi::I32Exit>() {
        (false, Some(*code), String::new())
    } else {
        (true, None, format!("{e:#}"))
    }
}

/// Run a compiled Wasm component with full options including outgoing HTTP and TLS mocks.
pub fn run_wasm_with_full_options(
    wasm: Vec<u8>,
    dirs: &[(String, String)],
    stdin_data: Option<&str>,
    outgoing_mocks: indexmap::IndexMap<String, OutgoingMockResponse>,
    tls_mocks: indexmap::IndexMap<String, TlsMockResponse>,
) -> anyhow::Result<WasmRunResult> {
    use wasmtime_wasi::p2::pipe::{MemoryInputPipe, MemoryOutputPipe};

    let rt = runtime();
    let engine = engine();

    rt.block_on(async {
        let component = Component::new(engine, &wasm)?;
        let linker = host_linker(&component)?;

        let stdout_pipe = MemoryOutputPipe::new(65536);
        let stdout_clone = stdout_pipe.clone();
        let stderr_pipe = MemoryOutputPipe::new(65536);
        let stderr_clone = stderr_pipe.clone();

        let mut builder = WasiCtxBuilder::new();
        builder.stdout(stdout_pipe).stderr(stderr_pipe);
        if let Some(data) = stdin_data {
            builder.stdin(MemoryInputPipe::new(data.to_owned()));
        }
        if !dirs.is_empty() {
            builder.allow_blocking_current_thread(true);
        }
        for (host_path, guest_path) in dirs {
            builder.preopened_dir(host_path, guest_path, FsPerms::ReadWrite)?;
        }
        let ctx = fixture_wasi_ctx(&mut builder);
        let state = WasiState {
            ctx,
            table: ResourceTable::new(),
            http_ctx: WasiHttpCtx::new(),
            http_hooks: TestHttpCtx {
                mocks: outgoing_mocks,
            },
            tls_ctx: build_tls_ctx(tls_mocks),
            coverage: TestReport::default(),
        };
        let mut store = guest_store(engine, state);
        limit_store(&mut store, DEFAULT_TIMEOUT_MS);

        // `run` is exported through the `wasi:cli/run` instance; bind via
        // `Command` and drive the async export with `run_concurrent`.
        let command = wasmtime_wasi::p3::bindings::Command::instantiate_async(
            &mut store, &component, &linker,
        )
        .await?;
        let (trapped, exit_code, trap_msg) = match store
            .run_concurrent(async |accessor| command.wasi_cli_run().call_run(accessor).await)
            .await
        {
            Ok(Ok(result)) => (result.is_err(), None, String::new()),
            Ok(Err(e)) | Err(e) if is_budget_exhausted(&e) => {
                return Err(BudgetExhausted(format_wasm_trap(&e)).into());
            }
            Ok(Err(e)) | Err(e) => classify_run_error(e),
        };
        report_fuel_used(&mut store, "cli-world", DEFAULT_TIMEOUT_MS);

        let stdout = String::from_utf8(stdout_clone.contents().to_vec())?;
        let mut stderr = String::from_utf8(stderr_clone.contents().to_vec())?;
        if !trap_msg.is_empty() {
            if !stderr.is_empty() {
                stderr.push('\n');
            }
            stderr.push_str(&trap_msg);
        }

        Ok(WasmRunResult {
            stdout,
            stderr,
            trapped,
            exit_code,
            coverage_counts: Vec::new(),
        })
    })
}

// ---------------------------------------------------------------------------
// Test world runner
// ---------------------------------------------------------------------------

/// Sentinel panic payload signalling that a `#[TODO]` test passed unexpectedly.
///
/// The test-world runner raises this via `std::panic::panic_any` (rather than
/// `anyhow::bail!`) so the outer `#![TODO]` module wrapper can distinguish a
/// resolved-but-still-marked TODO (hard failure) from a genuine pending test
/// (silent OK). The runner identifies it by downcasting the panic payload;
/// every panic but this and [`InternalCompilerError`] falls back to the
/// "pending" path. It names the test only:
/// whoever catches it knows whether the mark came from the test or its module.
#[derive(Debug)]
pub struct TodoResolved(pub String);

impl TodoResolved {
    /// The failure to report, with the advice for where the mark came from.
    pub fn report(&self, mark: TodoMark) -> String {
        format!("{} passed: {}", self.0, mark.resolved_advice())
    }
}

/// Format a trap-producing error with the full diagnostic chain.
///
/// `func.call_async` returns `wasmtime::Error` for traps. Its `Display` (`{e}`)
/// only shows the top-level "error while executing at wasm backtrace" wrapper
/// and the backtrace lines, but loses the specific trap kind (e.g.
/// `CannotBlockSyncTask`, `AsyncDeadlock`) which lives further down the source
/// chain as a `wasmtime::Trap`. The Debug format prints the whole chain
/// including the Trap variant; we also fish the `Trap` out explicitly so the
/// trap kind appears on its own line for quick scanning.
pub fn format_wasm_trap(e: &wasmtime::Error) -> String {
    let trap_kind = e
        .downcast_ref::<wasmtime::Trap>()
        .map(|trap| format!(" (trap: {trap:?} — {trap})"))
        .unwrap_or_default();
    format!("{e:?}{trap_kind}")
}

/// Run all test exports from a Wasm component compiled with the `test` world.
/// Each test function is called in its own Store. All tests must pass.
pub fn run_test_world(
    wasm: &[u8],
    test_id: &str,
    outgoing_mocks: indexmap::IndexMap<String, OutgoingMockResponse>,
    tls_mocks: indexmap::IndexMap<String, TlsMockResponse>,
) -> anyhow::Result<WasmRunResult> {
    use wasmtime_wasi::p2::pipe::MemoryOutputPipe;

    let rt = runtime();
    let engine = engine();

    rt.block_on(async {
        let component = Component::new(engine, wasm)?;
        let linker = host_linker(&component)?;

        // Find test exports
        let component_ty = component.component_type();
        let mut test_names: Vec<String> = component_ty
            .exports(engine)
            .filter_map(|(name, _)| {
                if name.starts_with("test-") {
                    Some(name.to_string())
                } else {
                    None
                }
            })
            .collect();
        test_names.sort();

        anyhow::ensure!(!test_names.is_empty(), "no test exports found");

        let mut all_stdout = String::new();
        let mut all_stderr = String::new();
        let mut coverage_counts = Vec::new();

        for test_name in &test_names {
            let expect_trap = test_name.starts_with("test-trap-");
            let is_todo = test_name.starts_with("test-todo-");

            let stdout_pipe = MemoryOutputPipe::new(65536);
            let stdout_clone = stdout_pipe.clone();
            let stderr_pipe = MemoryOutputPipe::new(65536);
            let stderr_clone = stderr_pipe.clone();

            let mut state = WasiState::new_with_pipes(stdout_pipe, stderr_pipe);
            state.http_hooks.mocks = outgoing_mocks.clone();
            state.tls_ctx = build_tls_ctx(tls_mocks.clone());
            let mut store = guest_store(engine, state);
            // Parse the per-test budget from the export name
            // (e.g., "test-tm20s-0-slow") and meter the guest with it.
            let timeout_ms = parse_test_timeout_seconds(test_name)
                .map_or(DEFAULT_TIMEOUT_MS, |seconds| seconds * 1000);
            limit_store(&mut store, timeout_ms);

            let instance = linker.instantiate_async(&mut store, &component).await?;
            let func = instance.get_typed_func::<(), (Result<(), ()>,)>(&mut store, test_name)?;

            let call_result = func.call_async(&mut store, ()).await;
            report_fuel_used(&mut store, test_name, timeout_ms);
            match call_result {
                Ok((Ok(()),)) => {
                    if is_todo {
                        // TODO test passed — the feature may now work. This must surface
                        // as a hard failure even inside an outer `#![TODO]` catch_unwind,
                        // so we panic with a typed sentinel rather than bailing through
                        // the generic `anyhow::Result` channel.
                        std::panic::panic_any(TodoResolved(format!(
                            "[{test_id}] TODO test '{test_name}'"
                        )));
                    } else if expect_trap {
                        anyhow::bail!(
                            "[{test_id}] test '{test_name}' was expected to trap but returned Ok(())"
                        );
                    }
                    // passed
                }
                Ok((Err(()),)) => {
                    let stderr_text = String::from_utf8_lossy(&stderr_clone.contents()).to_string();
                    anyhow::bail!(
                        "[{test_id}] test '{test_name}' returned error. stderr: {stderr_text}"
                    );
                }
                Err(e) if is_budget_exhausted(&e) && !is_todo => {
                    return Err(BudgetExhausted(format!(
                        "[{test_id}] test '{test_name}': {}",
                        format_wasm_trap(&e)
                    ))
                    .into());
                }
                Err(e) => {
                    if !expect_trap && !is_todo {
                        let stderr_text =
                            String::from_utf8_lossy(&stderr_clone.contents()).to_string();
                        let detail = format_wasm_trap(&e);
                        anyhow::bail!(
                            "[{test_id}] test '{test_name}' trapped: {detail}\n  stderr: {stderr_text}"
                        );
                    }
                    // expected trap (expect_trap or TODO): pending
                }
            }

            coverage_counts.push(store.data().coverage.counts());
            all_stdout.push_str(&String::from_utf8_lossy(&stdout_clone.contents()));
            all_stderr.push_str(&String::from_utf8_lossy(&stderr_clone.contents()));
        }

        Ok(WasmRunResult {
            stdout: all_stdout,
            stderr: all_stderr,
            trapped: false,
            exit_code: None,
            coverage_counts,
        })
    })
}

/// Parse per-test timeout from export name (e.g., "test-tm20s-0-slow" → Some(20)).
pub fn parse_test_timeout_seconds(test_name: &str) -> Option<u64> {
    let rest = test_name
        .strip_prefix("test-trap-")
        .or_else(|| test_name.strip_prefix("test-todo-"))
        .or_else(|| test_name.strip_prefix("test-"))?;
    let rest = rest.strip_prefix("tm")?;
    let (seconds, _) = rest.split_once("s-")?;
    seconds.parse::<u64>().ok()
}
