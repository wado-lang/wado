//! Filesystem-based compiler host for CLI usage. Wraps
//! [`wado_lsp::FilesystemCompilerHost`] with CLI decorations: phase-tracking
//! timestamps, log-level filtering, and stderr printing.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use indexmap::IndexMap;
use wado_compiler::developer::DeveloperOptions;
use wado_compiler::hashmap;
use wado_compiler::kiln::PackageUseSite;
use wado_compiler::remote::{Integrity, is_remote};
use wado_compiler::{
    Code, CompilerHost, DependencyIndex, Diagnostic, GeneratorRequest, GeneratorResponse,
    GeneratorRunnerError, LogLevel, ModuleDir, ProbeRequest, Severity, SourceError, SourceReader,
};

use crate::args::DEFAULT_LOG_LEVEL;
use crate::cache::BuildOwner;
use crate::dep_component::Acquisition;
use crate::manifest::ProjectManifest;
use crate::memory_gate::Place;
use crate::remote;
use crate::rss::RssSample;
use crate::run_cache::RunCache;
use wado_host::kiln::driver::KilnSpan;
use wado_host::kiln::runtime::{generate_for, probe_for};
use wado_host::sync::lock;
use wado_lsp::host::dependency_key;
use wado_lsp::host::discovery::RootLock;
use wado_manifest::DevDependencies;

/// What a Kiln run does with a generated file, in a directory it wrote into,
/// that no clause it ran accounts for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StaleOutputs {
    /// A build deletes it.
    Deleted,
    /// A command that only reads the package leaves it: a clause the run did
    /// not reach may have written it.
    Kept,
}

/// Where a host prints the diagnostics it is given.
#[derive(Clone)]
enum Output {
    Stderr,
    Nowhere,
    /// Kept, as they would print, until [`FilesystemCompilerHost::print_held`].
    Held(Arc<Mutex<Vec<String>>>),
}

pub struct FilesystemCompilerHost {
    inner: Arc<wado_lsp::FilesystemCompilerHost>,
    output: Output,
    log_level: LogLevel,
    /// How many rounds of Kiln generation a build through this host may run.
    generator_rounds: u32,
    /// What the compile of each generator is given.
    developer: DeveloperOptions,
    stale_outputs: StaleOutputs,
    start_time: Instant,
    /// Per-host by default; a `wado test` run shares one across all
    /// fixtures via [`Self::with_shared_run_cache`].
    run: Arc<RunCache>,
    /// Precomputed index of the dependencies the build imports. When set, `dependency_index`
    /// returns it instead of having the inner host re-read the manifest —
    /// the caller already parsed it for the Kiln pipeline.
    dep_index: Option<wado_compiler::DependencyIndex>,
    /// The base `dep_index` and `inline` spell their paths from: this host's,
    /// or the one a sibling was rebased from. The compiler reads a path from
    /// [`Self::base_path`], so each is [`Self::answered`] from there.
    index_base: PathBuf,
    /// How far a build may go to acquire what the packages it reaches depend
    /// on, and the lock pinning all it acquires. `None` where nothing is to be
    /// acquired, so every index is offline.
    acquisition: Option<(Acquisition, RootLock)>,
    /// The package the build belongs to, where its command named one; else
    /// the one holding the base.
    owner: Option<BuildOwner>,
    /// Each package a walk placed modules in that no manifest declares. Shared
    /// with every sibling host, so the compile reads the index the Kiln walk's
    /// acquisition left.
    undeclared: Arc<Mutex<IndexMap<PackageRead, UndeclaredPackage>>>,
    /// What the inline sources a walk found resolved to, by the index their
    /// imports resolve against. Shared with every sibling host, as
    /// `undeclared` is.
    inline: Arc<Mutex<IndexMap<PackageUseSite, InlineAcquired>>>,
    /// The resident set at each open span's start, innermost last, so a span's
    /// end line says how far it moved.
    span_rss: Mutex<Vec<Option<RssSample>>>,
    /// Set once the build's walk and generators have pinned all it reads, so a
    /// remote read after it records no pin of its own.
    pins_settled: AtomicBool,
    /// Why each remote read that failed did, and why each module a walk
    /// reached was not walked, for a command that compiles nothing to report
    /// what the compile would have. Shared with every host
    /// rebased from this one, through which a generator compiles.
    walk_failures: Arc<Mutex<Vec<String>>>,
    /// Where the compile stands among those it shares memory with. A host
    /// rebased from this one has none: the files using a generator wait on its
    /// compile.
    place: Option<Place>,
}

/// The package at `root` as a host based at `base` reads it: its index spells
/// each dependency from that base.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct PackageRead {
    pub base: PathBuf,
    pub root: String,
}

/// What [`FilesystemCompilerHost::unacquired_packages`] answers.
pub type Unacquired = (Acquisition, RootLock, Vec<(PackageRead, DependencyIndex)>);

/// The inline sources a build acquired for the modules of one package.
#[derive(Default)]
struct InlineAcquired {
    /// Each import acquired, as written.
    clauses: indexmap::IndexSet<String>,
    /// What they resolve to.
    index: DependencyIndex,
}

fn two_sources(name: &str, one: &str, other: &str) -> String {
    format!(
        "dependency {name:?} names two sources: {one} and {other}; one specifier resolves to one package"
    )
}

/// Bind the specifier `name` to `path` in `map`, where every file of the build
/// must agree on what one specifier names.
pub(crate) fn bind_once(
    map: &mut hashmap::IndexMap<String, String>,
    name: String,
    path: String,
) -> Result<(), String> {
    if let Some(bound) = map.get(&name)
        && *bound != path
    {
        return Err(two_sources(&name, bound, &path));
    }
    map.insert(name, path);
    Ok(())
}

/// What a specifier resolves to: a package's source or its component.
#[derive(Clone, Copy)]
pub(crate) enum Binding {
    Source,
    Component,
}

/// Bind `name` to `path` in `index` as `binding` says, clearing its reason for
/// being unresolved: one specifier resolves to one package, whether as source
/// or as a component.
pub(crate) fn bind(
    index: &mut DependencyIndex,
    binding: Binding,
    name: String,
    path: String,
) -> Result<(), String> {
    let (own, other) = match binding {
        Binding::Source => (&mut index.resolved, &index.components),
        Binding::Component => (&mut index.components, &index.resolved),
    };
    if let Some(bound) = other.get(&name) {
        return Err(two_sources(&name, bound, &path));
    }
    bind_once(own, name.clone(), path)?;
    index.unresolved.swap_remove(&name);
    Ok(())
}

/// `index`, whose paths are relative to `from`, with each relative to `to`.
fn rekeyed(index: DependencyIndex, from: &Path, to: &Path) -> DependencyIndex {
    let DependencyIndex {
        resolved,
        components,
        unresolved,
        manifest,
        packages,
        exports,
        excluded_dev,
    } = index;
    let path = |p: String| dependency_key(&from.join(p), to);
    let paths = |m: hashmap::IndexMap<String, String>| {
        m.into_iter().map(|(name, p)| (name, path(p))).collect()
    };
    DependencyIndex {
        resolved: paths(resolved),
        components: paths(components),
        unresolved,
        manifest,
        packages: packages
            .into_iter()
            .map(|(entry, package)| (path(entry), rekeyed(package, from, to)))
            .collect(),
        exports: paths(exports),
        excluded_dev,
    }
}

/// Add to `index` what `acquired` resolves, and its reason for each name it
/// does not that `index` resolves no other way.
///
/// # Errors
///
/// A specifier `acquired` binds to another package than `index` does.
fn add_resolutions(index: &mut DependencyIndex, acquired: DependencyIndex) -> Result<(), String> {
    for (name, path) in acquired.resolved {
        bind(index, Binding::Source, name, path)?;
    }
    for (name, path) in acquired.components {
        bind(index, Binding::Component, name, path)?;
    }
    for (name, reason) in acquired.unresolved {
        if !index.resolved.contains_key(&name) && !index.components.contains_key(&name) {
            index.unresolved.insert(name, reason);
        }
    }
    index.packages.extend(acquired.packages);
    Ok(())
}

/// The index an undeclared package is answered with: offline until acquired.
enum UndeclaredPackage {
    Offline(DependencyIndex),
    Acquired(DependencyIndex),
}

impl FilesystemCompilerHost {
    /// The one constructor; the three below name the combinations callers want.
    fn configured(base_path: PathBuf, output: Output, log_level: LogLevel) -> Self {
        wado_lsp::install_stderr_trace_sink();
        Self {
            inner: Arc::new(wado_lsp::FilesystemCompilerHost::new(base_path.clone())),
            index_base: base_path,
            output,
            log_level,
            generator_rounds: wado_compiler::kiln::DEFAULT_GENERATION_ROUNDS,
            developer: DeveloperOptions::default(),
            stale_outputs: StaleOutputs::Deleted,
            start_time: Instant::now(),
            run: Arc::new(RunCache::new()),
            dep_index: None,
            acquisition: None,
            owner: None,
            undeclared: Arc::default(),
            inline: Arc::default(),
            span_rss: Mutex::default(),
            pins_settled: AtomicBool::new(false),
            walk_failures: Arc::default(),
            place: None,
        }
    }

    #[must_use]
    pub fn new(base_path: PathBuf) -> Self {
        Self::configured(base_path, Output::Stderr, DEFAULT_LOG_LEVEL)
    }

    #[must_use]
    pub fn silent(base_path: PathBuf) -> Self {
        Self::configured(base_path, Output::Nowhere, LogLevel::Off)
    }

    #[must_use]
    pub fn with_log_level(base_path: PathBuf, log_level: LogLevel) -> Self {
        Self::configured(base_path, Output::Stderr, log_level)
    }

    /// Hold what this host, or one rebased from it, would print, for a compile
    /// whose diagnostics count only where it succeeds.
    #[must_use]
    pub(crate) fn holding_diagnostics(mut self) -> Self {
        self.output = Output::Held(Arc::default());
        self
    }

    /// Print what [`Self::holding_diagnostics`] held.
    pub(crate) fn print_held(&self) {
        if let Output::Held(held) = &self.output {
            for line in lock(held).drain(..) {
                eprintln!("{line}");
            }
        }
    }

    #[must_use]
    pub fn with_generator_rounds(mut self, rounds: u32) -> Self {
        self.generator_rounds = rounds;
        self
    }

    #[must_use]
    pub fn generator_rounds(&self) -> u32 {
        self.generator_rounds
    }

    #[must_use]
    pub fn with_developer_options(mut self, developer: DeveloperOptions) -> Self {
        self.developer = developer;
        self
    }

    #[must_use]
    pub fn developer_options(&self) -> &DeveloperOptions {
        &self.developer
    }

    #[must_use]
    pub fn with_stale_outputs(mut self, stale: StaleOutputs) -> Self {
        self.stale_outputs = stale;
        self
    }

    #[must_use]
    pub fn stale_outputs(&self) -> StaleOutputs {
        self.stale_outputs
    }

    /// This host, importing its package's dev-dependencies where `dev` says.
    #[must_use]
    pub fn with_dev_dependencies(mut self, dev: DevDependencies) -> Self {
        let base = self.inner.base_path().to_path_buf();
        self.inner = Arc::new(self.inner.rebased(base).with_dev_dependencies(dev));
        self
    }

    /// Whether a build through this host imports its package's
    /// dev-dependencies.
    #[must_use]
    pub fn dev_dependencies(&self) -> DevDependencies {
        self.inner.dev_dependencies()
    }

    /// Supply a precomputed index of the dependencies the build imports, so the inner host does not
    /// re-read the manifest the caller already parsed for the Kiln pipeline.
    #[must_use]
    pub fn with_dependency_index(mut self, index: wado_compiler::DependencyIndex) -> Self {
        self.dep_index = Some(index);
        self
    }

    /// Acquire per `tier` what an undeclared package a walk reaches depends on,
    /// as the declared ones were, under the build's `lock`.
    #[must_use]
    pub fn acquiring(mut self, tier: Acquisition, lock: RootLock) -> Self {
        self.acquisition = Some((tier, lock));
        self
    }

    /// The base the dependency index spells its paths from.
    #[must_use]
    pub fn index_base(&self) -> &Path {
        &self.index_base
    }

    /// `index`, spelled from [`Self::index_base`], as the compiler reads it.
    fn answered(&self, index: DependencyIndex) -> DependencyIndex {
        if self.index_base == self.base_path() {
            return index;
        }
        rekeyed(index, &self.index_base, self.base_path())
    }

    /// The tier to acquire at and the build's lock, where the host acquires.
    #[must_use]
    pub fn acquisition(&self) -> Option<(Acquisition, RootLock)> {
        self.acquisition.clone()
    }

    /// This host, building for `owner` rather than the package holding its
    /// base.
    #[must_use]
    pub fn owned_by(mut self, owner: BuildOwner) -> Self {
        self.owner = Some(owner);
        self
    }

    /// `self`, building for `project`, where the command named no other owner.
    #[must_use]
    pub fn in_project(self, project: Option<&ProjectManifest>) -> Self {
        match (&self.owner, project) {
            (None, Some(project)) => {
                let owner = BuildOwner::of_dir(&project.root, &*self.run);
                self.owned_by(owner)
            }
            (Some(_), _) | (None, None) => self,
        }
    }

    /// The package the build belongs to.
    #[must_use]
    pub fn owner(&self) -> BuildOwner {
        self.owner
            .clone()
            .unwrap_or_else(|| BuildOwner::of_dir(self.base_path(), &*self.run))
    }

    /// The lock pinning the build: the one it acquires for, which a generator
    /// compiled from a checkout shares with the build running it, else its
    /// owner's.
    #[must_use]
    pub fn build_lock(&self) -> RootLock {
        match &self.acquisition {
            Some((_, lock)) => lock.clone(),
            None => self.owner().lock(self.base_path(), &self.run),
        }
    }

    /// The directory of the lock that pins what this host reads from a URL:
    /// [`Self::build_lock`]'s. `None` in no package.
    ///
    /// # Errors
    ///
    /// The package's lock cannot be located.
    pub fn remote_lock_dir(&self) -> Result<Option<PathBuf>, SourceError> {
        if let Some((_, lock)) = &self.acquisition {
            return Ok(lock.dir().map(Path::to_path_buf));
        }
        self.owner()
            .root()
            .map(|root| remote::lock_dir_of(root, &*self.run))
            .transpose()
    }

    /// The tier to acquire at, the build's lock, and each undeclared package a
    /// walk reached that is not yet acquired, with the offline index it was
    /// answered with.
    #[must_use]
    pub fn unacquired_packages(&self) -> Option<Unacquired> {
        let (tier, root_lock) = self.acquisition()?;
        let unacquired = lock(&self.undeclared)
            .iter()
            .filter_map(|(read, package)| match package {
                UndeclaredPackage::Offline(index) => Some((read.clone(), index.clone())),
                UndeclaredPackage::Acquired(_) => None,
            })
            .collect();
        Some((tier, root_lock, unacquired))
    }

    /// Answer `index` for the undeclared package `read` from now on.
    pub fn adopt_acquired(&self, read: PackageRead, index: DependencyIndex) {
        lock(&self.undeclared).insert(read, UndeclaredPackage::Acquired(index));
    }

    /// Whether the build acquired `clause`, an import written at `site`.
    #[must_use]
    pub fn acquired_inline(&self, site: &PackageUseSite, clause: &str) -> bool {
        lock(&self.inline)
            .get(site)
            .is_some_and(|inline| inline.clauses.contains(clause))
    }

    /// Answer what `acquired` resolves, the inline sources `clauses` imported at
    /// `site` give, in that site's index from now on.
    ///
    /// # Errors
    ///
    /// A specifier `acquired` resolves to two packages, as source and as a
    /// component, or to another package than the build resolved it to before:
    /// every module of a package must agree on what one specifier names.
    pub fn adopt_inline(
        &self,
        site: PackageUseSite,
        clauses: Vec<String>,
        acquired: DependencyIndex,
    ) -> Result<(), String> {
        let mut inline = lock(&self.inline);
        let adopted = inline.entry(site).or_default();
        add_resolutions(&mut adopted.index, acquired)?;
        adopted.clauses.extend(clauses);
        Ok(())
    }

    /// `index`, the one the modules at `own` resolve against, with the inline
    /// sources the build acquired for them and for each package it holds. The
    /// packages an inline source reaches join the index holding the source's
    /// site; the entry's, which holds every package flat, takes those of every
    /// site, so a site's resolutions reach its package whichever site brought
    /// the package in.
    fn with_inline(&self, mut index: DependencyIndex, own: &PackageUseSite) -> DependencyIndex {
        let inline: Vec<(PackageUseSite, DependencyIndex)> = lock(&self.inline)
            .iter()
            .map(|(site, acquired)| (site.clone(), self.answered(acquired.index.clone())))
            .collect();
        for (site, acquired) in &inline {
            if site == own || *own == PackageUseSite::Root {
                for (lib, package) in &acquired.packages {
                    index
                        .packages
                        .entry(lib.clone())
                        .or_insert_with(|| package.clone());
                }
            }
        }
        for (site, acquired) in &inline {
            let into = match site {
                site if site == own => Some(&mut index),
                PackageUseSite::Manifest(path) => index
                    .packages
                    .values_mut()
                    .find(|package| package.manifest.as_ref().is_some_and(|m| &m.path == path)),
                PackageUseSite::Lib(lib) => index.packages.get_mut(lib),
                PackageUseSite::Root | PackageUseSite::Unpackaged => None,
            };
            if let Some(into) = into {
                add_resolutions(
                    into,
                    DependencyIndex {
                        packages: hashmap::IndexMap::default(),
                        ..acquired.clone()
                    },
                )
                .expect("an inline source names no specifier its package's manifest declares");
            }
        }
        index
    }

    /// `index`, an undeclared package's, with the inline sources the build
    /// acquired for its modules and for each package it reaches.
    fn with_package_inline(&self, index: DependencyIndex) -> DependencyIndex {
        match index.manifest.as_ref().map(|m| m.path.clone()) {
            Some(path) => self.with_inline(index, &PackageUseSite::Manifest(path)),
            None => index,
        }
    }

    /// Share one [`RunCache`] across hosts, so a `wado test` run resolves and
    /// AOT-compiles each generator once instead of once per fixture, and reads
    /// one view of the source tree.
    #[must_use]
    pub fn with_shared_run_cache(mut self, cache: Arc<RunCache>) -> Self {
        self.run = cache;
        self
    }

    /// How loud this host is, so work it delegates reports at the same level.
    #[must_use]
    pub fn log_level(&self) -> LogLevel {
        self.log_level
    }

    /// The run-scoped state this host shares.
    #[must_use]
    pub fn run_cache(&self) -> Arc<RunCache> {
        Arc::clone(&self.run)
    }

    #[must_use]
    pub fn kiln_component_compile_count(&self) -> usize {
        self.run.components().compile_count()
    }

    pub fn diagnostics(&self) -> Vec<Diagnostic> {
        self.inner.diagnostics()
    }

    pub fn has_errors(&self) -> bool {
        self.inner.has_errors()
    }

    pub fn base_path(&self) -> &Path {
        self.inner.base_path()
    }

    /// A sibling host based at `base_path`, sharing the AOT generator cache,
    /// the dependency index, and the diagnostics buffer (via
    /// `wado_lsp::FilesystemCompilerHost::rebased`). The Kiln pipeline uses
    /// it to read schemas relative to the manifest root, where `Invocation`
    /// paths are anchored, while the main compile host stays at the entry
    /// file's directory.
    #[must_use]
    pub fn rebased(&self, base_path: PathBuf) -> Self {
        Self {
            inner: Arc::new(self.inner.rebased(base_path)),
            output: self.output.clone(),
            log_level: self.log_level,
            generator_rounds: self.generator_rounds,
            developer: self.developer.clone(),
            stale_outputs: self.stale_outputs,
            start_time: self.start_time,
            run: Arc::clone(&self.run),
            dep_index: self.dep_index.clone(),
            index_base: self.index_base.clone(),
            acquisition: self.acquisition.clone(),
            owner: self.owner.clone(),
            undeclared: Arc::clone(&self.undeclared),
            inline: Arc::clone(&self.inline),
            span_rss: Mutex::default(),
            pins_settled: AtomicBool::new(false),
            walk_failures: Arc::clone(&self.walk_failures),
            place: None,
        }
    }

    /// Stop the compile at the start of a phase where `place` says to.
    #[must_use]
    pub(crate) fn placed_in(mut self, place: Place) -> Self {
        self.place = Some(place);
        self
    }

    /// Why each remote read through this host, or one rebased from it, failed,
    /// and why each module a walk reached was not walked, in the order they
    /// were met.
    pub fn walk_failures(&self) -> Vec<String> {
        lock(&self.walk_failures).clone()
    }

    /// Record why each module a walk reached was not walked, for
    /// [`Self::walk_failures`].
    pub fn record_walk_failures(&self, reasons: &[String]) {
        lock(&self.walk_failures).extend_from_slice(reasons);
    }

    /// Hold every remote read from now on to a pin the build already took: the
    /// walk and the generators have run, and the compile adds nothing to the
    /// graph they resolved.
    pub fn settle_pins(&self) {
        self.pins_settled.store(true, Ordering::Relaxed);
    }

    /// The cached AOT compile, under a span of its own so a slow Kiln build
    /// separates native compilation from what the generator then does.
    fn aot(
        &self,
        component_wasm: &[u8],
    ) -> Result<(wasmtime::Engine, wasmtime::component::Component), GeneratorRunnerError> {
        let _span = KilnSpan::new(self, "kiln/aot");
        self.run.components().get_or_compile(component_wasm)
    }

    /// Record that reading `path` failed with `error`: a missing file changes
    /// the outcome once it appears, and any other failure is no file's to
    /// vouch for.
    fn observe_failure(&self, path: &str, error: &SourceError) {
        match error {
            SourceError::NotFound { .. } => {
                self.run.observe_absent(&self.inner.file(path));
            }
            SourceError::IoError { .. } | SourceError::NetworkError { .. } => {
                self.run.observe_untracked();
            }
            SourceError::IntegrityMismatch { .. } | SourceError::Unpinned { .. } => {
                unreachable!("only a remote read is held to a pin")
            }
        }
    }

    fn should_log(&self, severity: Severity) -> bool {
        match self.log_level {
            LogLevel::Off => false,
            LogLevel::Error => severity == Severity::Error,
            LogLevel::Warn => matches!(severity, Severity::Error | Severity::Warning),
            LogLevel::Info => {
                matches!(
                    severity,
                    Severity::Error | Severity::Warning | Severity::Info
                )
            }
            LogLevel::Debug => true,
        }
    }

    // Timestamps live here, not in the compiler, to keep the compiler syscall-free.
    fn format_timestamp(&self) -> String {
        let elapsed = self.start_time.elapsed();
        let total_secs = elapsed.as_secs();
        let hours = total_secs / 3600;
        let minutes = (total_secs % 3600) / 60;
        let seconds = total_secs % 60;
        let frac = elapsed.subsec_micros() / 100;
        format!("[{hours:02}:{minutes:02}:{seconds:02}.{frac:04}]")
    }

    fn format_diagnostic(&self, diagnostic: &Diagnostic) -> String {
        let timestamp = self.format_timestamp();

        match diagnostic.code {
            Code::SpanStart => {
                let rss = RssSample::read();
                lock(&self.span_rss).push(rss);
                format!(
                    "{timestamp} >> {}{}",
                    diagnostic.message,
                    span_rss_suffix(rss, None)
                )
            }
            Code::SpanEnd => {
                let start = lock(&self.span_rss).pop().flatten();
                format!(
                    "{timestamp} << {}{}",
                    diagnostic.message,
                    span_rss_suffix(RssSample::read(), start)
                )
            }
            _ => {
                if let Some(span) = &diagnostic.span {
                    format!(
                        "{timestamp} {}:{}:{}: {}: {}",
                        span.file, span.line, span.column, diagnostic.severity, diagnostic.message
                    )
                } else {
                    format!(
                        "{timestamp} {}: {}",
                        diagnostic.severity, diagnostic.message
                    )
                }
            }
        }
    }
}

impl CompilerHost for FilesystemCompilerHost {
    async fn load_source(&self, path: &str) -> Result<Vec<u8>, SourceError> {
        // Every module a compile reads passes here, which is how the run learns
        // what tree it is describing.
        let loaded = self.inner.load_source(path).await;
        match &loaded {
            Ok(bytes) => self.run.observe_module(&self.inner.file(path), bytes),
            Err(e) => self.observe_failure(path, e),
        }
        loaded
    }

    /// Nothing read through the reader is recorded: the part of the file a
    /// compile depends on is read again through [`Self::load_file`]. A file
    /// that fails to open is recorded, as one that fails to load is.
    async fn open_source(
        &self,
        path: &str,
        integrity: Option<Integrity>,
    ) -> Result<Arc<dyn SourceReader>, SourceError> {
        if is_remote(path) {
            let lock_dir = self.remote_lock_dir()?;
            let opened = Box::pin(remote::open(path, integrity, lock_dir.as_deref())).await;
            if opened.is_err() {
                self.run.observe_untracked();
            }
            return opened;
        }
        let opened = self.inner.open_source(path, integrity).await;
        if let Err(e) = &opened {
            self.observe_failure(path, e);
        }
        opened
    }

    async fn load_source_prefix(
        &self,
        path: &str,
        extent: Option<u64>,
    ) -> Result<Vec<u8>, SourceError> {
        // And every asset and generator input here.
        let loaded = self.inner.load_source_prefix(path, extent).await;
        match &loaded {
            Ok(bytes) => self.run.observe(&self.inner.file(path), extent, bytes),
            Err(e) => self.observe_failure(path, e),
        }
        loaded
    }

    /// A pin settles the bytes, so a read records only the `wado.lock` that
    /// pinned them and the package files that led to it. A `use` writing its
    /// own pin reads neither. Only a failure leaves the compile untracked.
    async fn load_remote(
        &self,
        url: &str,
        extent: Option<u64>,
        integrity: Option<Integrity>,
    ) -> Result<Vec<u8>, SourceError> {
        let lock_dir = match integrity {
            Some(_) => None,
            None => self.remote_lock_dir()?,
        };
        let recording = if self.pins_settled.load(Ordering::Relaxed) {
            remote::Recording::Settled
        } else {
            remote::Recording::Open
        };
        let loaded = Box::pin(remote::load(
            url,
            extent,
            integrity,
            lock_dir.as_deref(),
            recording,
            &self.run,
        ))
        .await;
        if let Err(error) = &loaded {
            self.run.observe_untracked();
            lock(&self.walk_failures).push(error.to_string());
        }
        loaded
    }

    async fn source_exists(&self, path: &str) -> bool {
        let exists = self.inner.source_exists(path).await;
        // A present file is recorded whole, since the compile may never read it.
        if exists {
            let _recorded = self.load_source_prefix(path, None).await;
        } else {
            self.run.observe_absent(&self.inner.file(path));
        }
        exists
    }

    /// Saves into the OS temp directory, which exists on every platform the
    /// CLI runs on and needs no write permission where the sources live. The
    /// name is opaque: a predictable one there is a symlink target (CWE-59).
    fn save_internal_artifact(&self, file_stem: &str, bytes: &[u8]) -> Option<String> {
        let mut file = tempfile::Builder::new()
            .prefix(&format!("wado-{file_stem}-"))
            .suffix(".wasm")
            .tempfile()
            .ok()?;
        file.write_all(bytes).ok()?;
        let (_, path) = file.keep().ok()?;
        Some(path.display().to_string())
    }

    fn emit_diagnostic(&self, diagnostic: Diagnostic) {
        if self.should_log(diagnostic.severity) {
            match &self.output {
                Output::Stderr => eprintln!("{}", self.format_diagnostic(&diagnostic)),
                Output::Nowhere => {}
                Output::Held(held) => {
                    let line = self.format_diagnostic(&diagnostic);
                    lock(held).push(line);
                }
            }
        }
        self.inner.collect_diagnostic(diagnostic);
    }

    fn phase_starting(&self) {
        if let Some(place) = &self.place {
            place.wait_for_room();
        }
    }

    fn dependency_index(&self) -> wado_compiler::DependencyIndex {
        self.with_inline(
            match &self.dep_index {
                Some(index) => self.answered(index.clone()),
                None => self.inner.dependency_index_with(&*self.run),
            },
            &PackageUseSite::Root,
        )
    }

    fn serves_core(&self) -> bool {
        self.inner.serves_core()
    }

    fn module_dir(&self, path: &str) -> ModuleDir {
        self.inner.module_dir_with(path, &*self.run)
    }

    /// An acquired index was built through this run, which recorded what
    /// building it read.
    fn package_index(&self, root: &str) -> DependencyIndex {
        let read = PackageRead {
            base: self.base_path().to_path_buf(),
            root: root.to_string(),
        };
        let mut undeclared = lock(&self.undeclared);
        if let Some(UndeclaredPackage::Acquired(index)) = undeclared.get(&read) {
            return self.with_package_inline(index.clone());
        }
        let offline = self
            .inner
            .package_index_with(root, &self.build_lock(), &*self.run);
        if self.acquisition.is_some() {
            undeclared.insert(read, UndeclaredPackage::Offline(offline.clone()));
        }
        self.with_package_inline(offline)
    }

    fn unpackaged_index(&self) -> DependencyIndex {
        self.with_inline(DependencyIndex::default(), &PackageUseSite::Unpackaged)
    }

    fn env_var(&self, name: &str) -> Option<String> {
        let value = std::env::var(name).ok();
        self.run.observe_env(name, value.as_deref());
        value
    }

    /// A dev build compiles against the stdlib it read from disk, which an edit
    /// changes. A `dist` build embeds it, so the binary alone stands for it.
    fn stdlib_module_read(&self, import_path: &str) {
        #[cfg(not(feature = "dist"))]
        {
            use wado_compiler::stdlib::{DEV_STDLIB_ROOT, module_file};

            let file = module_file(import_path)
                .unwrap_or_else(|| panic!("{import_path} is a stdlib module"));
            self.run
                .depend_on_watched(&Path::new(DEV_STDLIB_ROOT).join(file));
        }
        #[cfg(feature = "dist")]
        let _ = import_path;
    }

    async fn run_generator(
        &self,
        component_wasm: &[u8],
        request: GeneratorRequest,
    ) -> Result<GeneratorResponse, GeneratorRunnerError> {
        let (engine, component) = self.aot(component_wasm)?;
        let _span = KilnSpan::new(self, "kiln/generate");
        generate_for(self, &engine, &component, request).await
    }

    async fn probe_generator(
        &self,
        component_wasm: &[u8],
        request: &ProbeRequest,
    ) -> Result<Vec<Option<u64>>, GeneratorRunnerError> {
        let (engine, component) = self.aot(component_wasm)?;
        let _span = KilnSpan::new(self, "kiln/probe");
        probe_for(self, &engine, &component, request).await
    }
}

/// A span trace line's RSS suffix, or nothing where no reading exists.
fn span_rss_suffix(rss: Option<RssSample>, start: Option<RssSample>) -> String {
    rss.map(|rss| rss.suffix(start.as_ref()))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use wado_host::sync::current_thread_runtime;
    use wado_lsp::host::discovery::Disk;

    /// An index is spelled from the base of the host that read it, so a
    /// sibling at another base never answers one acquired at this one.
    #[test]
    fn an_acquired_index_is_answered_only_at_the_base_it_was_acquired_from() {
        let tmp = tempfile::tempdir().unwrap();
        let package = tmp.path().join("pkg");
        std::fs::create_dir_all(&package).unwrap();
        std::fs::write(
            package.join("wado.toml"),
            "[package]\nnamespace = \"acme\"\nname = \"pkg\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        let root = package.display().to_string();
        let host = FilesystemCompilerHost::silent(tmp.path().join("a"))
            .acquiring(Acquisition::Build, RootLock::enclosing(tmp.path(), &Disk));
        let sibling = host.rebased(tmp.path().join("b"));

        host.package_index(&root);
        let (_, _, unacquired) = host.unacquired_packages().unwrap();
        let mut acquired = DependencyIndex::default();
        acquired
            .resolved
            .insert("lib:marker".to_string(), "marker.wado".to_string());
        for (package, _) in unacquired {
            host.adopt_acquired(package, acquired.clone());
        }

        assert!(
            host.package_index(&root)
                .resolved
                .contains_key("lib:marker")
        );
        assert!(
            !sibling
                .package_index(&root)
                .resolved
                .contains_key("lib:marker")
        );
    }

    /// A generator compiles through a sibling host, and its failed read is the
    /// build's as much as one the build's own host makes.
    #[test]
    fn a_sibling_s_failed_remote_read_is_reported_by_the_host_it_was_rebased_from() {
        let tmp = tempfile::tempdir().unwrap();
        let host = FilesystemCompilerHost::silent(tmp.path().join("a"));
        let sibling = host.rebased(tmp.path().join("b"));

        let loaded = current_thread_runtime().block_on(sibling.load_remote(
            "http://127.0.0.1:1/missing.wado",
            None,
            None,
        ));

        assert!(loaded.is_err());
        assert_eq!(host.walk_failures().len(), 1);
    }
}
