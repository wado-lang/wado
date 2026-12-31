//! CLI-side [`GeneratorProvider`] implementation.
//!
//! Resolves a [`GeneratorModule`] into a [`ResolvedGenerator`] (wasm
//! bytes + options descriptor + source-closure hash) for the Kiln
//! driver. It has two variants:
//!
//! - [`GeneratorModule::LocalPath`] — an inline relative-path `module:
//!   "./generator.wado"`, a directory `module: "../package-gale"` (rewritten to
//!   its `[world]."core:kiln/generator"` entry by
//!   [`crate::compile::rewrite_local_dir_modules`]), or a *path*
//!   `[build-dependencies]` specifier (rewritten by
//!   [`crate::compile::prepare_kiln`]). All compile from source.
//! - [`GeneratorModule::Spec`] — a *registry* or *git* `[build-dependencies]`
//!   specifier (`module: "wado-lang:gale"` / `module: "lib:gale"`), or one whose
//!   source (`version` + `registry`) is supplied inline at the `use` site, which
//!   [`crate::compile::prepare_kiln`] pinned before the pipeline ran. A registry
//!   pin is pulled from the `core-kiln-generator` world sub-path as a prebuilt
//!   component and its options descriptor is recovered from the component WIT
//!   (see [`resolve_spec`] and [`crate::kiln_wit`]). A git pin compiles from
//!   source at its commit, against an index the build's pins give its
//!   dependencies.
//!
//! For `LocalPath`, `resolve` consults the cache (gated by `reuses_compiles`) and
//! falls back to a fresh [`wado_compiler::compile_with_options`] run on miss,
//! always rewriting the cache so a subsequent run sees a warm tree.
//!
//! A generator's identity is the hash of its source closure and of what its
//! imports resolved to, and its component
//! is stored under that hash, so a changed generator writes a new name rather
//! than overwriting one that no longer describes it. [`INDEX_FILE`] records
//! what the project last built, which is how a later run finds the component
//! without recompiling to learn its hash.
//!
//! The toolchain is not in that hash, so an upgraded compiler reuses what the
//! previous one built until `build/` is cleared. Adding it is not available:
//! the same hash is the generator's identity in every consumer's committed
//! `<primary>.kiln.json`.
//!
//! The driver is responsible for not calling `resolve` more than once
//! per unique module per pipeline run — this provider holds no
//! in-memory artifact state.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex};

use indexmap::IndexMap;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use wado_compiler::developer::DeveloperOptions;
use wado_compiler::kiln::inline::DEFAULT_INLINE_OUTPUT_DIR_PREFIX;
use wado_compiler::kiln::{GeneratorModule, InvocationIndex, InvocationPath, OptionsDescriptor};
use wado_compiler::loader::strip_kiln_scheme;
use wado_compiler::remote::{Integrity, is_remote};
use wado_compiler::{CompilerHost, CompilerOptions, Diagnostic, LogLevel, ModuleDir, PackageDir};
use wado_lsp::host::discovery::{
    Disk, Graph, absolute, nearest_manifest_dir, normalize_path, relative_path, slash_separated,
};
use wado_manifest::{
    DevDependencies, LOCK_FILENAME, LockedPackage, LockedSource, MANIFEST_FILENAME,
};

use crate::build_dep::{GENERATOR_WORLD_FQ, ResolvedBuildDep, pull_generator};
use crate::compile::{KilnRun, acquired_index, run_nested_pipeline};
use crate::compiler_host::FilesystemCompilerHost;
use crate::fingerprint::compiler_digest;
use crate::git::materialize_pinned;
use crate::kiln_wit::options_descriptor_from_component;
use crate::knobs::cores;
use crate::manifest::manifest_in;
use crate::remote::locked_pin;
use crate::run_cache::{IndexedBuild, RunCache};
use wado_host::atomic_write::write_atomic;
use wado_host::fingerprint::{Input, hex32};
use wado_host::kiln::driver::{
    GeneratorProvider, PipelineError, ProviderError, ResolvedGenerator, generator_compile_options,
    generator_cycle,
};
use wado_host::sync::{joined, lock};

/// Compiled generator components, each named by the hash of its sources.
/// Gitignored. A registry (`Spec`) generator is prebuilt and caches in the
/// shared `~/wado/` tree (see [`crate::cache`]) instead.
pub const CACHE_DIR: &str = "build/kiln/generators";

/// See [`GeneratorIndex`]. Gitignored.
pub const INDEX_FILE: &str = "build/kiln/generators.json";

/// One in-flight build per generator, by its entry module. A process global
/// because `wado test` builds a provider per fixture, so the lock must outlive
/// any one of them; async because it is held across the build.
///
/// Not a file lock: the component is content-addressed, so racing processes
/// write identical bytes and only duplicate work.
static BUILDS: LazyLock<Mutex<IndexMap<PathBuf, Arc<tokio::sync::Mutex<()>>>>> =
    LazyLock::new(|| Mutex::new(IndexMap::new()));

/// Serializes read-modify-write of a project index; held only across the JSON
/// round-trip. Process-local, so racing processes can still drop an entry —
/// costing a rebuild, not correctness.
static INDEX_WRITES: Mutex<()> = Mutex::new(());

/// The build lock for the generator at `entry`. The map guard is released
/// before the caller ever awaits, so registering a new generator never blocks a
/// build.
fn build_lock(entry: &Path) -> Arc<tokio::sync::Mutex<()>> {
    Arc::clone(lock(&BUILDS).entry(entry.to_path_buf()).or_default())
}

#[derive(Debug, Clone)]
pub struct CliGeneratorProvider {
    manifest_root: PathBuf,
    compile_count: Arc<AtomicUsize>,
    /// When present, resolution is pinned for the whole CLI run: the first
    /// answer for a module is the one every later invocation gets, so an edit
    /// mid-run cannot split the run between two generators. Absent keeps
    /// per-call resolution.
    run: Option<Arc<RunCache>>,
    /// When true, skip reads from the on-disk generator cache. Writes
    /// still happen so the next non-bypass run sees a warm tree.
    no_cache: bool,
    /// The pins a [`GeneratorModule::Spec`] names, by lock id. Empty for
    /// callers that only use local generators.
    generators: indexmap::IndexMap<String, LockedPackage>,
    /// The generators being compiled, outermost first, shared with the
    /// providers their own invocations run through. A generator whose source
    /// reaches itself has no order to run in, so finding it here is the cycle.
    active: Arc<Mutex<Vec<String>>>,
    /// The context a nested pipeline runs in, so a generator's own invocations
    /// see the project and the write mode the entry's did. Absent for a
    /// provider built outside a pipeline, whose generators nest no further.
    kiln_run: Option<KilnRun>,
    /// How loud the run is. Compiling a generator and running its own
    /// invocations are part of the build the user asked to see.
    log_level: LogLevel,
    /// What each generator's compile is given. A component built under any is
    /// neither stored nor taken for one built without.
    developer: DeveloperOptions,
}

impl CliGeneratorProvider {
    #[must_use]
    pub fn new(manifest_root: PathBuf) -> Self {
        Self {
            manifest_root,
            compile_count: Arc::new(AtomicUsize::new(0)),
            run: None,
            no_cache: false,
            generators: indexmap::IndexMap::new(),
            active: Arc::new(Mutex::new(Vec::new())),
            kiln_run: None,
            log_level: LogLevel::Warn,
            developer: DeveloperOptions::default(),
        }
    }

    #[must_use]
    pub fn with_developer_options(mut self, developer: DeveloperOptions) -> Self {
        self.developer = developer;
        self
    }

    /// Report a generator's compile and its own invocations at the run's level.
    #[must_use]
    pub fn with_log_level(mut self, log_level: LogLevel) -> Self {
        self.log_level = log_level;
        self
    }

    /// Continue an outer generator's chain, so a cycle through this provider is
    /// seen as one.
    #[must_use]
    pub fn with_active(mut self, active: Arc<Mutex<Vec<String>>>) -> Self {
        self.active = active;
        self
    }

    /// Run a generator's own invocations in the context the entry's ran in.
    #[must_use]
    pub(crate) fn with_run(mut self, run: KilnRun) -> Self {
        self.kiln_run = Some(run);
        self
    }

    /// Pin this run's generator resolutions in `cache`, and record the
    /// generator sources read into its watch.
    #[must_use]
    pub fn with_run_cache(mut self, cache: Arc<RunCache>) -> Self {
        self.run = Some(cache);
        self
    }

    #[must_use]
    pub fn with_no_cache(mut self, no_cache: bool) -> Self {
        self.no_cache = no_cache;
        self
    }

    /// Whether a generator compiled earlier may stand in for compiling it.
    fn reuses_compiles(&self) -> bool {
        !self.no_cache && !self.developer.needs_compile()
    }

    /// Attach the pins, by lock id, a [`GeneratorModule::Spec`] names.
    #[must_use]
    pub fn with_generators(
        mut self,
        generators: indexmap::IndexMap<String, LockedPackage>,
    ) -> Self {
        self.generators = generators;
        self
    }

    /// Number of times the inner wado-compiler pipeline has actually
    /// run (cache hits do not contribute). Shared across `Clone`s of
    /// the provider so test code with multiple handles still observes
    /// a single total.
    #[must_use]
    pub fn compile_count(&self) -> usize {
        self.compile_count.load(Ordering::SeqCst)
    }

    /// The generator's absolute path, folded as text.
    ///
    /// The compiler embeds this string in the component it produces, while the
    /// cache names that component after its *sources* — so it has to be one
    /// spelling per file, or the same generator compiles to different
    /// bytes depending on which project addressed it or which directory the
    /// command ran from, and both land under a single name.
    fn resolve_path(&self, rel: &str) -> PathBuf {
        absolute(&self.manifest_root.join(Path::new(rel)))
    }

    /// Record a generator source in the run's watch, so an edit to it in flight
    /// is reported even though the run keeps the build it pinned.
    fn observe(&self, abs: &Path, bytes: &[u8]) {
        if let Some(run) = &self.run {
            run.observe(abs, None, bytes);
        }
    }

    /// Walk the recorded closure for its side effects on the run: the index is
    /// the only place that closure is enumerated, and a freshly compiled
    /// generator has just written it.
    fn observe_closure(&self, module_path: &str, host: &FilesystemCompilerHost) {
        if self.run.is_some()
            && let Some(recorded) = self.recorded(module_path)
        {
            let _ = self.validated(recorded, host);
        }
    }

    /// What this project's index records of the generator at `module_path`.
    fn recorded(&self, module_path: &str) -> Option<IndexedGenerator> {
        GeneratorIndex::load(&self.index_path())?
            .generators
            .swap_remove(module_path)
    }

    fn index_path(&self) -> PathBuf {
        self.manifest_root.join(INDEX_FILE)
    }

    /// Where the component built from `source_hash` is cached.
    fn component_path(&self, source_hash: &str) -> PathBuf {
        self.manifest_root
            .join(CACHE_DIR)
            .join(format!("{source_hash}.wasm"))
    }

    /// `recorded`, the identity of a generator compiled through `host`, while
    /// the sources it records still hash the same in this build and its
    /// imports bind as they did. `None` otherwise — the caller rebuilds and
    /// rewrites.
    ///
    /// The hash is recomputed from the validated entries rather than read back,
    /// so a hand-edited index cannot pin an identity its own source list
    /// contradicts.
    fn validated(
        &self,
        recorded: IndexedGenerator,
        host: &FilesystemCompilerHost,
    ) -> Option<IndexedGenerator> {
        if recorded.compiler != compiler_id() || !recorded.inputs.iter().all(Input::unchanged) {
            return None;
        }
        let base = host.base_path();
        let generated = GeneratedTree::of(&self.manifest_root, host);
        if bindings_of(host, recorded.bindings.packages.clone()) != recorded.bindings {
            return None;
        }
        let mut validated: Vec<(String, [u8; 32])> = Vec::with_capacity(recorded.sources.len());
        for entry in &recorded.sources {
            let actual = if is_remote(&entry.path) {
                locked_digest(host, &entry.path)?
            } else {
                let abs = generated.located(base.join(&entry.path));
                let bytes = std::fs::read(&abs).ok()?;
                self.observe(&abs, &bytes);
                sha256_of(&bytes)
            };
            if actual != hex32_to_array(&entry.hash)? {
                return None;
            }
            validated.push((entry.path.clone(), actual));
        }
        if combined_sources_hash(&validated, &recorded.bindings.resolutions) != recorded.source_hash
        {
            return None;
        }
        // Whatever reuses the generator depends on what building it read.
        if let Some(run) = &self.run {
            run.replay(Some(&recorded.inputs));
        }
        Some(recorded)
    }

    /// Record `identity` for `module_path`, merging with the project's other
    /// generators. Best-effort: a refusal costs the next run a rebuild.
    fn write_index(&self, module_path: &str, identity: &IndexedGenerator) {
        let path = self.index_path();
        let _writing = lock(&INDEX_WRITES);
        let mut index = GeneratorIndex::load(&path).unwrap_or_default();
        index.version = INDEX_VERSION;
        let superseded = index
            .generators
            .insert(module_path.to_string(), identity.clone())
            .map(|previous| previous.source_hash);
        index.generators.sort_keys();
        if let Ok(mut bytes) = serde_json::to_vec_pretty(&index) {
            bytes.push(b'\n');
            let _ = write_atomic(&path, &bytes);
        }
        // Content-addressed names are never reused, so nothing else would ever
        // reclaim this. Two modules with identical sources share a component,
        // hence the reference check.
        if let Some(orphan) = superseded.filter(|hash| {
            hash != &identity.source_hash
                && !index.generators.values().any(|g| &g.source_hash == hash)
        }) {
            let _ = std::fs::remove_file(self.component_path(&orphan));
        }
    }

    fn read_local_source(
        &self,
        path: &wado_compiler::kiln::InvocationPath,
    ) -> Result<(PathBuf, Vec<u8>, String), ProviderError> {
        let abs = self.resolve_path(path.as_str());
        if !abs.exists() {
            return Err(ProviderError::Internal {
                message: format!(
                    "kiln: generator path `{}` does not exist (relative to manifest root {})",
                    path.as_str(),
                    self.manifest_root.display(),
                ),
            });
        }
        // A directory module is resolved to its package's
        // `[world]."core:kiln/generator"` entry up front by
        // `compile::rewrite_local_dir_modules`, so a directory reaching the
        // provider is a package that declared no such entry. Report that
        // instead of letting `std::fs::read` surface a bare "Is a directory".
        if abs.is_dir() {
            return Err(ProviderError::Internal {
                message: format!(
                    "kiln: generator module `{}` is a directory but is not a generator package: \
                     its `wado.toml` is missing or declares no [world].\"core:kiln/generator\" \
                     entry. Point `module` at a generator package directory or a `.wado` file",
                    path.as_str(),
                ),
            });
        }
        let source = std::fs::read(&abs).map_err(|e| ProviderError::Internal {
            message: format!(
                "kiln: failed to read generator source at `{}`: {e}",
                abs.display()
            ),
        })?;
        let source_str = match std::str::from_utf8(&source) {
            Ok(s) => s.to_string(),
            Err(_) => {
                return Err(ProviderError::Internal {
                    message: format!(
                        "kiln: generator source at `{}` is not valid UTF-8",
                        abs.display()
                    ),
                });
            }
        };
        Ok((abs, source, source_str))
    }

    /// The invocations the generator at `abs` declares in its own source, run
    /// through `host`, the one it compiles through. Anchored at the
    /// generator's own package, whose manifest names them.
    async fn nested_invocations(
        &self,
        abs: &Path,
        entry_name: &str,
        host: &FilesystemCompilerHost,
    ) -> Result<wado_compiler::kiln::InvocationIndex, ProviderError> {
        let entry = abs.to_path_buf();
        let host = host.rebased(host.base_path().to_path_buf());
        let entry_identity = entry_name.to_string();
        // A provider with no run context was not built by a pipeline, so the
        // generator it resolves has no outer invocation to nest under.
        let Some(mut run) = self.kiln_run.clone() else {
            return Ok(wado_compiler::kiln::InvocationIndex::default());
        };
        run.active = self.active.clone();
        // A generator's own generators are pinned in the graph it is.
        let (_, lock) = host
            .acquisition()
            .expect("a pipeline's generator host acquires");
        run.lock = lock;
        let failed = |e: PipelineError| ProviderError::Internal {
            message: format!(
                "kiln: generator `{}` declares an invocation that failed: {e}",
                abs.display()
            ),
        };
        // On a blocking thread with its own runtime, as the compile below is
        // and for the same reason: the pipeline holds a `Logger` whose future
        // is `!Send`, and the driver's runtime is multi-threaded.
        let started = joined(
            tokio::task::spawn_blocking(move || {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|e| ProviderError::Internal {
                        message: format!(
                            "kiln: failed to start inner runtime for a nested generator: {e}"
                        ),
                    })?;
                Ok(rt.block_on(run_nested_pipeline(&entry, &entry_identity, &host, &run)))
            })
            .await,
        );
        started?.map_err(failed)
    }

    /// Compile the generator, publish the component under its identity, and
    /// record that identity in the project index.
    async fn compile_local(
        &self,
        path_str: String,
        abs: PathBuf,
        source_str: String,
        invocations: wado_compiler::kiln::InvocationIndex,
        host: &FilesystemCompilerHost,
    ) -> Result<ResolvedGenerator, ProviderError> {
        self.compile_count.fetch_add(1, Ordering::SeqCst);

        let base_path = host.base_path().to_path_buf();
        let abs_str = abs.to_string_lossy().to_string();
        // The compiler embeds this, and the source closure records the entry
        // by its bare name — so anything else would let two copies of one
        // generator compile to different bytes under a single name. Imports
        // resolve against the host's base, not this string.
        let embedded_name = abs
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| abs_str.clone());
        let path_str_for_index = path_str.clone();
        let entry_name = embedded_name.clone();
        let entry_bytes = source_str.clone().into_bytes();
        let recording_base = base_path.clone();
        let loaded = Arc::new(Mutex::new(Vec::<(String, [u8; 32])>::new()));
        let loaded_for_task = loaded.clone();
        let log_level = self.log_level;
        let developer = self.developer.clone();
        let reads = self
            .run
            .as_ref()
            .map_or_else(|| RunCache::new().scoped(), |run| run.scoped());
        let inner = host
            .rebased(base_path.clone())
            .with_shared_run_cache(Arc::clone(&reads));
        let generated = GeneratedTree::of(&self.manifest_root, host);
        let build_tree = generated.build.clone();

        // `compile_with_options` captures a `Logger<H>` whose internal
        // `Cell<usize>` makes the returned future `!Send`. Run the whole
        // async compile on a blocking thread with its own current-thread
        // runtime so the multi-thread driver runtime only sees a `Send`-
        // able `spawn_blocking` future.
        type Compiled = (Vec<u8>, Option<OptionsDescriptor>, Bindings);
        let compiled: Result<Compiled, ProviderError> = joined(
            tokio::task::spawn_blocking(move || {
                let host = SilentHost {
                    inner,
                    generated,
                    loaded: loaded_for_task,
                    packages: Arc::default(),
                };
                let options = CompilerOptions {
                    log_level: Some(log_level),
                    developer,
                    // Every file that uses the generator waits on this
                    // compile, so it takes the whole machine rather than the
                    // one-thread share `wado test` gives each file. The output
                    // does not depend on the thread count, so the cache holds.
                    parallelism: cores(),
                    ..generator_compile_options(invocations)
                };
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|e| ProviderError::Internal {
                        message: format!(
                            "kiln: failed to start inner runtime for generator compile: {e}"
                        ),
                    })?;
                let result = rt.block_on(async {
                    wado_compiler::compile_with_options(
                        &source_str,
                        &host,
                        Some(&embedded_name),
                        options,
                    )
                    .await
                });
                match result {
                    Ok(r) => Ok((
                        r.wasm,
                        r.kiln_options_descriptor,
                        bindings_of(&host.inner, std::mem::take(&mut *lock(&host.packages))),
                    )),
                    Err(_) => Err(ProviderError::Internal {
                        message: format!(
                            "kiln: failed to compile generator `{path_str}` to component"
                        ),
                    }),
                }
            })
            .await,
        );

        let (wasm, descriptor, bindings) = compiled?;
        let inputs = reads.reads();
        if let Some(run) = &self.run {
            run.replay(inputs.as_deref());
        }

        // Drain the recorded sources, dedup paths (the compiler can request
        // the same module more than once).
        let mut recorded = std::mem::take(&mut *lock(&loaded));
        // The entry never goes through `load_source`, so the recording host
        // never sees it; without seeding it, editing it would not move the
        // hash.
        recorded.push((entry_name.clone(), sha256_of(&entry_bytes)));
        let sources = dedup_sort_sources(make_relative_sources(&recording_base, recorded));
        let source_hash = combined_sources_hash(&sources, &bindings.resolutions);
        if self.developer.changes_code() {
            // Another generator than the sources alone build, so what it writes
            // is recorded as another's, and a run without the options writes it
            // again.
            let skipped = &self.developer.skip_optimizer_passes;
            let identity = format!("{source_hash} {skipped:?}");
            return Ok(ResolvedGenerator {
                wasm,
                descriptor,
                source_hash: hex32(&sha256_of(identity.as_bytes())),
            });
        }
        let generator = ResolvedGenerator {
            wasm,
            descriptor,
            source_hash,
        };

        // Nothing vouches for a compile whose reads are untracked, so the next
        // run rebuilds it.
        let Some(mut inputs) = inputs else {
            return Ok(generator);
        };
        // Each remote source is held to its own entry of the lock, so another
        // entry moving leaves the generator be. Each generated module is held
        // as a source, which says where another build has it.
        inputs.retain(|input| {
            !input.is_file_named(LOCK_FILENAME) && !input.is_file_under(&build_tree)
        });
        // Best-effort: the caller holds the fresh bytes, so a refusal costs
        // the next run a rebuild.
        let _ = write_atomic(
            &self.component_path(&generator.source_hash),
            &generator.wasm,
        );
        self.write_index(
            &path_str_for_index,
            &IndexedGenerator {
                source_hash: generator.source_hash.clone(),
                descriptor: generator.descriptor.clone(),
                sources: sources
                    .iter()
                    .map(|(path, hash)| SourceEntry {
                        path: path.clone(),
                        hash: hex32(hash),
                    })
                    .collect(),
                inputs,
                bindings,
                compiler: compiler_id().to_string(),
            },
        );

        Ok(generator)
    }
}

/// One generator's place in the chain being compiled, held for as long as its
/// compile runs.
struct ActiveGenerator {
    chain: Arc<Mutex<Vec<String>>>,
}

impl ActiveGenerator {
    /// Join the chain, or report the cycle `path` closes by naming every
    /// generator in it.
    fn enter(chain: &Arc<Mutex<Vec<String>>>, path: &Path) -> Result<Self, ProviderError> {
        let entry = normalize_path(path).to_string_lossy().to_string();
        let mut held = lock(chain);
        if let Some(cycle) = generator_cycle(&held, &entry) {
            return Err(cycle);
        }
        held.push(entry);
        drop(held);
        Ok(Self {
            chain: chain.clone(),
        })
    }
}

impl Drop for ActiveGenerator {
    fn drop(&mut self) {
        lock(&self.chain).pop();
    }
}

/// Re-anchor the recorded paths at `base`, walking up with `..` for anything
/// outside it.
///
/// Each has to resolve back to the file it names, since it is re-hashed on
/// every read, and it feeds the identity hash, so it must carry nothing
/// machine-specific. One that cannot be expressed relative to `base` is kept
/// verbatim: its hash still pins content, so it simply misses elsewhere. A URL
/// is kept as written.
fn make_relative_sources(base: &Path, raw: Vec<(String, [u8; 32])>) -> Vec<(String, [u8; 32])> {
    raw.into_iter()
        .map(|(path, hash)| (relative_to(base, path), hash))
        .collect()
}

/// `path` relative to `base`, as [`make_relative_sources`] writes a recorded
/// one.
fn relative_to(base: &Path, path: String) -> String {
    if is_remote(&path) {
        return path;
    }
    // `join` replaces on an absolute path, so this lands both kinds on the
    // same footing.
    relative_path(base, &base.join(&path))
}

/// The digest the lock `host` reads URLs through pins all of `url` to. A
/// remote read the lock pinned is recorded by its URL, so only that entry, not
/// the whole lock, decides whether a generator built on it is current.
fn locked_digest(host: &FilesystemCompilerHost, url: &str) -> Option<[u8; 32]> {
    let pin = locked_pin(&host.remote_lock_dir().ok()??, url, None).ok()??;
    hex32_to_array(&pin.hex())
}

/// Where the modules a generator's own clauses make lie, and where the
/// generator says they do. They are written into the tree of the build that
/// compiles the generator, but recorded and compiled under the names they would
/// have in the generator's own, so every build's compile of it is one.
struct GeneratedTree {
    build: PathBuf,
    /// The generator's package, or its directory where no package holds it.
    package: PathBuf,
}

impl GeneratedTree {
    /// The tree of the generator compiled through `host` by the build at
    /// `manifest_root`.
    fn of(manifest_root: &Path, host: &FilesystemCompilerHost) -> Self {
        let base = absolute(host.base_path());
        Self {
            build: absolute(&manifest_root.join(DEFAULT_INLINE_OUTPUT_DIR_PREFIX)),
            package: nearest_manifest_dir(&base, &*host.run_cache()).unwrap_or(base),
        }
    }

    /// What the module read from `path` is named as, where Kiln made it.
    fn named(&self, path: &str) -> Option<PathBuf> {
        let inside = Path::new(path).strip_prefix(&self.build).ok()?;
        Some(self.own().join(inside))
    }

    /// Where the file named `path` is read.
    fn located(&self, path: PathBuf) -> PathBuf {
        match normalize_path(&path).strip_prefix(self.own()) {
            Ok(inside) => self.build.join(inside),
            Err(_) => path,
        }
    }

    /// Whether every module `invocations` made lies in the build's tree. One a
    /// clause's `output_dir` puts elsewhere has no name that another build
    /// could find its own by, so the generator is the build's alone.
    fn holds(&self, invocations: &InvocationIndex) -> bool {
        invocations
            .entries()
            .map(|(_, _, uri)| strip_kiln_scheme(uri).expect("a pipeline redirects to its output"))
            .all(|module| self.named(&module).is_some())
    }

    fn own(&self) -> PathBuf {
        self.package.join(DEFAULT_INLINE_OUTPUT_DIR_PREFIX)
    }

    /// Where the module [`Self::named`] `file` lies, for `host` to answer: in
    /// the package `host` compiles.
    fn module_dir(&self, file: &Path, host: &FilesystemCompilerHost) -> ModuleDir {
        let dir = file.parent().expect("a module is a file");
        let inside = dir.strip_prefix(&self.package).expect("named from there");
        let manifest = self.package.join(MANIFEST_FILENAME).display().to_string();
        ModuleDir {
            package: host
                .module_dir(&manifest)
                .package
                .map(|package| PackageDir {
                    dir: slash_separated(inside),
                    ..package
                }),
            path: relative_path(&absolute(host.base_path()), dir),
        }
    }
}

/// Generator-component ABI generation. A compiled component embeds the
/// `core:kiln` world types and links against its imports, so a cached one
/// outlives a world change that would make it fail at link time. Bump this
/// on any `core:kiln/generator.wit` / `emit_kiln_world_types` change, even
/// when no generator source moved.
const KILN_GENERATOR_ABI_TAG: &[u8] = b"kiln-generator-v4\n";

/// `CompilerHost` wrapper used by `compile_local` for two reasons:
///
/// 1. Swallow generator-compile diagnostics (info/debug) so the
///    consuming project's stderr isn't flooded with nested compile
///    output; the provider surfaces a single `ProviderError` instead.
/// 2. Record every `load_source` call into `loaded` (path + content
///    hash) so the transitive *load closure* — `.wado` modules **and**
///    raw assets pulled via `#include_bytes` — is persisted into the
///    index, letting an edit to either kind invalidate the cache. A remote
///    module the lock pins is recorded too, by its URL. The
///    recording is best-effort: duplicate paths from the compiler are
///    collapsed by the dedup step in `compile_local`.
///
/// It also names the modules Kiln made for the generator as
/// [`GeneratedTree`] says.
struct SilentHost {
    inner: FilesystemCompilerHost,
    generated: GeneratedTree,
    loaded: Arc<Mutex<Vec<(String, [u8; 32])>>>,
    /// The root of each package the compile asked the index of.
    packages: Arc<Mutex<Vec<String>>>,
}

impl CompilerHost for SilentHost {
    fn load_source(
        &self,
        path: &str,
    ) -> impl std::future::Future<Output = Result<Vec<u8>, wado_compiler::SourceError>> + Send {
        let recorded = self
            .generated
            .named(path)
            .map_or_else(|| path.to_string(), |named| named.display().to_string());
        let loaded = self.loaded.clone();
        let inner_fut = self.inner.load_source(path);
        async move {
            let bytes = inner_fut.await?;
            let hash = sha256_of(&bytes);
            lock(&loaded).push((recorded, hash));
            Ok(bytes)
        }
    }

    fn emit_diagnostic(&self, diagnostic: Diagnostic) {
        // Only surface actual errors; silence info/debug logs so the
        // consuming project's stderr isn't flooded with nested compile
        // output.
        if matches!(
            diagnostic.severity,
            wado_compiler::Severity::Error | wado_compiler::Severity::Warning
        ) {
            let mut stderr = io::stderr().lock();
            let _ = writeln!(stderr, "  [kiln generator compile] {diagnostic}");
        }
    }

    // Everything this host does not decorate must reach the inner one: the
    // trait defaults would hand the generator an empty `[dependencies]` index
    // and no environment.
    fn dependency_index(&self) -> wado_compiler::DependencyIndex {
        self.inner.dependency_index()
    }

    fn serves_core(&self) -> bool {
        self.inner.serves_core()
    }

    fn module_dir(&self, path: &str) -> ModuleDir {
        match self.generated.named(path) {
            Some(named) => self.generated.module_dir(&named, &self.inner),
            None => self.inner.module_dir(path),
        }
    }

    fn package_index(&self, root: &str) -> wado_compiler::DependencyIndex {
        lock(&self.packages).push(root.to_string());
        self.inner.package_index(root)
    }

    fn unpackaged_index(&self) -> wado_compiler::DependencyIndex {
        self.inner.unpackaged_index()
    }

    fn load_remote(
        &self,
        url: &str,
        extent: Option<u64>,
        integrity: Option<Integrity>,
    ) -> impl std::future::Future<Output = Result<Vec<u8>, wado_compiler::SourceError>> + Send {
        let url_owned = url.to_string();
        let loaded = self.loaded.clone();
        let inner_fut = self.inner.load_remote(url, extent, integrity);
        async move {
            let bytes = inner_fut.await?;
            // A pin the `use` writes is in a recorded source already.
            if integrity.is_none() {
                lock(&loaded).push((url_owned, sha256_of(&bytes)));
            }
            Ok(bytes)
        }
    }

    fn env_var(&self, name: &str) -> Option<String> {
        self.inner.env_var(name)
    }

    fn stdlib_module_read(&self, import_path: &str) {
        self.inner.stdlib_module_read(import_path);
    }
}

/// Build a [`ResolvedGenerator`] from a prebuilt generator component: recover
/// the options descriptor from its WIT.
fn resolved_generator_from_wasm(wasm: Vec<u8>) -> Result<ResolvedGenerator, String> {
    let descriptor = options_descriptor_from_component(&wasm)?;
    Ok(ResolvedGenerator::new(wasm, descriptor))
}

/// What `host` binds a generator's imports to: its own index, and that of each
/// package of `packages`, by root. A lock pins what a package reaches, and the
/// index says where, so a pin that moves changes this where no source does.
fn bindings_of(host: &FilesystemCompilerHost, mut packages: Vec<String>) -> Bindings {
    packages.sort();
    packages.dedup();
    let base = host.base_path();
    let own = host.dependency_index();
    let mut text = format!("{own:?}");
    let mut resolutions = resolutions_in(base, "", &own);
    for root in &packages {
        let index = host.package_index(root);
        text.push_str(&format!("\n{root}: {index:?}"));
        let package = relative_to(base, root.clone());
        resolutions.extend(resolutions_in(base, &package, &index));
    }
    Bindings {
        packages,
        digest: hex32(&sha256_of(text.as_bytes())),
        resolutions,
    }
}

/// Each name `index`, the index of the package at `package`, resolves, and
/// the file it names, both relative to `base` as a recorded source is; then
/// each name a package it reaches resolves, under that package's entry.
fn resolutions_in(
    base: &Path,
    package: &str,
    index: &wado_compiler::DependencyIndex,
) -> Vec<(String, String)> {
    let mut resolutions: Vec<_> = index
        .resolved
        .iter()
        .chain(&index.components)
        .map(|(name, path)| (format!("{package}:{name}"), relative_to(base, path.clone())))
        .collect();
    for (entry, reached) in &index.packages {
        let entry = relative_to(base, entry.clone());
        resolutions.extend(resolutions_in(base, &entry, reached));
    }
    resolutions
}

fn sha256_of(bytes: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

/// What a project knows about the generators it has built, so it can find
/// their components again without recompiling to learn their hashes.
///
/// A lookup aid, nothing more: gitignored, and deleting it costs a rebuild. It
/// makes no claim about the *generated outputs* — that is
/// `<primary>.kiln.json`'s job, per invocation.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct GeneratorIndex {
    /// Schema version. A mismatch is a cache miss, so a bump needs no
    /// migration: the next build rewrites the file.
    version: u32,
    /// Keyed by the generator's manifest-root-relative module path.
    generators: IndexMap<String, IndexedGenerator>,
}

impl GeneratorIndex {
    /// `None` when the file is absent, unreadable, malformed, or a version this
    /// build does not speak — all of which mean "rebuild and rewrite".
    fn load(path: &Path) -> Option<Self> {
        let index: Self = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
        (index.version == INDEX_VERSION).then_some(index)
    }
}

/// One generator's last known build.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct IndexedGenerator {
    /// Hash of `sources` and of `bindings.resolutions`; names the component,
    /// and is the identity the driver records in
    /// `Metadata::generator_source_hash`.
    source_hash: String,
    /// `null` for a generator with no `export struct Options`.
    descriptor: Option<OptionsDescriptor>,
    /// Every file the compile loaded — `.wado` modules and assets routed
    /// through `CompilerHost::load_source`; stdlib bypasses the host and never
    /// appears. Re-hashed on read, so an edit to a transitive import
    /// invalidates the entry. A remote module the lock pins is listed by its
    /// URL and held to the lock's entry for it.
    sources: Vec<SourceEntry>,
    /// Everything the compile read, held to it as a cached test pass is: the
    /// package files that bound its imports, the environment variables it
    /// read, and the files it looked for and did not find.
    inputs: Vec<Input>,
    /// What the compile bound its imports to, which the lock moves while every
    /// source stays as it was.
    bindings: Bindings,
    /// The `compiler_id` of the `wado` that built the component. Another
    /// compiler builds other bytes from the same sources, and a fix to a
    /// miscompile would otherwise never reach the generator.
    compiler: String,
}

/// This run's compiler, read once, when the run first resolves a generator.
static COMPILER_ID: LazyLock<String> = LazyLock::new(|| hex32(&compiler_digest()));

fn compiler_id() -> &'static str {
    &COMPILER_ID
}

/// [`bindings_of`]'s answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Bindings {
    /// The root of each package whose index the compile asked for.
    packages: Vec<String>,
    /// The hash of every index the compile read.
    digest: String,
    /// What each name those indexes resolve binds to, spelled as `sources`
    /// are. Sources alone do not say which file an import compiled against.
    resolutions: Vec<(String, String)>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SourceEntry {
    path: String,
    /// Hex-encoded SHA-256 of the file's bytes at compile time.
    hash: String,
}

/// Moves with the `combined_sources_hash` magic, so a downgrade is a miss
/// rather than a silent mix of hash generations.
const INDEX_VERSION: u32 = 6;

fn dedup_sort_sources(mut sources: Vec<(String, [u8; 32])>) -> Vec<(String, [u8; 32])> {
    sources.sort_by(|a, b| a.0.cmp(&b.0));
    sources.dedup_by(|a, b| a.0 == b.0);
    sources
}

/// The identity of a generator compiled from `sources`, its imports bound as
/// `resolutions` says.
fn combined_sources_hash(
    sources: &[(String, [u8; 32])],
    resolutions: &[(String, String)],
) -> String {
    let mut hasher = Sha256::new();
    // v6: every source hashes as its bytes, and the ABI generation folds in
    // here because this is a generator's only identity. The magic tracks
    // `INDEX_VERSION`.
    hasher.update(b"kiln-generator-sources-v6\n");
    hasher.update(KILN_GENERATOR_ABI_TAG);
    for (path, hash) in sources {
        hasher.update(path.as_bytes());
        hasher.update(b"\n");
        hasher.update(hash);
        hasher.update(b"\n");
    }
    for (name, path) in resolutions {
        hasher.update(name.as_bytes());
        hasher.update(b"\0");
        hasher.update(path.as_bytes());
        hasher.update(b"\n");
    }
    hex32(&hasher.finalize().into())
}

fn hex32_to_array(hex: &str) -> Option<[u8; 32]> {
    if hex.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

impl CliGeneratorProvider {
    /// Run the generator a `module: "ns:name"` / `module: "lib:nick"` clause
    /// was pinned to before the pipeline ran. A git one compiles at the commit
    /// the build pins. A registry one is pulled as its `core-kiln-generator`
    /// component, by its digest into the generator cache, which `wado fetch`
    /// pre-populates, and its options descriptor recovered from the component
    /// WIT.
    async fn resolve_spec(
        &self,
        spec: &wado_compiler::kiln::GeneratorSpec,
    ) -> Result<ResolvedGenerator, ProviderError> {
        let id = spec
            .pin
            .as_ref()
            .expect("prepare_kiln pins every clause's generator");
        let pin = &self.generators[id];
        match &pin.source {
            LockedSource::Git(_) => self.resolve_git(pin).await,
            LockedSource::Registry { .. } => {
                self.resolve_registry(ResolvedBuildDep::pinned(pin)).await
            }
        }
    }

    /// Pull the registry generator `dep` names by the digest it pins, else by
    /// the one its tag names now, which the build takes for the lock to
    /// record, and read it.
    async fn resolve_registry(
        &self,
        dep: ResolvedBuildDep,
    ) -> Result<ResolvedGenerator, ProviderError> {
        // Identity is the *resolved* coordinate + version: the shared-cache path
        // keys on both, so a version bump misses and a coordinate and a `lib:`
        // nickname for the same package share one entry (WEP "generator identity").
        let internal = |message| ProviderError::Internal {
            message: format!("kiln: {message}"),
        };
        let pin = dep.pin().await.map_err(internal)?;
        if let Some(kiln) = &self.kiln_run {
            kiln.lock
                .in_graph(Graph::Build)
                .take(vec![pin.clone()])
                .map_err(internal)?;
        }
        let path = pull_generator(&pin).await.map_err(internal)?;
        let wasm = std::fs::read(&path)
            .map_err(|e| internal(format!("reading {}: {e}", path.display())))?;
        resolved_generator_from_wasm(wasm).map_err(|e| ProviderError::Internal {
            message: format!(
                "kiln: reading options of generator `{}@{}`: {e}",
                dep.coordinate, dep.version
            ),
        })
    }

    /// Compile the git generator `pin` pins from its commit, with what it
    /// depends on pinned by the build's generator pins, whatever lock its
    /// repository holds.
    async fn resolve_git(&self, pin: &LockedPackage) -> Result<ResolvedGenerator, ProviderError> {
        let internal = |message: String| ProviderError::Internal {
            message: format!("kiln: generator {}: {message}", pin.id),
        };
        let package_dir = materialize_pinned(pin)
            .await
            .map_err(|e| internal(e.to_string()))?;
        let manifest = manifest_in(&package_dir, &Disk)
            .map_err(|e| internal(e.to_string()))?
            .ok_or_else(|| internal("its commit holds no wado.toml".to_string()))?;
        let entry = manifest
            .world_entry(GENERATOR_WORLD_FQ)
            .ok_or_else(|| internal(format!("it declares no `{GENERATOR_WORLD_FQ}` world")))?;
        let entry = normalize_path(&package_dir.join(entry));
        let path = InvocationPath::normalize(&relative_path(&self.manifest_root, &entry));
        self.resolve_local(&path, Graph::Build).await
    }

    /// The host the generator at `abs` compiles through. Within a pipeline, it
    /// acquires per the run's tier what the generator's package and the
    /// packages and inline sources its source reaches depend on, pinned in
    /// `graph` of the build's lock: the programs' graph for a generator in a
    /// package the lock's scope reaches by path, the build graph for one it
    /// runs from a pinned commit.
    async fn generator_host(
        &self,
        abs: &Path,
        graph: Graph,
    ) -> Result<FilesystemCompilerHost, ProviderError> {
        let base = abs.parent().expect("a generator is a file").to_path_buf();
        let mut host = FilesystemCompilerHost::with_log_level(base.clone(), self.log_level)
            .with_developer_options(self.developer.clone());
        // The run's own cache, so the generated modules a nested pipeline
        // produces are marked as its output rather than read as a tree moving
        // under it, and so the AOT components the outer run holds are reused.
        if let Some(run) = &self.run {
            host = host.with_shared_run_cache(Arc::clone(run));
        }
        let Some(kiln) = &self.kiln_run else {
            return Ok(host);
        };
        let internal = |message: String| ProviderError::Internal {
            message: format!("kiln: generator {}: {message}", abs.display()),
        };
        let lock = kiln.lock.in_graph(graph);
        let files = host.run_cache();
        if let Some(root) = nearest_manifest_dir(&base, &*files)
            && let Some(manifest) =
                manifest_in(&root, &*files).map_err(|e| internal(e.to_string()))?
        {
            let index = acquired_index(
                &manifest,
                DevDependencies::Excluded,
                &root,
                &base,
                &lock,
                kiln.tier,
                &*files,
            )
            .await
            .map_err(internal)?;
            host = host.with_dependency_index(index);
        }
        Ok(host.acquiring(kiln.tier, lock))
    }

    /// Compile (or read from cache) a generator at a manifest-root-relative
    /// path. Used by `LocalPath` resolution (inline paths and rewritten path
    /// build-dependencies), and by a git generator's. `dependencies` is the
    /// index it compiles against, where its own package's lock does not pin it.
    async fn resolve_local(
        &self,
        path: &InvocationPath,
        graph: Graph,
    ) -> Result<ResolvedGenerator, ProviderError> {
        let (abs, _source, source_str) = self.read_local_source(path)?;
        let host = self.generator_host(&abs, graph).await?;
        let entry_name = abs
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| abs.to_string_lossy().into_owned());
        // A generator is an ordinary Wado package, so its own source may import
        // a module Kiln produces. Those run first: the generated module is an
        // input to this generator, so the identity below is only its identity
        // once the module is what the current sources produce.
        let _entered = ActiveGenerator::enter(&self.active, &abs)?;
        let invocations = self.nested_invocations(&abs, &entry_name, &host).await?;
        let shared = GeneratedTree::of(&self.manifest_root, &host).holds(&invocations);
        let reuses = self.reuses_compiles();
        if reuses && let Some(resolved) = self.try_read_cache(path.as_str(), &host) {
            if shared {
                self.record_build(&abs, path.as_str());
            }
            return Ok(resolved);
        }
        // Single-flight: a parallel `wado test` resolves this generator once
        // per fixture, and every cold-cache miss would build it. A run that
        // reuses none stays unlocked — serializing rebuilds that discard each
        // other's result only adds wall time.
        let entry_lock = reuses.then(|| build_lock(&abs));
        let _building = match entry_lock.as_ref() {
            Some(lock) => Some(lock.lock().await),
            None => None,
        };
        if reuses {
            let cached = self.try_read_cache(path.as_str(), &host).or_else(|| {
                shared
                    .then(|| self.try_read_other_build(&abs, path.as_str(), &host))
                    .flatten()
            });
            if let Some(resolved) = cached {
                return Ok(resolved);
            }
        }
        let generator = self
            .compile_local(
                path.as_str().to_string(),
                abs.clone(),
                source_str,
                invocations,
                &host,
            )
            .await?;
        self.observe_closure(path.as_str(), &host);
        if shared {
            self.record_build(&abs, path.as_str());
        }
        Ok(generator)
    }
}

impl GeneratorProvider for CliGeneratorProvider {
    async fn resolve(&self, module: &GeneratorModule) -> Result<ResolvedGenerator, ProviderError> {
        let Some(run) = &self.run else {
            return self.resolve_unpinned(module).await;
        };
        let key = self.run_key(module);
        if let Some(pinned) = run.generators().get(&key, run) {
            return Ok(pinned);
        }
        // Resolved through a view of its own, so the reads it took are kept
        // with the generator for every later compile that reuses it.
        let resolution = run.scoped();
        let resolved = self
            .clone()
            .with_run_cache(Arc::clone(&resolution))
            .resolve_unpinned(module)
            .await?;
        // Two fixtures can resolve one generator at once; whichever lands
        // first is the run's.
        Ok(run.generators().pin(key, resolved, &resolution, run))
    }
}

impl CliGeneratorProvider {
    async fn resolve_unpinned(
        &self,
        module: &GeneratorModule,
    ) -> Result<ResolvedGenerator, ProviderError> {
        match module {
            GeneratorModule::Spec(spec) => self.resolve_spec(spec).await,
            GeneratorModule::LocalPath(path) => {
                let graph = self
                    .kiln_run
                    .as_ref()
                    .map_or(Graph::Program, |run| run.lock.graph());
                self.resolve_local(path, graph).await
            }
        }
    }
}

impl CliGeneratorProvider {
    /// Run-cache key. A run can span projects, and every generator resolves
    /// through the consumer's lock, which acquires what it depends on and
    /// records its pin: two projects reaching one generator may pin it apart,
    /// so every key carries that lock. Every key carries the build's root too:
    /// a spec means what that root's manifest says, and a generator's own
    /// clauses are placed and named from it.
    fn run_key(&self, module: &GeneratorModule) -> String {
        let lock = self
            .kiln_run
            .as_ref()
            .map(|kiln| (kiln.lock.dir().map(Path::to_path_buf), kiln.lock.graph()));
        let generator = match module {
            GeneratorModule::Spec(spec) => format!("spec:{}", spec.identity()),
            GeneratorModule::LocalPath(path) => {
                format!("path:{}", self.resolve_path(path.as_str()).display())
            }
        };
        format!(
            "{lock:?}\u{1}{}\u{1}{generator}",
            self.manifest_root.display()
        )
    }
}

impl CliGeneratorProvider {
    /// `None` on a miss or staleness — the caller recompiles. The component is
    /// content-addressed, so once [`Self::validated`] vouches for the
    /// hash there is nothing further to validate.
    fn try_read_cache(
        &self,
        module_path: &str,
        host: &FilesystemCompilerHost,
    ) -> Option<ResolvedGenerator> {
        self.component_of(&self.validated(self.recorded(module_path)?, host)?)
    }

    /// The component this project's cache holds for `identity`.
    fn component_of(&self, identity: &IndexedGenerator) -> Option<ResolvedGenerator> {
        Some(ResolvedGenerator {
            wasm: std::fs::read(self.component_path(&identity.source_hash)).ok()?,
            descriptor: identity.descriptor.clone(),
            source_hash: identity.source_hash.clone(),
        })
    }

    /// Tell the run that this project's index holds the generator at `entry`.
    fn record_build(&self, entry: &Path, module_path: &str) {
        if let Some(run) = &self.run {
            run.generators().record_build(
                entry.to_path_buf(),
                IndexedBuild {
                    manifest_root: self.manifest_root.clone(),
                    module_path: module_path.to_string(),
                },
            );
        }
    }

    /// The generator at `entry` as another project of this run built it, where
    /// its sources and what its imports bind to are the same here as there,
    /// taken into this project's own cache.
    fn try_read_other_build(
        &self,
        entry: &Path,
        module_path: &str,
        host: &FilesystemCompilerHost,
    ) -> Option<ResolvedGenerator> {
        let run = self.run.as_ref()?;
        run.generators().builds_of(entry).into_iter().find_map(
            |IndexedBuild {
                 manifest_root,
                 module_path: built_as,
             }| {
                let other = Self {
                    manifest_root,
                    ..self.clone()
                };
                let identity = self.validated(other.recorded(&built_as)?, host)?;
                let generator = other.component_of(&identity)?;
                // Best-effort, as after a compile.
                let _ = write_atomic(&self.component_path(&identity.source_hash), &generator.wasm);
                self.write_index(module_path, &identity);
                Some(generator)
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kiln_provider::make_relative_sources;
    use wado_compiler::kiln::{GeneratorSpec, InvocationPath};
    use wado_host::sync::current_thread_runtime;

    const VERBOSE_GENERATOR: &str = "\
use { Request, Response, Error } from \"core:kiln\";\n\
\n\
export struct Options {\n\
    pub verbose: bool,\n\
}\n\
\n\
export fn generate(req: Request<Options>) -> Result<Response, Error> {\n\
    let _ = req.options.verbose;\n\
    return Result::Ok(Response { files: [] });\n\
}\n";

    /// A recorded path has to resolve back to the file it names, since it is
    /// re-hashed on every read. Entries like `.././atn.wado` resolve to
    /// nothing, so validation fails and every run rebuilds — a total cache miss
    /// that still looks like a hit.
    #[test]
    fn recorded_sources_round_trip_from_a_relative_base() {
        let cases = [
            // (base, recorded path as the host reports it, expected entry)
            ("./src", "./atn.wado", "./atn.wado"),
            ("./src", "atn.wado", "./atn.wado"),
            ("src", "./nested/atn.wado", "./nested/atn.wado"),
            ("/pkg/src", "/pkg/src/atn.wado", "./atn.wado"),
            ("/pkg/src", "/pkg/shared/atn.wado", "../shared/atn.wado"),
            ("/pkg/./src", "/pkg/src/./atn.wado", "./atn.wado"),
            // A `..` chain must survive: popping one would name another
            // directory outright.
            ("../../pkg/src", "../../pkg/src/atn.wado", "./atn.wado"),
            (
                "./../pkg/src",
                "./../pkg/shared/atn.wado",
                "../pkg/shared/atn.wado",
            ),
        ];
        for (base, recorded, expected) in cases {
            let base = Path::new(base);
            let out = make_relative_sources(base, vec![(recorded.to_string(), [0u8; 32])]);
            assert_eq!(
                out[0].0, expected,
                "base {base:?} + recorded {recorded:?} must record {expected:?}"
            );
            assert_eq!(
                normalize_path(&base.join(&out[0].0)),
                normalize_path(&base.join(recorded)),
                "the entry must resolve back to the recorded file"
            );
        }
    }

    /// What a package the generator reaches binds its own names to is part of
    /// the generator's identity, as what the generator binds is.
    #[test]
    fn a_reached_packages_bindings_are_resolutions() {
        let mut inner = wado_compiler::DependencyIndex::default();
        inner
            .resolved
            .insert("lib:chosen".to_string(), "a/lib.wado".to_string());
        let mut index = wado_compiler::DependencyIndex::default();
        index.packages.insert("p/lib.wado".to_string(), inner);
        assert_eq!(
            resolutions_in(Path::new("/pkg"), "", &index),
            [(
                "./p/lib.wado:lib:chosen".to_string(),
                "./a/lib.wado".to_string()
            )]
        );
    }

    /// Two clauses naming one specifier that their manifests pinned apart run
    /// two generators.
    #[test]
    fn a_pin_keys_the_run() {
        let provider = CliGeneratorProvider::new(PathBuf::from("/tmp"));
        let pinned = |pin: &str| {
            GeneratorModule::Spec(GeneratorSpec {
                pin: Some(pin.to_string()),
                ..GeneratorSpec::from("lib:gen")
            })
        };
        assert_ne!(
            provider.run_key(&pinned("git+file/repo#a")),
            provider.run_key(&pinned("git+file/repo#b"))
        );
    }

    #[test]
    fn directory_module_reaching_provider_surfaces_internal() {
        // A directory is resolved to its package entry up front by
        // `compile::rewrite_local_dir_modules`; one that still reaches the
        // provider declared no `core:kiln/generator` entry, so the provider
        // reports that instead of a bare "Is a directory" read error.
        let tmp = std::env::temp_dir().join(format!(
            "wado-kiln-provider-dir-module-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        let pkg = tmp.join("plain-pkg");
        std::fs::create_dir_all(&pkg).unwrap();
        std::fs::write(
            pkg.join("wado.toml"),
            "[package]\nnamespace = \"acme\"\nname = \"plain\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();

        let provider = CliGeneratorProvider::new(tmp.clone());
        let module = GeneratorModule::LocalPath(InvocationPath::normalize("./plain-pkg"));
        let err = current_thread_runtime()
            .block_on(async { provider.resolve(&module).await })
            .unwrap_err();
        match err {
            ProviderError::Internal { message } => {
                assert!(
                    message.contains("is a directory") && message.contains("core:kiln/generator"),
                    "unexpected message: {message}"
                );
            }
            _ => panic!("expected Internal, got {err:?}"),
        }
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn missing_local_path_surfaces_internal() {
        let provider = CliGeneratorProvider::new(PathBuf::from("/nonexistent"));
        let err = current_thread_runtime().block_on(async {
            provider
                .resolve(&GeneratorModule::LocalPath(InvocationPath::normalize(
                    "./does-not-exist",
                )))
                .await
                .unwrap_err()
        });
        match err {
            ProviderError::Internal { message } => {
                assert!(message.contains("does not exist"));
            }
            _ => panic!("expected Internal, got {err:?}"),
        }
    }

    #[test]
    fn local_path_compiles_and_caches_resolved_generator() {
        let tmp =
            std::env::temp_dir().join(format!("wado-kiln-provider-compile-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        let gen_path = tmp.join("generator.wado");
        std::fs::write(&gen_path, VERBOSE_GENERATOR).unwrap();

        let provider = CliGeneratorProvider::new(tmp.clone());
        let module = GeneratorModule::LocalPath(InvocationPath::normalize("./generator.wado"));

        assert_eq!(provider.compile_count(), 0);

        let resolved = current_thread_runtime()
            .block_on(async { provider.resolve(&module).await })
            .unwrap_or_else(|e| panic!("compile failed: {e:?}"));
        assert!(resolved.wasm.starts_with(b"\0asm"), "wasm magic missing");
        assert!(
            !resolved.source_hash.is_empty(),
            "local generators must produce a non-empty source hash"
        );
        let descriptor = resolved
            .descriptor
            .as_ref()
            .expect("Options struct present → descriptor must be Some");
        assert_eq!(descriptor.fields.len(), 1);
        assert_eq!(descriptor.fields[0].name, "verbose");
        assert_eq!(
            provider.compile_count(),
            1,
            "first resolve runs the inner compiler exactly once"
        );

        // The compile-and-write path persists the component and the index
        // entry; assert they landed so the next resolve
        // exercises the on-disk cache.
        // The compile publishes two things: the component, under its source
        // hash, and the index recording that identity.
        assert!(
            tmp.join(CACHE_DIR)
                .join(format!("{}.wasm", resolved.source_hash))
                .is_file(),
            "the component must be cached under its source hash"
        );
        let index = std::fs::read_to_string(tmp.join(INDEX_FILE)).expect("index must be written");
        assert!(
            index.contains(&resolved.source_hash),
            "the index must record the generator identity: {index}"
        );

        // Second resolve must hit the on-disk cache and skip the compile.
        // The wasm and source-hash must match byte-for-byte; the
        // descriptor's `span` info is intentionally not persisted
        // through the index (it would drift across edits), so
        // compare descriptor facets rather than the whole struct.
        let resolved2 = current_thread_runtime()
            .block_on(async { provider.resolve(&module).await })
            .unwrap();
        assert_eq!(resolved.wasm, resolved2.wasm, "wasm must round-trip cache");
        assert_eq!(
            resolved.source_hash, resolved2.source_hash,
            "source_hash must round-trip cache",
        );
        let descriptor2 = resolved2
            .descriptor
            .as_ref()
            .expect("warm descriptor cache must rehydrate");
        assert_eq!(descriptor.fields.len(), descriptor2.fields.len());
        for (a, b) in descriptor.fields.iter().zip(descriptor2.fields.iter()) {
            assert_eq!(a.name, b.name);
            assert_eq!(a.ty, b.ty);
            assert_eq!(a.default, b.default);
        }
        assert_eq!(
            provider.compile_count(),
            1,
            "warm on-disk cache must not re-invoke the inner compiler"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn resolve_under_another_compiler_recompiles() {
        // A compiler fix must reach a generator built by the compiler it fixed,
        // though the generator's sources did not move.
        let tmp = std::env::temp_dir().join(format!(
            "wado-kiln-provider-resolve-compiler-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        std::fs::write(tmp.join("generator.wado"), VERBOSE_GENERATOR).unwrap();
        let provider = CliGeneratorProvider::new(tmp.clone());
        let module = GeneratorModule::LocalPath(InvocationPath::normalize("./generator.wado"));
        current_thread_runtime()
            .block_on(async { provider.resolve(&module).await })
            .expect("first resolve");
        assert_eq!(provider.compile_count(), 1);

        let index_path = tmp.join(INDEX_FILE);
        let index = std::fs::read_to_string(&index_path).unwrap();
        let built_by = format!("\"compiler\": \"{}\"", compiler_id());
        assert!(
            index.contains(&built_by),
            "the index must record the compiler: {index}"
        );
        let another = format!("\"compiler\": \"{}\"", "0".repeat(64));
        std::fs::write(&index_path, index.replace(&built_by, &another)).unwrap();
        current_thread_runtime()
            .block_on(async { provider.resolve(&module).await })
            .expect("resolve under another compiler");
        assert_eq!(provider.compile_count(), 2);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn resolve_after_source_edit_recompiles() {
        // Regression: keying the cache off the entry file alone
        // must invalidate when the source changes. Combined with the
        // index's transitive-file hash list, an edit to either the
        // entry or a dep must trigger exactly one fresh compile.
        let tmp = std::env::temp_dir().join(format!(
            "wado-kiln-provider-resolve-edit-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        let generator_src = "\
use { Request, Response, Error } from \"core:kiln\";\n\
\n\
export struct Options {\n\
    pub highlight: bool,\n\
    pub depth: i32,\n\
}\n\
\n\
export fn generate(req: Request<Options>) -> Result<Response, Error> {\n\
    let _ = req.options.highlight;\n\
    let _ = req.options.depth;\n\
    return Result::Ok(Response { files: [] });\n\
}\n";
        let gen_path = tmp.join("generator.wado");
        std::fs::write(&gen_path, generator_src).unwrap();

        let provider = CliGeneratorProvider::new(tmp.clone());
        let module = GeneratorModule::LocalPath(InvocationPath::normalize("./generator.wado"));

        let first = current_thread_runtime()
            .block_on(async { provider.resolve(&module).await })
            .expect("first resolve");
        let first_desc = first.descriptor.expect("Options struct → Some(descriptor)");
        assert_eq!(first_desc.fields.len(), 2);
        assert_eq!(first_desc.fields[0].name, "highlight");
        assert_eq!(first_desc.fields[1].name, "depth");
        assert_eq!(provider.compile_count(), 1);

        // Second resolve, no edit: disk cache hits, no recompile.
        let _ = current_thread_runtime()
            .block_on(async { provider.resolve(&module).await })
            .expect("second resolve");
        assert_eq!(provider.compile_count(), 1);

        // Source edit → fresh compile.
        let updated_src = generator_src.replace("pub depth: i32,\n", "pub depth: i64,\n");
        std::fs::write(&gen_path, &updated_src).unwrap();
        let third = current_thread_runtime()
            .block_on(async { provider.resolve(&module).await })
            .expect("resolve after source edit");
        let third_desc = third.descriptor.expect("Options struct → Some(descriptor)");
        assert_eq!(third_desc.fields.len(), 2);
        assert_eq!(third_desc.fields[1].name, "depth");
        assert_eq!(
            provider.compile_count(),
            2,
            "source edit must re-compile exactly once"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// A generator two packages of one run reach by their own relative paths
    /// is one file, compiled once for both. Each keeps it in its own cache, so
    /// a later run over either alone reuses it.
    #[test]
    fn one_run_compiles_a_generator_once_for_every_consumer() {
        let tmp = tempfile::tempdir().unwrap();
        let generator = tmp.path().join("gen");
        std::fs::create_dir(&generator).unwrap();
        std::fs::write(generator.join("generator.wado"), VERBOSE_GENERATOR).unwrap();
        let run = Arc::new(RunCache::new());
        let consumer = |name: &str| {
            let root = tmp.path().join(name);
            std::fs::create_dir(&root).unwrap();
            CliGeneratorProvider::new(root).with_run_cache(Arc::clone(&run))
        };
        let [a, b] = [consumer("a"), consumer("b")];
        let module = GeneratorModule::LocalPath(InvocationPath::normalize("../gen/generator.wado"));
        for provider in [&a, &b, &a] {
            current_thread_runtime()
                .block_on(async { provider.resolve(&module).await })
                .unwrap_or_else(|e| panic!("resolve: {e:?}"));
        }
        assert_eq!([a.compile_count(), b.compile_count()], [1, 0]);

        let later = CliGeneratorProvider::new(tmp.path().join("b"));
        current_thread_runtime()
            .block_on(async { later.resolve(&module).await })
            .unwrap_or_else(|e| panic!("resolve: {e:?}"));
        assert_eq!(later.compile_count(), 0);
    }

    /// So is one importing a module Kiln makes, which each package's build
    /// makes in its own tree.
    #[test]
    fn one_run_compiles_a_nested_generator_once_for_every_consumer() {
        let tmp = tempfile::tempdir().unwrap();
        let generator = tmp.path().join("gen");
        std::fs::create_dir(&generator).unwrap();
        for (file, content) in [
            (
                "wado.toml",
                "[package]\nnamespace = \"acme\"\nname = \"gen\"\nversion = \"0.1.0\"\n",
            ),
            ("n.txt", "\n"),
            (
                "inner.wado",
                r#"use { Error, OutputFile, Request, Response } from "core:kiln";
export fn generate(req: Request) -> Result<Response, Error> {
    let content = `${req.origin().header()}pub fn n() -> i32 { return 1; }\n`;
    let files: List<OutputFile> = [OutputFile { path: "n.wado", content, is_entry: true }];
    return Result::Ok(Response { files });
}
"#,
            ),
            (
                "generator.wado",
                r#"use { Error, Request, Response } from "core:kiln";
use { n } from "./n.txt" with { generator: { module: "./inner.wado" } };
export fn generate(_req: Request) -> Result<Response, Error> {
    let _ = n();
    return Result::Ok(Response { files: [] });
}
"#,
            ),
        ] {
            std::fs::write(generator.join(file), content).unwrap();
        }
        let run = Arc::new(RunCache::new());
        let consumer = |name: &str| {
            let root = tmp.path().join(name);
            std::fs::create_dir(&root).unwrap();
            let host = FilesystemCompilerHost::with_log_level(root.clone(), LogLevel::Off);
            CliGeneratorProvider::new(root.clone())
                .with_run(KilnRun {
                    output_root: Some(root),
                    ..KilnRun::entry(None, false, &host)
                })
                .with_run_cache(Arc::clone(&run))
        };
        let [a, b] = [consumer("a"), consumer("b")];
        let module = GeneratorModule::LocalPath(InvocationPath::normalize("../gen/generator.wado"));
        for provider in [&a, &b] {
            current_thread_runtime()
                .block_on(async { provider.resolve(&module).await })
                .unwrap_or_else(|e| panic!("resolve: {e:?}"));
        }
        assert_eq!([a.compile_count(), b.compile_count()], [1, 0]);
    }

    /// Which file a dependency's module names is the dependency's manifest's
    /// to say, so a manifest edit moves the generator though no source did.
    #[test]
    fn resolve_after_a_dependency_manifest_edit_recompiles() {
        let tmp = tempfile::tempdir().unwrap();
        let helper = tmp.path().join("helper");
        std::fs::create_dir(&helper).unwrap();
        let manifest = |lib: &str| {
            format!(
                "[package]\nnamespace = \"acme\"\nname = \"helper\"\nversion = \"0.1.0\"\nlib = \"{lib}\"\n"
            )
        };
        std::fs::write(helper.join("wado.toml"), manifest("a.wado")).unwrap();
        std::fs::write(helper.join("a.wado"), "pub fn n() -> i32 { return 1; }\n").unwrap();
        std::fs::write(helper.join("b.wado"), "pub fn n() -> i32 { return 2; }\n").unwrap();
        let generator = tmp.path().join("gen");
        std::fs::create_dir(&generator).unwrap();
        std::fs::write(
            generator.join("wado.toml"),
            "[package]\nnamespace = \"acme\"\nname = \"gen\"\nversion = \"0.1.0\"\n\n[dependencies]\n\"lib:helper\" = { path = \"../helper\" }\n",
        )
        .unwrap();
        std::fs::write(
            generator.join("generator.wado"),
            "\
use { Request, Response, Error } from \"core:kiln\";\n\
use { n } from \"lib:helper\";\n\
\n\
export struct Options {\n\
    pub verbose: bool,\n\
}\n\
\n\
export fn generate(req: Request<Options>) -> Result<Response, Error> {\n\
    let _ = req.options.verbose;\n\
    let _ = n();\n\
    return Result::Ok(Response { files: [] });\n\
}\n",
        )
        .unwrap();
        let provider = CliGeneratorProvider::new(generator.clone());
        let module = GeneratorModule::LocalPath(InvocationPath::normalize("./generator.wado"));
        let resolve = |provider: &CliGeneratorProvider| {
            current_thread_runtime()
                .block_on(async { provider.resolve(&module).await })
                .unwrap_or_else(|e| panic!("resolve: {e:?}"))
        };

        resolve(&provider);
        // A compile reusing the built generator depends on what building it
        // read.
        let scope = RunCache::new().scoped();
        resolve(&provider.clone().with_run_cache(Arc::clone(&scope)));
        assert_eq!(provider.compile_count(), 1);
        let read = Input::of(
            helper.join("wado.toml"),
            Some(manifest("a.wado").as_bytes()),
        );
        assert!(scope.reads().expect("tracked").contains(&read));

        std::fs::write(helper.join("wado.toml"), manifest("b.wado")).unwrap();
        resolve(&provider);
        assert_eq!(provider.compile_count(), 2);
        let index = std::fs::read_to_string(generator.join(INDEX_FILE)).unwrap();
        assert!(index.contains("\"path\": \"../helper/b.wado\""), "{index}");
    }
}
