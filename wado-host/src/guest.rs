//! What a guest reaches, whichever command hosts it: WASI, `wasi:http`,
//! `wasi:tls`, `wasi:clocks/timezone`, `core:process`, and `core:worker` with
//! `core:message`, under the runtime
//! knobs of the command line. A host adds what it alone serves by embedding a
//! [`GuestState`] in its store data and naming that field to [`guest_views`].

use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::{Arc, LazyLock};
use std::task::{self, Poll};

use anyhow::{Context, Result};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
#[cfg(feature = "cranelift")]
use wasmtime::OptLevel;
use wasmtime::component::{Linker, ResourceTable};
use wasmtime::{
    AsContext, Config, Engine, ProfilingStrategy, Store, StoreLimits, StoreLimitsBuilder,
};
use wasmtime_wasi::filesystem::WasiFilesystemCtx;
use wasmtime_wasi::p2::pipe::MemoryOutputPipe;
use wasmtime_wasi::sockets::SocketAddrUse;
use wasmtime_wasi::{FsPerms, WasiCtx, WasiCtxBuilder};
pub use wasmtime_wasi::{WasiCtxView, WasiView};
use wasmtime_wasi_http::WasiHttpCtx;
pub use wasmtime_wasi_http::{WasiHttpCtxView, WasiHttpView};
use wasmtime_wasi_tls::{
    Error as WasiTlsError, TlsProvider, TlsStream, TlsTransport, WasiTlsCtx, WasiTlsCtxBuilder,
};
pub use wasmtime_wasi_tls::{WasiTlsCtxView, WasiTlsView};

use crate::engine::{guest_store, runtime_config};
use crate::fuel::meter_fuel;
use crate::http_hooks::WadoHttpHooks;
use crate::net::{GrantedBy, NetGrant, NetPolicy};
use crate::options::{ProfileMode, RuntimeKnobs};
use crate::process_host::{
    GuestStdio, ProcessCtx, ProcessGrant, ProcessView, Spawning,
    add_to_linker as add_process_to_linker, cannot_open,
};
use crate::random;
use crate::timezone::add_to_linker as add_timezone_to_linker;
use crate::tls_trust::client_config;
use crate::worker_host::{
    WorkerState, WorkerView, WorkersCtx, add_to_linker as add_worker_to_linker,
};

/// Let `wasi:sockets` reach what `net` grants, and `wasi:tls`, which runs over
/// its connections.
fn grant_network(builder: &mut WasiCtxBuilder, net: &NetPolicy) {
    // wasmtime denies creating a socket by default. Where `net` grants nothing
    // one is created still, so that the refusal names what the guest is after.
    builder.allow_tcp(true);
    builder.allow_udp(true);
    builder.allow_ip_name_lookup(!net.grant().is_none());
    let net = net.clone();
    builder.socket_addr_check(move |address, usage| {
        let net = net.clone();
        Box::pin(async move {
            match usage {
                SocketAddrUse::TcpConnect | SocketAddrUse::UdpSend => net.may_send(address).await,
                // What connects or sends unbound is bound to no address or port
                // first, and is judged by where it goes.
                SocketAddrUse::TcpBind | SocketAddrUse::UdpBind
                    if address.ip().is_unspecified() && address.port() == 0 =>
                {
                    true
                }
                SocketAddrUse::TcpBind | SocketAddrUse::UdpBind | SocketAddrUse::TcpListen => {
                    net.may_listen(address)
                }
                // The sender's address. No TCP one is accepted without having
                // listened, and a datagram that is refused is dropped unseen.
                SocketAddrUse::TcpAccept | SocketAddrUse::UdpReceive => !net.grant().is_none(),
            }
        })
    });
}

/// Build a [`WasiTlsCtx`] backed by [`WadoTlsProvider`] so the raw
/// `wasi:tls` connector and [`WadoHttpHooks`] share the same trust store.
fn build_wasi_tls_ctx() -> WasiTlsCtx {
    WasiTlsCtxBuilder::new()
        .provider(Box::new(WadoTlsProvider::shared()))
        .build()
}

/// `TlsProvider` for `wasi:tls`. The `ClientConfig` is process-cached.
struct WadoTlsProvider {
    client_config: Arc<rustls::ClientConfig>,
}

impl WadoTlsProvider {
    fn shared() -> Self {
        static CONFIG: LazyLock<Arc<rustls::ClientConfig>> =
            LazyLock::new(|| Arc::new(client_config()));
        Self {
            client_config: Arc::clone(&CONFIG),
        }
    }
}

impl TlsProvider for WadoTlsProvider {
    fn connect(
        &self,
        server_name: String,
        transport: Box<dyn TlsTransport>,
    ) -> Pin<Box<dyn Future<Output = Result<Box<dyn TlsStream>, WasiTlsError>> + Send>> {
        let client_config = Arc::clone(&self.client_config);
        Box::pin(async move {
            let domain = rustls::pki_types::ServerName::try_from(server_name)
                .map_err(|_| WasiTlsError::msg("invalid server name"))?;
            let stream = tokio_rustls::TlsConnector::from(client_config)
                .connect(domain, transport)
                .await
                .map_err(|e| WasiTlsError::msg(e.to_string()))?;
            Ok(Box::new(WadoTlsStream(stream)) as Box<dyn TlsStream>)
        })
    }
}

/// What [`WadoTlsProvider`] connects. wasmtime implements its `TlsStream` for
/// tokio-rustls's stream only beside its own rustls provider, which would
/// enable ring.
struct WadoTlsStream(tokio_rustls::client::TlsStream<Box<dyn TlsTransport>>);

impl TlsStream for WadoTlsStream {}

impl AsyncRead for WadoTlsStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut task::Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_read(cx, buf)
    }
}

impl AsyncWrite for WadoTlsStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut task::Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.0).poll_write(cx, buf)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut task::Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.0).poll_write_vectored(cx, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        self.0.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut task::Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut task::Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_shutdown(cx)
    }
}

/// Per-guest stdout/stderr capacity for [`GuestState::new_capturing_stdio`].
/// Overflow traps the guest (see that constructor's doc) rather than
/// silently truncating, so this just needs to be generous enough that
/// realistic test output (assertion diagnostics, a benchmark's own
/// printed stats) never gets anywhere near it.
const CAPTURED_STDIO_CAPACITY: usize = 1024 * 1024;

/// Selects where a [`GuestState`]'s stdout/stderr go.
#[derive(Clone)]
enum Stdio {
    /// Pass through to the host's real stdout/stderr.
    Inherit,
    /// Redirect into in-memory pipes a caller reads back later.
    Captured {
        stdout: MemoryOutputPipe,
        stderr: MemoryOutputPipe,
    },
}

/// What a [`GuestState`]'s `wasi:random/insecure` and `insecure-seed` answer.
#[derive(Clone, Copy)]
enum InsecureRandom {
    /// The host's randomness. `insecure-seed` seeds a hash map's protection
    /// against denial of service, so a guest serving untrusted input needs it
    /// unpredictable.
    Host,
    /// The same on every run, so a test's outcome, and what its run measures
    /// (fuel, coverage, a profile), is a function of the program:
    /// `HashMap::new` hashes under `insecure-seed`, and a seed changes how far
    /// its probes go. A worker's seed is its own, derived from its starter's
    /// and the order it was started in, so two workers draw apart.
    Fixed { seed: u64 },
}

impl InsecureRandom {
    /// What the `index`th worker a guest of `self` starts answers.
    fn for_worker(self, index: u64) -> Self {
        match self {
            Self::Host => Self::Host,
            Self::Fixed { seed } => Self::Fixed {
                seed: random::derived_seed(seed, index),
            },
        }
    }
}

/// The store data every guest has.
pub struct GuestState {
    ctx: WasiCtx,
    /// Whatever a host adds shares this table with WASI's resources.
    pub table: ResourceTable,
    http: WasiHttpCtx,
    http_hooks: WadoHttpHooks,
    tls: WasiTlsCtx,
    process: ProcessCtx,
    /// What it was built from, so a worker it starts is granted the same.
    grants: Grants,
    workers: WorkersCtx,
    /// How many workers it has started.
    workers_started: u64,
    /// The fuel [`new_store`] filled the store with, where its engine meters.
    fuel_start: Option<u64>,
    /// How far [`new_store`] lets each memory grow.
    limits: StoreLimits,
}

/// What [`GuestState::build`] decides a guest reaches from.
#[derive(Clone)]
struct Grants {
    preopens: Preopens,
    args: Vec<String>,
    inherit_env: bool,
    stdio: Stdio,
    insecure_random: InsecureRandom,
}

impl GuestState {
    /// Create a new guest with preopened directories and program arguments.
    /// `preopened_dirs`: `(host_path, guest_path)` pairs.
    /// `args`: what `wasi:cli/environment.get-arguments` answers, the program name first.
    ///
    /// Inherits the host's environment so guest CLI/test programs can read
    /// `PATH`, `HOME`, etc. — appropriate for `wado run`, `wado test` and the
    /// runners, where the user is launching the guest from their own shell.
    /// Long-running services should use
    /// [`Self::new_no_inherit_env_with_preopens`] instead so secrets from
    /// the server's environment are not exposed to handlers.
    ///
    /// # Errors
    ///
    /// Returns an error if a preopened directory cannot be opened.
    pub fn new(
        preopened_dirs: &[(String, String)],
        args: &[String],
        process: ProcessGrant,
        net: NetPolicy,
    ) -> Result<Self> {
        Ok(Self::build(Grants {
            preopens: Preopens::open(preopened_dirs, process, net)?,
            args: args.to_vec(),
            inherit_env: true,
            stdio: Stdio::Inherit,
            insecure_random: InsecureRandom::Host,
        }))
    }

    /// Like [`Self::new`], but captures the guest's stdout/stderr into
    /// in-memory pipes instead of inheriting the host's, so a caller can
    /// read back what the guest printed after it exits. Used by `wado
    /// test` to attribute a test's own output to its result instead of
    /// letting it race directly onto the host's real stdout/stderr
    /// alongside every other concurrently-running test.
    ///
    /// Capacity-bounded (`CAPTURED_STDIO_CAPACITY`): a guest that writes
    /// past the cap traps rather than blocking, so a runaway test can't
    /// deadlock the caller, who only reads the pipes back after the
    /// guest's `Store` is done with them.
    ///
    /// A test serves no untrusted input, so its insecure randomness is
    /// [`InsecureRandom::Fixed`].
    ///
    /// # Errors
    ///
    /// Returns an error if a preopened directory cannot be opened.
    pub fn new_capturing_stdio(
        preopened_dirs: &[(String, String)],
        args: &[String],
        process: ProcessGrant,
        net: NetPolicy,
    ) -> Result<(Self, MemoryOutputPipe, MemoryOutputPipe)> {
        let preopens = Preopens::open(preopened_dirs, process, net)?;
        Ok(Self::captured(preopens, args.to_vec(), true))
    }

    /// The guest of a program `core:eval` runs, and what it writes: no
    /// directory, argument, environment or network, and randomness fixed as a
    /// test's is.
    #[must_use]
    pub fn evaluated() -> (Self, MemoryOutputPipe, MemoryOutputPipe) {
        let net = NetPolicy::new(NetGrant::NONE, GrantedBy::Options);
        let preopens =
            Preopens::open(&[], ProcessGrant::Denied, net).expect("there is nothing to open");
        Self::captured(preopens, Vec::new(), false)
    }

    fn captured(
        preopens: Preopens,
        args: Vec<String>,
        inherit_env: bool,
    ) -> (Self, MemoryOutputPipe, MemoryOutputPipe) {
        let stdout = MemoryOutputPipe::new(CAPTURED_STDIO_CAPACITY);
        let stderr = MemoryOutputPipe::new(CAPTURED_STDIO_CAPACITY);
        let state = Self::build(Grants {
            preopens,
            args,
            inherit_env,
            stdio: Stdio::Captured {
                stdout: stdout.clone(),
                stderr: stderr.clone(),
            },
            insecure_random: InsecureRandom::Fixed { seed: 0 },
        });
        (state, stdout, stderr)
    }

    /// Like [`Self::new`], but reuses pre-opened directories from
    /// [`Preopens`] and does NOT inherit the host process's environment.
    /// Used by `wado serve`, which builds a state for each worker instance and
    /// again whenever it recycles one: the preopens are opened once at server
    /// startup, then attached to every state via this constructor — avoiding
    /// one `openat` syscall per preopen per state.
    ///
    /// Skipping `inherit_env` matches the policy expected of long-running
    /// services: an HTTP server's env typically holds secrets (DB
    /// credentials, API tokens) that must not leak into handler components.
    #[must_use]
    pub fn new_no_inherit_env_with_preopens(preopens: &Preopens, args: &[String]) -> Self {
        Self::build(Grants {
            preopens: preopens.clone(),
            args: args.to_vec(),
            inherit_env: false,
            stdio: Stdio::Inherit,
            insecure_random: InsecureRandom::Host,
        })
    }

    /// The state of the next worker this guest starts: its grants, and its
    /// workers.
    #[must_use]
    pub(crate) fn worker_state(&mut self) -> Self {
        let index = self.workers_started;
        self.workers_started += 1;
        Self {
            workers: self.workers.clone(),
            ..Self::build(Grants {
                insecure_random: self.grants.insecure_random.for_worker(index),
                ..self.grants.clone()
            })
        }
    }

    /// The one place that decides what a guest reaches.
    fn build(grants: Grants) -> Self {
        let mut builder = WasiCtx::builder();
        match grants.insecure_random {
            InsecureRandom::Host => {}
            InsecureRandom::Fixed { seed } => {
                random::fixed_seed(&mut builder, seed);
            }
        }
        let guest_stdio = match grants.stdio.clone() {
            Stdio::Inherit => {
                builder.inherit_stdio();
                GuestStdio::Host
            }
            Stdio::Captured { stdout, stderr } => {
                builder.stdout(stdout.clone());
                builder.stderr(stderr.clone());
                GuestStdio::Captured { stdout, stderr }
            }
        };
        if grants.inherit_env {
            builder.inherit_env();
        }
        builder.args(&grants.args);
        let net = &grants.preopens.net;
        grant_network(&mut builder, net);
        let mut ctx = builder.build();
        *ctx.filesystem() = grants.preopens.filesystem.clone();
        Self {
            ctx,
            table: ResourceTable::new(),
            http: WasiHttpCtx::new(),
            http_hooks: WadoHttpHooks::new(net.clone()),
            tls: build_wasi_tls_ctx(),
            process: ProcessCtx::new(grants.preopens.spawning.clone(), guest_stdio),
            grants,
            workers: WorkersCtx::default(),
            workers_started: 0,
            fuel_start: None,
            limits: StoreLimits::default(),
        }
    }

    /// The store's handle on `core:worker` and `core:message`.
    pub(crate) fn worker_view(&mut self) -> WorkerView<'_> {
        WorkerView {
            ctx: &mut self.workers,
            table: &mut self.table,
        }
    }

    /// Lets this guest start workers running `workers`.
    pub fn offer_workers(&mut self, workers: WorkersCtx) {
        self.workers = workers;
    }

    /// The store's handle on `core:process`.
    pub fn process_view(&mut self) -> ProcessView<'_> {
        ProcessView {
            ctx: &mut self.process,
            table: &mut self.table,
        }
    }
}

/// What a host grants each of many [`GuestState`]s: directories, opened once,
/// whether it may spawn, and the network.
///
/// `WasiCtxBuilder::preopened_dir` opens the host path with one `openat`
/// syscall per call. `wado serve` builds a state per worker instance and
/// again on every recycle, so it opens a `Preopens` once at startup and
/// attaches it to each state via
/// [`GuestState::new_no_inherit_env_with_preopens`].
///
/// The underlying `cap_std::fs::Dir` handles are reference-counted inside
/// wasmtime's `Dir` (`Arc<cap_std::fs::Dir>`), so cloning a `Preopens`
/// only bumps refcounts.
#[derive(Clone)]
pub struct Preopens {
    filesystem: WasiFilesystemCtx,
    /// Whether a guest granted these directories may spawn.
    spawning: Spawning,
    /// What every guest of this host may reach, and has been refused.
    net: NetPolicy,
}

impl Preopens {
    /// Open the given `(host_path, guest_path)` pairs once.
    ///
    /// # Errors
    ///
    /// Returns an error if any host path cannot be opened.
    pub fn open(
        preopened_dirs: &[(String, String)],
        process: ProcessGrant,
        net: NetPolicy,
    ) -> Result<Self> {
        let mut builder = WasiCtx::builder();
        for (host_path, guest_path) in preopened_dirs {
            builder
                .preopened_dir(host_path, guest_path, FsPerms::ReadWrite)
                .map_err(anyhow::Error::from)
                .with_context(|| cannot_open(host_path))?;
        }
        let mut ctx = builder.build();
        Ok(Self {
            filesystem: ctx.filesystem().clone(),
            spawning: Spawning::new(preopened_dirs, process, net.grant())?,
            net,
        })
    }
}

impl WasiView for GuestState {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView {
            ctx: &mut self.ctx,
            table: &mut self.table,
        }
    }
}

impl WasiHttpView for GuestState {
    fn http(&mut self) -> WasiHttpCtxView<'_> {
        WasiHttpCtxView {
            ctx: &mut self.http,
            table: &mut self.table,
            hooks: &mut self.http_hooks,
        }
    }
}

impl WasiTlsView for GuestState {
    fn tls(&mut self) -> WasiTlsCtxView<'_> {
        WasiTlsCtxView {
            ctx: &mut self.tls,
            table: &mut self.table,
        }
    }
}

/// Store data that holds a [`GuestState`]. [`guest_views`] implements it, and
/// the views the WASI bindings ask of the store data along with it.
pub trait Guest: WasiView + WasiHttpView + WasiTlsView + Send + 'static {
    fn guest(&self) -> &GuestState;
    fn guest_mut(&mut self) -> &mut GuestState;
}

impl Guest for GuestState {
    fn guest(&self) -> &GuestState {
        self
    }

    fn guest_mut(&mut self) -> &mut GuestState {
        self
    }
}

/// Implements [`Guest`] and its views for `$host`, through its [`GuestState`]
/// `$field`. A macro since each view is a foreign trait, which only the crate
/// declaring `$host` may implement for it.
#[macro_export]
macro_rules! guest_views {
    ($host:ty, $field:ident) => {
        impl $crate::guest::WasiView for $host {
            fn ctx(&mut self) -> $crate::guest::WasiCtxView<'_> {
                $crate::guest::WasiView::ctx(&mut self.$field)
            }
        }

        impl $crate::guest::WasiHttpView for $host {
            fn http(&mut self) -> $crate::guest::WasiHttpCtxView<'_> {
                $crate::guest::WasiHttpView::http(&mut self.$field)
            }
        }

        impl $crate::guest::WasiTlsView for $host {
            fn tls(&mut self) -> $crate::guest::WasiTlsCtxView<'_> {
                $crate::guest::WasiTlsView::tls(&mut self.$field)
            }
        }

        impl $crate::guest::Guest for $host {
            fn guest(&self) -> &$crate::guest::GuestState {
                &self.$field
            }

            fn guest_mut(&mut self) -> &mut $crate::guest::GuestState {
                &mut self.$field
            }
        }
    };
}

/// The bytes of a Wasm page, the unit a memory, the GC heap among them, grows by.
const WASM_PAGE_SIZE: u64 = 64 << 10;

/// [`runtime_config`] under the runtime knobs and profiling mode a run chose.
#[must_use]
pub fn run_config(profile: &ProfileMode, knobs: &RuntimeKnobs) -> Config {
    let mut config = runtime_config();
    config.collector(knobs.collector);
    // A heap starting past the limit would fail before the guest ran. wasmtime
    // rounds the start up to a whole Wasm page, so a limit off a page rounds
    // it down first.
    config.gc_heap_initial_size(knobs.max_memory.map_or(knobs.gc_heap_initial_size, |max| {
        knobs.gc_heap_initial_size.min(max & !(WASM_PAGE_SIZE - 1))
    }));
    if knobs.report_fuel {
        meter_fuel(&mut config);
    }

    match profile {
        ProfileMode::None => {}
        ProfileMode::JitDump => {
            config.profiler(ProfilingStrategy::JitDump);
        }
        ProfileMode::PerfMap => {
            config.profiler(ProfilingStrategy::PerfMap);
        }
        ProfileMode::Guest(_) => {
            config.epoch_interruption(true);
        }
    }

    config
}

/// [`run_config`], compiling at `opt_level` under the knobs Cranelift reads.
#[cfg(feature = "cranelift")]
#[must_use]
pub fn create_config(opt_level: OptLevel, profile: &ProfileMode, knobs: &RuntimeKnobs) -> Config {
    let mut config = run_config(profile, knobs);
    config.cranelift_opt_level(opt_level);
    if let Some(bytes) = knobs.function_alignment {
        // SAFETY: a minimum alignment changes where code lands, never what it
        // computes, so no setting of it can miscompile.
        unsafe {
            config.cranelift_flag_set(
                "log2_min_function_alignment",
                &bytes.trailing_zeros().to_string(),
            );
        }
    }
    if knobs.no_spectre_mitigation {
        // SAFETY: the guard only stops a speculative read past a bound; the
        // bounds check itself stays, so no access a guest makes changes.
        unsafe {
            config.cranelift_flag_set("enable_heap_access_spectre_mitigation", "false");
        }
    }
    config
}

/// A store over `state`, each of whose memories grows to `max_memory` bytes
/// at most. On a metering engine it holds fuel it can never exhaust, so
/// `--report-fuel` observes the guest without stopping it.
#[must_use]
pub fn new_store<T: Guest>(engine: &Engine, state: T, max_memory: Option<u64>) -> Store<T> {
    let mut store = guest_store(engine, state);
    if let Some(bytes) = max_memory {
        store.data_mut().guest_mut().limits = StoreLimitsBuilder::new()
            .memory_size(usize::try_from(bytes).expect("a host's usize holds a u64"))
            .build();
        store.limiter(|state| &mut state.guest_mut().limits);
    }
    if engine.get_consume_fuel() {
        store.set_fuel(u64::MAX).expect("the engine meters fuel");
        store.data_mut().guest_mut().fuel_start = Some(u64::MAX);
    }
    store
}

/// The fuel `store` has spent since [`new_store`] filled it, or `None` when
/// its engine does not meter.
pub fn fuel_spent<T: Guest>(store: impl AsContext<Data = T>) -> Option<u64> {
    let store = store.as_context();
    let start = store.data().guest().fuel_start?;
    Some(start - store.get_fuel().expect("the engine meters fuel"))
}

fn process_view<T: Guest>(state: &mut T) -> ProcessView<'_> {
    state.guest_mut().process_view()
}

fn worker_view<T: Guest>(state: &mut T) -> WorkerView<'_> {
    state.guest_mut().worker_view()
}

/// A linker holding what every guest may reach.
///
/// # Errors
///
/// Returns an error if a binding cannot be added to the linker.
pub fn host_linker<T: WorkerState>(engine: &Engine) -> Result<Linker<T>> {
    let mut linker: Linker<T> = Linker::new(engine);
    wasmtime_wasi::p3::add_to_linker(&mut linker)?;
    wasmtime_wasi_http::p3::add_to_linker(&mut linker)?;
    wasmtime_wasi_tls::p3::add_to_linker(&mut linker)?;
    add_timezone_to_linker(&mut linker)?;
    add_process_to_linker(&mut linker, process_view::<T>)?;
    add_worker_to_linker(&mut linker, worker_view::<T>)?;
    Ok(linker)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_directory_that_cannot_be_opened_is_named() {
        let Err(error) = Preopens::open(
            &[("/nonexistent/grant".to_string(), ".".to_string())],
            ProcessGrant::Denied,
            NetPolicy::new(NetGrant::NONE, GrantedBy::Options),
        ) else {
            panic!("a missing directory opened");
        };
        assert_eq!(error.to_string(), cannot_open("/nonexistent/grant"));
        assert!(error.source().is_some(), "the OS's reason is kept");
    }
}
