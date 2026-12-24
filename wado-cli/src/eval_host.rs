//! The `wado` host for `core:eval`: compile a source string as a command, run
//! it on [`ProgramRunner`], or have a runner run it, and cache the outcome.
//!
//! See WEP 2026-09-26 (Eval).

use std::panic::resume_unwind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;

use sha2::{Digest, Sha256};
use tokio::sync::{OnceCell, OwnedSemaphorePermit, Semaphore, TryAcquireError, oneshot};

use wado_compiler::hashmap::IndexMap;
use wado_compiler::{
    CompilerHost, CompilerOptions, DependencyIndex, Diagnostic, LogLevel, ModuleDir, Severity,
    SourceError,
};
use wado_lsp::FilesystemCompilerHost;
use wado_lsp::host::discovery::{Disk, PackageFiles, RootLock, absolute};
use wado_lsp::host::{dependency_index_from, is_absent};
use wado_manifest::DevDependencies;

use crate::COMPILER_STACK_SIZE;
use crate::cache::BuildOwner;
use crate::compile::{EntryPackage, render_error_diagnostics};
use crate::fingerprint::compiler_digest;
use crate::knobs::{CompileKnobs, cores};
use wado_host::eval_program::{
    CompileFailure, MEMORY_CEILING, Outcome, ProgramRunner, Status, eval_host, eval_opt_level,
};
use wado_host::fingerprint::{Input, hash_field, hex32, write_entry};
use wado_host::guest::GuestState;
use wado_host::read_log::ReadLog;
use wado_host::sync::{current_thread_runtime, join_in_drop, joined, lock};
use wado_host::test_run::TestClock;

/// The file name an evaluated program's diagnostics carry, placed in the
/// calling file's directory, where the dependency index is anchored.
const EVAL_FILE: &str = "eval.wado";

/// How long a compile may run. Only a compiler bug makes one loop, and a
/// machine-dependent limit is why a timeout is never cached.
const COMPILE_TIME_LIMIT: Duration = Duration::from_secs(120);

/// The host a key names for a program this process runs: the compiler's digest
/// tells it already.
const THIS_HOST: &str = "";

/// The `core:eval` host for one `wado run`, `serve` or `test`, shared by every
/// guest in it.
pub struct EvalHost {
    /// Read when the run starts for a test, and at the first `eval` for a
    /// program, which may never call it.
    compiler_digest: OnceLock<[u8; 32]>,
    knobs: CompileKnobs,
    runner: ProgramRunner<GuestState>,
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
            runner: ProgramRunner::new(knobs.opt_level),
            slots: Mutex::new(IndexMap::default()),
            dependencies: Mutex::new(IndexMap::default()),
            cpu,
            strandable: Arc::new(Semaphore::new(parallelism - 1)),
            stranded: Mutex::default(),
            idle: Mutex::default(),
        }
    }

    /// What the outcome depends on that is known before the compile. The
    /// dependency sources it reads are not, so the entry records them. `host`
    /// is what the program runs on.
    fn key(&self, host: &str, source: &str, fuel: u64, deps: &Dependencies) -> [u8; 32] {
        let mut hasher = Sha256::new();
        hasher.update(self.compiler_digest.get_or_init(compiler_digest));
        hash_field(&mut hasher, host.as_bytes());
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
        let key = self.key(THIS_HOST, &source, fuel, &deps);
        let slot = Arc::clone(lock(&self.slots).entry(key).or_default());
        let outcome = slot
            .get_or_init(|| self.evaluate(key, source, fuel, deps, budget))
            .await
            .clone();
        let mut slots = lock(&self.slots);
        // A waiter leaving late must not evict a newer slot for the same key.
        if slots.get(&key).is_some_and(|live| Arc::ptr_eq(live, &slot)) {
            slots.swap_remove(&key);
        }
        outcome
    }

    /// What `caller`'s `eval` of `source` asks of the runner on `host`.
    pub async fn prepare_for(
        &self,
        host: &str,
        caller: &Caller,
        source: String,
        fuel: u64,
    ) -> Prepared {
        let deps = self.dependencies_of(caller);
        let key = self.key(host, &source, fuel, &deps);
        self.prepare(key, source, deps, Budget::Runner).await
    }

    /// The outcome cached under `key`, or `source` compiled.
    async fn prepare(
        &self,
        key: [u8; 32],
        source: String,
        deps: Arc<Dependencies>,
        budget: Budget,
    ) -> Prepared {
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
            return Prepared::Settled(entry.outcome);
        }
        let (compiled, inputs) = self.compile(source, deps, budget).await;
        let record = Record(path.zip(inputs));
        match compiled {
            Compiled::Wasm(wasm) => Prepared::Program { wasm, record },
            Compiled::Failed(failure) => {
                Prepared::Settled(record.keep(Outcome::CompileFailed(failure)))
            }
            Compiled::TimedOut => Prepared::Settled(Outcome::CompileTimedOut),
        }
    }

    async fn evaluate(
        self: &Arc<Self>,
        key: [u8; 32],
        source: String,
        fuel: u64,
        deps: Arc<Dependencies>,
        budget: Budget,
    ) -> Outcome {
        let (wasm, record) = match self.prepare(key, source, deps, budget).await {
            Prepared::Settled(outcome) => return outcome,
            Prepared::Program { wasm, record } => (wasm, record),
        };
        let host = Arc::clone(self);
        let permit = self.permit_on(budget).await;
        // The AOT compile takes seconds, so it runs off the async workers, on a
        // runtime of its own as the compile does.
        let outcome = joined(
            tokio::task::spawn_blocking(move || {
                let _permit = permit;
                host.runner.run(&wasm, fuel)
            })
            .await,
        );
        record.keep(outcome)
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
            // A failure carries its errors and a success nothing, so a level
            // that logs more has the compile work out remarks nobody reads.
            log_level: Some(LogLevel::Error),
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
    /// Empty where the caller is in no package, a detached one among them, or
    /// its manifest is invalid, which the caller's own compile reports.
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
        let project = match caller.package.manifest(&caller.file, &Disk) {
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

/// What an `eval` comes to before anything runs.
pub enum Prepared {
    /// The outcome: a cached one, or that of a program that did not compile.
    Settled(Outcome),
    /// The compiled program, still to run, and where its outcome is cached.
    Program { wasm: Vec<u8>, record: Record },
}

/// Where a program's outcome is cached, and the files its compile read. `None`
/// where there is no cache, or nothing the files say vouches for the outcome.
pub struct Record(Option<(PathBuf, Vec<Input>)>);

impl Record {
    fn keep(self, outcome: Outcome) -> Outcome {
        let Some((path, inputs)) = self.0 else {
            return outcome;
        };
        let entry = Entry { inputs, outcome };
        write_entry(&path, &entry);
        entry.outcome
    }

    /// Cache what the program came to on a runner, if it exited with 0. A
    /// device can fail for a reason of its own, such as another process
    /// holding it, and that failure must not outlive the reason.
    pub fn keep_success(self, outcome: Outcome) {
        if matches!(&outcome, Outcome::Ran(ran) if matches!(ran.status, Status::Exited(0))) {
            self.keep(outcome);
        }
    }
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

/// The file whose program calls `eval`, and how the command running it built
/// it, which a program it evaluates is built as too.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Caller {
    file: PathBuf,
    /// Whether the build imports its package's dev-dependencies.
    dev: DevDependencies,
    owner: BuildOwner,
    /// The package whose dependencies a program the caller evaluates reaches.
    package: EntryPackage,
}

impl Caller {
    /// A caller built from `file`, in its own package, for `owner`.
    #[must_use]
    pub fn new(file: impl Into<PathBuf>, dev: DevDependencies, owner: BuildOwner) -> Self {
        Self {
            file: file.into(),
            dev,
            owner,
            package: EntryPackage::Nearest,
        }
    }

    /// A caller at `file`, the entry of a dependency `package` governs, run
    /// for `owner`.
    #[must_use]
    pub fn of_dependency(file: PathBuf, package: EntryPackage, owner: BuildOwner) -> Self {
        Self {
            file,
            dev: DevDependencies::Excluded,
            owner,
            package,
        }
    }

    /// The package whose manifest governs the caller's build.
    #[must_use]
    pub fn package(&self) -> EntryPackage {
        self.package.clone()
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
            test.clock.enter_eval();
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
            test.clock.leave_eval();
        }
        outcome
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use tokio::sync::Semaphore;

    use super::EvalHost;
    use crate::knobs::CompileKnobs;
    use wado_host::options::OptLevel as Level;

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
}
