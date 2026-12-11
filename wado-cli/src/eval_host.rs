//! The `wado` host for `core:eval`: compile a source string as a command,
//! run it with nothing but stdout, stderr, exit and a fixed-seed insecure
//! `wasi:random`, and cache the outcome.
//!
//! See WEP 2026-09-26 (Eval).

use std::panic::resume_unwind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use tokio::sync::{OnceCell, OwnedSemaphorePermit, Semaphore, TryAcquireError, oneshot};
use wasmtime::component::{Component, HasSelf, Linker, ResourceTable};
use wasmtime::{Engine, GcHeapOutOfMemory, ResourceLimiter, Store, Trap};
use wasmtime_wasi::cli::{WasiCli, WasiCliView};
use wasmtime_wasi::p2::pipe::MemoryOutputPipe;
use wasmtime_wasi::p3::bindings::Command;
use wasmtime_wasi::p3::bindings::cli::{exit, stderr, stdout};
use wasmtime_wasi::{I32Exit, WasiCtx, WasiCtxView, WasiView};

use wado_compiler::hashmap::IndexMap;
use wado_compiler::{
    CompilerHost, CompilerOptions, DependencyIndex, Diagnostic, ModuleDir, Severity, SourceError,
};
use wado_lsp::FilesystemCompilerHost;
use wado_lsp::host::discovery::{Disk, PackageFiles, RootLock, absolute};
use wado_lsp::host::{dependency_index_from, is_absent};
use wado_manifest::DevDependencies;

use crate::COMPILER_STACK_SIZE;
use crate::cache::BuildOwner;
use crate::compile::{load_nearest_manifest, render_error_diagnostics};
use crate::fingerprint::{Input, compiler_digest, hash_field, write_entry};
use crate::kiln_provider::hex32;
use crate::knobs::{CompileKnobs, cores};
use crate::run_cache::ReadLog;
use wado_host::engine::{DEFAULT_GC_HEAP_INITIAL_SIZE, fuel_engine};
use wado_host::guest::CAPTURED_STDIO_CAPACITY;
use wado_host::options::OptLevel;
use wado_host::random;
use wado_host::sync::{join_in_drop, joined, lock};

wasmtime::component::bindgen!({
    inline: "package wado:eval-runner; world runner { import core:eval/eval-host@0.1.0; }",
    path: "../wado-compiler/lib/core/eval",
    world: "wado:eval-runner/runner",
    imports: { default: async },
    additional_derives: [serde::Serialize, serde::Deserialize],
});

use self::core::eval::eval_host::{self, CompileFailure, Outcome, Ran, Status, TrapKind};

/// The file name an evaluated program's diagnostics carry, placed in the
/// calling file's directory, where the dependency index is anchored.
const EVAL_FILE: &str = "eval.wado";

/// How long a compile may run. Only a compiler bug makes one loop, and a
/// machine-dependent limit is why a timeout is never cached.
const COMPILE_TIME_LIMIT: Duration = Duration::from_secs(120);

/// The most any one memory of an evaluated program may grow to, in bytes.
const MEMORY_CEILING: usize = 1 << 30;

/// The most elements any one table may grow to: as many pointers as fit under
/// [`MEMORY_CEILING`]. Derived from it, so the cache key covers it.
const TABLE_CEILING: usize = MEMORY_CEILING / size_of::<usize>();

// The GC heap grows through the same limiter, so it has to start below the
// ceiling or no program could allocate at all.
const _: () = assert!(MEMORY_CEILING as u64 > DEFAULT_GC_HEAP_INITIAL_SIZE);

/// The `wasi:cli` interfaces the program is linked against, beside
/// [`random::INTERFACES`].
const CLI_INTERFACES: &[&str] = &[
    "wasi:cli/types@0.3.0",
    "wasi:cli/stdout@0.3.0",
    "wasi:cli/stderr@0.3.0",
    "wasi:cli/exit@0.3.0",
];

/// Whether the program's linker provides `interface`. A component importing
/// anything else is refused as `Unavailable` before it is instantiated.
fn is_linked(interface: &str) -> bool {
    CLI_INTERFACES.contains(&interface) || random::INTERFACES.contains(&interface)
}

/// The level an evaluated program compiles at: the test's, but no higher than
/// `-O1`. A test evaluates a program per case, so the compile is most of its
/// cost, and `-O2` compiles a generated Gale parser in 1.5 times what `-O1`
/// takes.
const fn eval_opt_level(test: OptLevel) -> OptLevel {
    match test {
        OptLevel::O0 => OptLevel::O0,
        OptLevel::O1 | OptLevel::O2 | OptLevel::O3 | OptLevel::Os => OptLevel::O1,
    }
}

/// The `core:eval` host for one `wado run`, `serve` or `test`, shared by every
/// guest in it.
pub struct EvalHost {
    /// Read when the run starts for a test, and at the first `eval` for a
    /// program, which may never call it.
    compiler_digest: OnceLock<[u8; 32]>,
    knobs: CompileKnobs,
    engine: OnceLock<(Engine, Linker<Program>)>,
    /// One slot per key being evaluated, so calls sharing a key at once
    /// evaluate once. A resolved slot leaves, and a later call reads the cache.
    slots: Mutex<IndexMap<[u8; 32], Arc<OnceCell<Outcome>>>>,
    /// Each caller's dependencies, resolved once per run.
    dependencies: Mutex<IndexMap<Caller, Arc<Dependencies>>>,
    /// The runner's CPU budget. A test gives its permit back inside `eval`,
    /// which takes one here for each piece of work it does itself, so nothing
    /// waiting inside `eval` holds one.
    cpu: Arc<Semaphore>,
    /// How many of `cpu`'s permits compiles past the limit may keep: one fewer
    /// than the budget, so compiles that never end cannot stall the run.
    strandable: Arc<Semaphore>,
    /// The threads of compiles past the limit, joined when the host drops so
    /// a panic on one still ends the run.
    stranded: Mutex<Vec<CompileThread>>,
    /// Compile threads waiting for the next compile. A compile leaves the
    /// stdlib and dependency snapshots on its thread, which the next one there
    /// seeds from.
    idle: Mutex<Vec<Worker>>,
}

impl Drop for EvalHost {
    /// A compile still running when the run ends is not waited for, but one
    /// already panicking is.
    fn drop(&mut self) {
        let stranded = std::mem::take(
            self.stranded
                .get_mut()
                .unwrap_or_else(PoisonError::into_inner),
        );
        for compile in stranded.into_iter().filter(CompileThread::has_ended) {
            join_in_drop(compile.thread);
        }
        let idle = std::mem::take(self.idle.get_mut().unwrap_or_else(PoisonError::into_inner));
        for Worker { jobs, thread } in idle {
            drop(jobs);
            join_in_drop(thread.thread);
        }
    }
}

impl EvalHost {
    /// A host compiling at [`eval_opt_level`] and with the test's `-f` flags,
    /// on permits of `cpu`, which holds `parallelism` of them. `--no-cache`
    /// skips reading the outcome cache.
    #[must_use]
    pub fn new(knobs: &CompileKnobs, cpu: Arc<Semaphore>, parallelism: usize) -> Self {
        let host = Self::unstarted(knobs, cpu, parallelism);
        host.compiler_digest.get_or_init(compiler_digest);
        host
    }

    /// The host `wado run` and `wado serve` give a program, compiling on every
    /// core.
    #[must_use]
    pub fn for_programs(knobs: &CompileKnobs) -> Self {
        Self::unstarted(knobs, Arc::new(Semaphore::new(cores())), cores())
    }

    fn unstarted(knobs: &CompileKnobs, cpu: Arc<Semaphore>, parallelism: usize) -> Self {
        assert!(parallelism > 0, "a CPU budget of zero never runs anything");
        Self {
            compiler_digest: OnceLock::new(),
            knobs: CompileKnobs {
                opt_level: eval_opt_level(knobs.opt_level),
                ..knobs.clone()
            },
            engine: OnceLock::new(),
            slots: Mutex::new(IndexMap::default()),
            dependencies: Mutex::new(IndexMap::default()),
            cpu,
            strandable: Arc::new(Semaphore::new(parallelism - 1)),
            stranded: Mutex::default(),
            idle: Mutex::default(),
        }
    }

    /// What the outcome depends on that is known before the compile. The
    /// dependency sources it reads are not, so the entry records them.
    fn key(&self, source: &str, fuel: u64, deps: &Dependencies) -> [u8; 32] {
        let mut hasher = Sha256::new();
        hasher.update(self.compiler_digest.get_or_init(compiler_digest));
        hash_index(&mut hasher, &deps.index);
        hasher.update((deps.index.packages.len() as u64).to_le_bytes());
        for (lib, package) in &deps.index.packages {
            hash_field(&mut hasher, lib.as_bytes());
            hash_index(&mut hasher, package);
        }
        hash_field(
            &mut hasher,
            format!("{:?}", self.knobs.opt_level).as_bytes(),
        );
        hasher.update((self.knobs.codegen_flags.len() as u64).to_le_bytes());
        for flag in &self.knobs.codegen_flags {
            hash_field(&mut hasher, flag.as_bytes());
        }
        hasher.update(fuel.to_le_bytes());
        hasher.update((MEMORY_CEILING as u64).to_le_bytes());
        hash_field(&mut hasher, source.as_bytes());
        hasher.finalize().into()
    }

    /// A permit of the runner's CPU budget, for work about to use a CPU.
    async fn cpu_permit(&self) -> OwnedSemaphorePermit {
        Arc::clone(&self.cpu)
            .acquire_owned()
            .await
            .expect("the CPU semaphore is never closed")
    }

    /// A permit for work about to use a CPU on `budget`, none on a worker's.
    async fn permit_on(&self, budget: Budget) -> Option<OwnedSemaphorePermit> {
        match budget {
            Budget::Runner => Some(self.cpu_permit().await),
            Budget::Worker => None,
        }
    }

    fn dependencies_of(&self, caller: &Caller) -> Arc<Dependencies> {
        let mut dependencies = lock(&self.dependencies);
        Arc::clone(
            dependencies
                .entry(caller.clone())
                .or_insert_with(|| Arc::new(Dependencies::of(caller))),
        )
    }

    async fn outcome(
        self: &Arc<Self>,
        caller: &Caller,
        source: String,
        fuel: u64,
        budget: Budget,
    ) -> Outcome {
        let deps = self.dependencies_of(caller);
        let key = self.key(&source, fuel, &deps);
        let slot = Arc::clone(lock(&self.slots).entry(key).or_default());
        let outcome = slot
            .get_or_init(|| self.cached_or_evaluate(key, source, fuel, deps, budget))
            .await
            .clone();
        let mut slots = lock(&self.slots);
        // A waiter leaving late must not evict a newer slot for the same key.
        if slots.get(&key).is_some_and(|live| Arc::ptr_eq(live, &slot)) {
            slots.swap_remove(&key);
        }
        outcome
    }

    async fn cached_or_evaluate(
        self: &Arc<Self>,
        key: [u8; 32],
        source: String,
        fuel: u64,
        deps: Arc<Dependencies>,
        budget: Budget,
    ) -> Outcome {
        let path = deps
            .cache_dir
            .as_ref()
            .map(|dir| dir.join(format!("{}.json", hex32(&key))));
        if !self.knobs.no_cache
            && let Some(path) = &path
            && let Some(entry) = std::fs::read(path)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Entry>(&bytes).ok())
            && entry.inputs.iter().all(Input::unchanged)
        {
            return entry.outcome;
        }
        let (inputs, outcome) = self.evaluate(source, fuel, deps, budget).await;
        let Some(inputs) = inputs else {
            return outcome;
        };
        let entry = Entry { inputs, outcome };
        if let Some(path) = &path {
            write_entry(path, &entry);
        }
        entry.outcome
    }

    /// The outcome, and the files the compile read: `None` where nothing they
    /// say vouches for it.
    async fn evaluate(
        self: &Arc<Self>,
        source: String,
        fuel: u64,
        deps: Arc<Dependencies>,
        budget: Budget,
    ) -> (Option<Vec<Input>>, Outcome) {
        let (compiled, inputs) = self.compile(source, deps, budget).await;
        let wasm = match compiled {
            Compiled::Wasm(wasm) => wasm,
            Compiled::Failed(failure) => return (inputs, Outcome::CompileFailed(failure)),
            Compiled::TimedOut => return (inputs, Outcome::CompileTimedOut),
        };
        let host = Arc::clone(self);
        let permit = self.permit_on(budget).await;
        // The AOT compile takes seconds, so it runs off the async workers, on a
        // runtime of its own as the compile does.
        let outcome = joined(
            tokio::task::spawn_blocking(move || {
                let _permit = permit;
                let (engine, linker) = host.engine();
                current_thread_runtime().block_on(run(engine, linker, &wasm, fuel))
            })
            .await,
        );
        (inputs, outcome)
    }

    /// The compile's future is `!Send`, so it runs on a thread of its own. Past
    /// the limit that thread is abandoned, not stopped: nothing can interrupt a
    /// compile. It is not one of the runtime's blocking threads, which the
    /// runtime would wait for when `wado test` shuts it down. The thread holds
    /// a CPU permit until it ends, so abandoned threads and running tests
    /// share one budget, as far as [`Self::abandon`] lets them.
    ///
    /// A panic on either thread `evaluate` starts is a bug in the compiler or
    /// the host, so it ends the run.
    async fn compile(
        &self,
        source: String,
        deps: Arc<Dependencies>,
        budget: Budget,
    ) -> (Compiled, Option<Vec<Input>>) {
        let options = CompilerOptions {
            opt_level: self.knobs.compiler_opt_level(),
            codegen_flags: self.knobs.codegen_flags.clone(),
            ..CompilerOptions::default()
        };
        let held = Arc::new(Mutex::new(Vec::from_iter(self.permit_on(budget).await)));
        let worker = lock(&self.idle).pop().unwrap_or_else(Worker::spawn);
        let report = worker.compile(source, options, deps, Arc::clone(&held));
        match tokio::time::timeout(COMPILE_TIME_LIMIT, report).await {
            Ok(Ok(compiled)) => {
                lock(&self.idle).push(worker);
                compiled
            }
            Ok(Err(_unsent)) => resume_unwind(
                worker
                    .thread
                    .thread
                    .join()
                    .expect_err("only a panic ends the compile thread unreported"),
            ),
            Err(_elapsed) => {
                // Closing its queue ends the thread once the compile does.
                self.abandon(&held, worker.thread);
                (Compiled::TimedOut, None)
            }
        }
    }

    /// Leave `held` to a compile past the limit, with a strand permit beside its
    /// CPU permit, or with neither once [`Self::strandable`] runs out.
    fn abandon(&self, held: &Mutex<Vec<OwnedSemaphorePermit>>, thread: CompileThread) {
        match Arc::clone(&self.strandable).try_acquire_owned() {
            Ok(strand) => lock(held).push(strand),
            Err(TryAcquireError::NoPermits) => lock(held).clear(),
            Err(TryAcquireError::Closed) => unreachable!("the strand semaphore is never closed"),
        }
        lock(&self.stranded).push(thread);
    }

    fn engine(&self) -> &(Engine, Linker<Program>) {
        self.engine.get_or_init(|| {
            let engine =
                fuel_engine(self.knobs.opt_level.to_wasmtime()).expect("building the eval engine");
            let linker = program_linker(&engine).expect("linking the eval host");
            (engine, linker)
        })
    }
}

enum Compiled {
    Wasm(Vec<u8>),
    Failed(CompileFailure),
    TimedOut,
}

/// The calling package's `[dependencies]`, as the evaluated program reaches
/// them. Nothing outside their packages is read.
struct Dependencies {
    /// The calling file's directory, which `index` is relative to.
    base: PathBuf,
    index: DependencyIndex,
    /// The root of each source dependency, absolute and normalized: the package
    /// whose `lib` its entry is, or the entry's own directory.
    roots: Vec<PathBuf>,
    /// The file of each component dependency, absolute and normalized.
    components: Vec<PathBuf>,
    /// The calling package's root, which no dependency's files include, even
    /// a dependency whose package holds it.
    caller_root: Option<PathBuf>,
    /// Where outcomes are cached: the caller's build's owner's derived
    /// directory. `None`, and so no cache, when the package's manifest is
    /// invalid.
    cache_dir: Option<PathBuf>,
    /// The lock pinning what the evaluated program reaches: the caller's build's.
    lock: RootLock,
}

impl Dependencies {
    /// Empty where the caller is in no package, a prebuilt component among
    /// them, or its manifest is invalid, which the caller's own compile reports.
    fn of(caller: &Caller) -> Self {
        let base = caller
            .file
            .parent()
            .expect("the caller is a file, so it has a parent")
            .to_path_buf();
        let lock = caller.owner.lock_in(&base, &Disk);
        let cache_dir = caller.owner.derived_dir("eval");
        let none = |cache_dir| Self {
            base: base.clone(),
            index: DependencyIndex::default(),
            roots: Vec::new(),
            components: Vec::new(),
            caller_root: None,
            cache_dir,
            lock: lock.clone(),
        };
        // What the index binds keys an outcome, so the files it read need not.
        let found = match caller.package {
            CallerPackage::Own => load_nearest_manifest(&caller.file, &Disk),
            CallerPackage::None => Ok(None),
        };
        let project = match found {
            Ok(Some(project)) => project,
            Ok(None) => return none(cache_dir),
            Err(_) => return none(None),
        };
        let index = dependency_index_from(
            &project.manifest,
            caller.dev,
            &project.root,
            &base,
            &lock,
            &Disk,
        );
        let from_base = |entry: &String| absolute(&base.join(entry));
        Self {
            roots: index
                .packages
                .iter()
                .map(|(entry, package)| dependency_root(&from_base(entry), package))
                .collect(),
            components: [&index]
                .into_iter()
                .chain(index.packages.values())
                .flat_map(|package| package.components.values())
                .map(from_base)
                .collect(),
            caller_root: Some(absolute(&project.root)),
            cache_dir,
            base,
            index,
            lock,
        }
    }

    /// Whether `file` is one of a dependency's own.
    fn holds(&self, file: &Path) -> bool {
        self.components.iter().any(|component| component == file)
            || self.roots.iter().any(|root| {
                file.starts_with(root)
                    && !self
                        .caller_root
                        .as_ref()
                        .is_some_and(|caller| caller.starts_with(root) && file.starts_with(caller))
            })
    }
}

/// Hash what one package's index binds, its `packages` aside. Destructured
/// whole, so a field added to the index is one this has to hash.
fn hash_index(hasher: &mut Sha256, index: &DependencyIndex) {
    let DependencyIndex {
        resolved,
        components,
        unresolved,
        manifest,
        packages: _,
        exports,
        excluded_dev,
    } = index;
    for entries in [resolved, components, unresolved, exports] {
        hasher.update((entries.len() as u64).to_le_bytes());
        for (name, entry) in entries {
            hash_field(hasher, name.as_bytes());
            hash_field(hasher, entry.as_bytes());
        }
    }
    hasher.update((excluded_dev.len() as u64).to_le_bytes());
    for name in excluded_dev {
        hash_field(hasher, name.as_bytes());
    }
    let manifest = manifest.as_ref().map(|m| (&m.path, &m.error));
    hash_field(hasher, format!("{manifest:?}").as_bytes());
}

/// The directory a dependency whose entry module is `entry` and whose index is
/// `package` reads from: the root of its manifest, and otherwise the directory
/// holding `entry`, a single-file dependency.
fn dependency_root(entry: &Path, package: &DependencyIndex) -> PathBuf {
    let dir = match &package.manifest {
        Some(manifest) => Path::new(&manifest.path),
        None => entry,
    };
    dir.parent()
        .expect("a manifest or an entry module is a file, so it has a parent")
        .to_path_buf()
}

/// The compiler host an evaluated program compiles on: it serves the files of
/// the calling package's dependencies and records each one it reads.
struct DependencyHost {
    /// Answers which package a module lies in, as a compile of the caller does.
    packages: FilesystemCompilerHost,
    deps: Arc<Dependencies>,
    diagnostics: Mutex<Vec<Diagnostic>>,
    read: ReadLog,
}

impl DependencyHost {
    fn new(deps: Arc<Dependencies>) -> Self {
        Self {
            packages: FilesystemCompilerHost::new(deps.base.clone()),
            deps,
            diagnostics: Mutex::default(),
            read: ReadLog::default(),
        }
    }
}

impl PackageFiles for DependencyHost {
    fn read(&self, path: &Path) -> std::io::Result<String> {
        self.read.read(path)
    }
}

impl CompilerHost for DependencyHost {
    async fn load_source(&self, path: &str) -> Result<Vec<u8>, SourceError> {
        let file = absolute(&self.deps.base.join(path));
        if !self.deps.holds(&file) {
            return Err(SourceError::NotFound {
                path: path.to_string(),
            });
        }
        self.read.read_bytes(&file).map_err(|e| {
            let path = path.to_string();
            if is_absent(&e) {
                SourceError::NotFound { path }
            } else {
                SourceError::IoError {
                    path,
                    message: e.to_string(),
                }
            }
        })
    }

    fn emit_diagnostic(&self, diagnostic: Diagnostic) {
        lock(&self.diagnostics).push(diagnostic);
    }

    fn dependency_index(&self) -> DependencyIndex {
        self.deps.index.clone()
    }

    fn module_dir(&self, path: &str) -> ModuleDir {
        self.packages.module_dir_with(path, self)
    }

    fn package_index(&self, root: &str) -> DependencyIndex {
        self.packages
            .package_index_with(root, &self.deps.lock, self)
    }

    fn unpackaged_index(&self) -> DependencyIndex {
        self.packages.unpackaged_index()
    }

    /// An outcome is keyed by [`compiler_digest`], which covers the whole
    /// stdlib.
    fn stdlib_module_read(&self, _import_path: &str) {}
}

/// A cached outcome, valid while every file the compile read is unchanged.
#[derive(serde::Serialize, serde::Deserialize)]
struct Entry {
    inputs: Vec<Input>,
    outcome: Outcome,
}

/// A thread that compiles what its queue hands it, one compile at a time.
struct Worker {
    jobs: mpsc::Sender<Box<dyn FnOnce() + Send>>,
    thread: CompileThread,
}

impl Worker {
    fn spawn() -> Self {
        let (jobs, queue) = mpsc::channel::<Box<dyn FnOnce() + Send>>();
        let panicked = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&panicked);
        let thread = std::thread::Builder::new()
            .name("eval-compile".to_string())
            .stack_size(COMPILER_STACK_SIZE)
            .spawn(move || {
                let _flag = PanicFlag(flag);
                for job in queue {
                    job();
                }
            })
            .expect("spawning the eval compile thread");
        Self {
            jobs,
            thread: CompileThread { thread, panicked },
        }
    }

    /// Compile `source`, holding `held` until the compile ends, and report the
    /// outcome and the files it read on the returned channel. A panic drops
    /// the sender unsent.
    fn compile(
        &self,
        source: String,
        options: CompilerOptions,
        deps: Arc<Dependencies>,
        held: Arc<Mutex<Vec<OwnedSemaphorePermit>>>,
    ) -> oneshot::Receiver<(Compiled, Option<Vec<Input>>)> {
        let (report, compiled) = oneshot::channel();
        let job =
            move || {
                let _held = held;
                let host = DependencyHost::new(deps);
                let compiled = current_thread_runtime().block_on(
                    wado_compiler::compile_with_options(&source, &host, Some(EVAL_FILE), options),
                );
                let compiled = match compiled {
                    Ok(result) => Compiled::Wasm(result.wasm),
                    Err(_) => Compiled::Failed(compile_failure(&lock(&host.diagnostics))),
                };
                // Past the limit nobody is listening, and the outcome is dropped.
                let _ = report.send((compiled, host.read.reads()));
            };
        self.jobs
            .send(Box::new(job))
            .expect("an idle compile thread takes jobs");
        compiled
    }
}

/// A compile's thread, and whether a panic is unwinding out of it.
struct CompileThread {
    thread: JoinHandle<()>,
    panicked: Arc<AtomicBool>,
}

impl CompileThread {
    /// Whether joining it now waits at most for the end of an unwind.
    fn has_ended(&self) -> bool {
        self.thread.is_finished() || self.panicked.load(Ordering::Acquire)
    }
}

/// Raised as a panic unwinds out of the thread that holds it.
struct PanicFlag(Arc<AtomicBool>);

impl Drop for PanicFlag {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.0.store(true, Ordering::Release);
        }
    }
}

fn compile_failure(diagnostics: &[Diagnostic]) -> CompileFailure {
    CompileFailure {
        rendered: render_error_diagnostics(diagnostics).expect("a failed compile reports an error"),
        codes: diagnostics
            .iter()
            .filter(|d| matches!(d.severity, Severity::Error | Severity::Fatal))
            .map(|d| d.code.to_string())
            .collect(),
    }
}

pub(crate) fn current_thread_runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("building a current-thread runtime")
}

/// The store data of an evaluated program.
struct Program {
    ctx: WasiCtx,
    table: ResourceTable,
    ceiling: Ceiling,
}

impl WasiView for Program {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView {
            ctx: &mut self.ctx,
            table: &mut self.table,
        }
    }
}

/// Stops a program that would grow a memory past [`MEMORY_CEILING`] or a table
/// past [`TABLE_CEILING`]. It fails the growth rather than denying it, so the
/// program stops on an error that [`stopped`] can name.
struct Ceiling;

#[derive(Debug)]
struct CeilingReached;

impl std::fmt::Display for CeilingReached {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("grew past the eval ceiling")
    }
}

impl std::error::Error for CeilingReached {}

fn within(desired: usize, ceiling: usize) -> wasmtime::Result<bool> {
    if desired > ceiling {
        return Err(CeilingReached.into());
    }
    Ok(true)
}

impl ResourceLimiter for Ceiling {
    fn memory_growing(
        &mut self,
        _current: usize,
        desired: usize,
        _maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        within(desired, MEMORY_CEILING)
    }

    fn table_growing(
        &mut self,
        _current: usize,
        desired: usize,
        _maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        within(desired, TABLE_CEILING)
    }
}

fn program_linker(engine: &Engine) -> wasmtime::Result<Linker<Program>> {
    let mut linker = Linker::new(engine);
    stdout::add_to_linker::<_, WasiCli>(&mut linker, Program::cli)?;
    stderr::add_to_linker::<_, WasiCli>(&mut linker, Program::cli)?;
    exit::add_to_linker::<_, WasiCli>(&mut linker, Program::cli)?;
    random::add_to_linker(&mut linker)?;
    Ok(linker)
}

async fn run(engine: &Engine, linker: &Linker<Program>, wasm: &[u8], fuel: u64) -> Outcome {
    let component = Component::new(engine, wasm)
        .unwrap_or_else(|e| panic!("wasmtime rejected the compiler's output: {e:#}"));
    if let Some((name, _)) = component
        .component_type()
        .imports(engine)
        .find(|(name, _)| !is_linked(name))
    {
        return Outcome::Unavailable(name.to_string());
    }

    let stdout = MemoryOutputPipe::new(CAPTURED_STDIO_CAPACITY);
    let stderr = MemoryOutputPipe::new(CAPTURED_STDIO_CAPACITY);
    let mut builder = WasiCtx::builder();
    random::fixed_seed(&mut builder, 0);
    builder.stdout(stdout.clone());
    builder.stderr(stderr.clone());
    let mut store = Store::new(
        engine,
        Program {
            ctx: builder.build(),
            table: ResourceTable::new(),
            ceiling: Ceiling,
        },
    );
    store.limiter(|program| &mut program.ceiling);
    store.set_fuel(fuel).expect("the eval engine consumes fuel");

    let status = match Command::instantiate_async(&mut store, &component, linker).await {
        Ok(command) => {
            let ran = store
                .run_concurrent(async |accessor| command.wasi_cli_run().call_run(accessor).await)
                .await;
            match ran {
                Ok(Ok(Ok(()))) => Status::Exited(0),
                // How a command reports failure without calling exit; wasmtime's
                // own CLI exits with 1 on it.
                Ok(Ok(Err(()))) => Status::Exited(1),
                Ok(Err(e)) | Err(e) => stopped(&e),
            }
        }
        Err(e) => stopped(&e),
    };
    Outcome::Ran(Ran {
        stdout: stdout.contents().to_vec(),
        stderr: stderr.contents().to_vec(),
        status,
    })
}

/// How a program that did not return from `run` stopped.
fn stopped(error: &wasmtime::Error) -> Status {
    if let Some(I32Exit(code)) = error.downcast_ref::<I32Exit>() {
        return Status::Exited(*code);
    }
    // The GC heap swallows a failed growth and reports the allocation instead.
    if error.is::<CeilingReached>() || error.is::<GcHeapOutOfMemory<()>>() {
        return Status::OutOfMemory;
    }
    match error.downcast_ref::<Trap>() {
        Some(Trap::OutOfFuel) => Status::OutOfFuel,
        Some(trap) => Status::Trapped(trap_kind(*trap)),
        None => Status::Trapped(TrapKind::Other),
    }
}

fn trap_kind(trap: Trap) -> TrapKind {
    match trap {
        Trap::UnreachableCodeReached => TrapKind::Unreachable,
        Trap::StackOverflow => TrapKind::StackOverflow,
        Trap::MemoryOutOfBounds => TrapKind::MemoryOutOfBounds,
        Trap::TableOutOfBounds => TrapKind::TableOutOfBounds,
        Trap::IndirectCallToNull => TrapKind::IndirectCallToNull,
        Trap::BadSignature => TrapKind::BadSignature,
        Trap::IntegerOverflow => TrapKind::IntegerOverflow,
        Trap::IntegerDivisionByZero => TrapKind::IntegerDivisionByZero,
        Trap::BadConversionToInteger => TrapKind::BadConversionToInteger,
        Trap::NullReference => TrapKind::NullReference,
        Trap::ArrayOutOfBounds => TrapKind::ArrayOutOfBounds,
        Trap::AllocationTooLarge => TrapKind::AllocationTooLarge,
        Trap::CastFailure => TrapKind::CastFailure,
        _ => TrapKind::Other,
    }
}

/// The file whose program calls `eval`, and how the command running it built
/// it, which a program it evaluates is built as too.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Caller {
    file: PathBuf,
    /// Whether the build imports its package's dev-dependencies.
    dev: DevDependencies,
    owner: BuildOwner,
    package: CallerPackage,
}

/// Whose dependencies a program the caller evaluates reaches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum CallerPackage {
    /// Those of the package holding the caller's file.
    Own,
    /// None: the caller is a prebuilt component, of no package here.
    None,
}

impl Caller {
    /// A caller built from `file`, in its own package, for `owner`.
    #[must_use]
    pub fn new(file: impl Into<PathBuf>, dev: DevDependencies, owner: BuildOwner) -> Self {
        Self {
            file: file.into(),
            dev,
            owner,
            package: CallerPackage::Own,
        }
    }

    /// A caller that is the prebuilt component at `file`, run for `owner`.
    #[must_use]
    pub fn component(file: PathBuf, owner: BuildOwner) -> Self {
        Self {
            file,
            dev: DevDependencies::Excluded,
            owner,
            package: CallerPackage::None,
        }
    }

    /// A caller whose build belongs to `file`'s own package.
    #[must_use]
    pub fn of_entry(file: impl Into<PathBuf>, dev: DevDependencies) -> Self {
        let file = file.into();
        let owner = BuildOwner::of_entry(&file, &Disk);
        Self::new(file, dev, owner)
    }
}

/// One guest's handle on the [`EvalHost`]: which file is calling, and for a
/// test, what its time inside `eval` gives back.
pub struct EvalSession {
    host: Arc<EvalHost>,
    caller: Caller,
    test: Option<TestHold>,
    budget: Budget,
}

/// Whose CPUs an `eval` runs on.
#[derive(Clone, Copy)]
enum Budget {
    /// The runner's, which a test running on one of them gives back inside
    /// `eval`.
    Runner,
    /// A worker's own thread's. The test that started the worker keeps its
    /// permit while it waits on the answer, so a worker drawing on the runner's
    /// would wait on that test.
    Worker,
}

/// What a test holds outside `eval`: the CPU permit it runs on, empty only
/// inside `eval`, and the clock its time inside `eval` stops.
struct TestHold {
    cpu: Option<OwnedSemaphorePermit>,
    clock: Arc<TestClock>,
}

impl EvalSession {
    /// A session for a test in the file at `caller`, running on `cpu`.
    #[must_use]
    pub fn new(
        host: Arc<EvalHost>,
        caller: &str,
        cpu: OwnedSemaphorePermit,
        clock: Arc<TestClock>,
    ) -> Self {
        Self {
            host,
            caller: Caller::of_entry(caller, DevDependencies::Imported),
            test: Some(TestHold {
                cpu: Some(cpu),
                clock,
            }),
            budget: Budget::Runner,
        }
    }

    /// A session for the program `wado run`, `wado serve` or `wado tool` runs
    /// for `caller`, which no CPU budget or deadline holds to account.
    #[must_use]
    pub fn for_program(host: Arc<EvalHost>, caller: Caller) -> Self {
        Self {
            host,
            caller,
            test: None,
            budget: Budget::Runner,
        }
    }

    /// The session of a worker this session's program starts. A worker's time
    /// is its own thread's, so no test's CPU budget or deadline holds it.
    #[must_use]
    pub fn for_worker(&self) -> Self {
        Self {
            host: Arc::clone(&self.host),
            caller: self.caller.clone(),
            test: None,
            budget: Budget::Worker,
        }
    }
}

impl eval_host::Host for EvalSession {
    async fn run(&mut self, source: String, fuel: u64) -> Outcome {
        if let Some(test) = &mut self.test {
            lock(&test.clock.eval).entered = Some(Instant::now());
            drop(
                test.cpu
                    .take()
                    .expect("a test enters eval on its CPU permit"),
            );
        }
        let outcome = self
            .host
            .outcome(&self.caller, source, fuel, self.budget)
            .await;
        if let Some(test) = &mut self.test {
            test.cpu = Some(self.host.cpu_permit().await);
            let mut eval = lock(&test.clock.eval);
            let entered = eval
                .entered
                .take()
                .expect("a test leaves only the eval it entered");
            eval.paused += entered.elapsed();
        }
        outcome
    }
}

/// A test's own time, which its deadline counts: the time since it started,
/// less the time inside `eval`.
pub struct TestClock {
    start: Instant,
    eval: Mutex<EvalTime>,
}

#[derive(Default)]
struct EvalTime {
    paused: Duration,
    /// When the `eval` the test is inside began, where it is inside one.
    entered: Option<Instant>,
}

impl TestClock {
    #[must_use]
    pub fn new(start: Instant) -> Self {
        Self {
            start,
            eval: Mutex::default(),
        }
    }

    #[must_use]
    pub fn own(&self) -> Duration {
        let eval = lock(&self.eval);
        let inside = eval
            .entered
            .map_or(Duration::ZERO, |entered| entered.elapsed());
        self.start.elapsed().saturating_sub(eval.paused + inside)
    }
}

/// Link `core:eval` into a test linker, reaching each store's session through
/// `session`.
///
/// # Errors
///
/// Returns an error if the linker already defines the interface.
pub fn add_to_linker<T: Send + 'static>(
    linker: &mut Linker<T>,
    session: fn(&mut T) -> &mut EvalSession,
) -> wasmtime::Result<()> {
    eval_host::add_to_linker::<T, HasSelf<EvalSession>>(linker, session)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use tokio::sync::Semaphore;

    use super::{EvalHost, Outcome, current_thread_runtime, program_linker, run};
    use crate::knobs::CompileKnobs;
    use wado_host::engine::fuel_engine;
    use wado_host::options::OptLevel as Level;
    use wasm_encoder::{
        Component, ComponentImportSection, ComponentTypeRef, ComponentTypeSection, InstanceType,
    };
    use wasmtime::OptLevel;

    /// A component whose one import is an empty instance named `interface`.
    fn importing(interface: &str) -> Vec<u8> {
        let mut types = ComponentTypeSection::new();
        types.instance(&InstanceType::new());
        let mut imports = ComponentImportSection::new();
        imports.import(interface, ComponentTypeRef::Instance(0));
        let mut component = Component::new();
        component.section(&types).section(&imports);
        component.finish()
    }

    #[test]
    fn a_program_compiles_at_the_tests_level_capped_at_o1() {
        for (test, program) in [
            (Level::O0, Level::O0),
            (Level::O1, Level::O1),
            (Level::O2, Level::O1),
            (Level::O3, Level::O1),
            (Level::Os, Level::O1),
        ] {
            let knobs = CompileKnobs {
                opt_level: test,
                ..CompileKnobs::default()
            };
            let host = EvalHost::new(&knobs, Arc::new(Semaphore::new(1)), 1);
            assert_eq!(host.knobs.opt_level, program, "{test:?}");
        }
    }

    #[test]
    fn an_import_the_host_does_not_link_is_unavailable() {
        let engine = fuel_engine(OptLevel::None).expect("building the eval engine");
        let linker = program_linker(&engine).expect("linking the eval host");
        let wasm = importing("acme:absent/iface");
        let outcome = current_thread_runtime().block_on(run(&engine, &linker, &wasm, 1));
        assert!(matches!(outcome, Outcome::Unavailable(name) if name == "acme:absent/iface"));
    }
}
