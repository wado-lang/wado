//! A filesystem `CompilerHost` that answers from stubs what a real host would
//! ask its environment, for compiling the e2e fixtures outside `wado`.

use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};

use indexmap::IndexMap;
use sha2::{Digest, Sha256};
use wado_compiler::kiln::GENERATOR_WORLD_FQ;
use wado_compiler::remote::{Integrity, is_remote};
#[cfg(not(feature = "dist"))]
use wado_compiler::stdlib::{DEV_STDLIB_ROOT, installed_dev_stdlib, module_file};
use wado_compiler::{
    CompilerHost, DependencyIndex, Diagnostic, GeneratorRequest, GeneratorResponse,
    GeneratorRunnerError, ModuleDir, PackageDir, ProbeRequest, SourceError, SourceReader,
};
use wado_lsp::FilesystemCompilerHost;
use wado_lsp::host::dependency_key;
use wado_lsp::host::discovery::{
    Disk, nearest_manifest_dir, normalize_path, resolve_member_manifest, slash_separated,
};
use wado_manifest::{DependencySource, MANIFEST_FILENAME, Manifest};

use crate::fingerprint::Input;
use crate::kiln::component_cache::ComponentCache;
use crate::kiln::runtime::{generate_for, probe_for};
use crate::read_log::{ReadLog, file_input, read_key};

/// What a [`StubHost`] answers in place of the environment.
#[derive(Debug, Default, Clone)]
pub struct HostStubs {
    /// The compile-time environment `#[param(from_env = ...)]` reads.
    pub env: IndexMap<String, String>,
    /// The `[dependencies]` a `use ... from "<key>"` binds to: key → the
    /// dependency's `[package].lib` path, relative to the host's base.
    pub dependencies: IndexMap<String, String>,
    /// The directories, relative to the host's base, that stand where a
    /// `wado.toml` would.
    pub package_roots: Vec<String>,
    /// The `[build-dependencies]` a clause's `module: "lib:name"` names: the
    /// nickname → the generator's `.wado` file, relative to the host's base.
    pub build_dependencies: IndexMap<String, String>,
    /// What each URL serves: the URL → a file, relative to the host's base.
    pub remote: IndexMap<String, String>,
}

/// A [`FilesystemCompilerHost`] that answers the dependency index and the
/// environment from [`HostStubs`] rather than from `wado.toml` and the process,
/// and runs Kiln generators as `wado` does.
#[derive(Debug)]
pub struct StubHost {
    filesystem: FilesystemCompilerHost,
    stubs: HostStubs,
    packages: Packages,
    /// What a compile on this host reads, where a caller asked.
    reads: Option<Arc<ReadLog>>,
}

/// Where a [`StubHost`] learns which package a module is in and what it
/// depends on.
#[derive(Debug, Clone, Copy)]
enum Packages {
    /// From [`HostStubs`], as a fixture states them.
    Stubbed,
    /// From the `wado.toml` files on disk, as `wado` reads them.
    Manifests,
}

/// The generator components every [`StubHost`] shares, so a run of many
/// fixtures compiles each generator once.
static GENERATORS: LazyLock<ComponentCache> = LazyLock::new(ComponentCache::default);

impl StubHost {
    /// A host loading sources relative to `base_path`, with nothing stubbed.
    #[must_use]
    pub fn new(base_path: PathBuf) -> Self {
        wado_lsp::install_stderr_trace_sink();
        Self {
            filesystem: FilesystemCompilerHost::new(base_path),
            stubs: HostStubs::default(),
            packages: Packages::Stubbed,
            reads: None,
        }
    }

    /// This host, recording in `reads` what a compile reads through it. The
    /// package files a host [reading manifests](Self::reading_manifests)
    /// consults go unrecorded, so only a stubbed one takes a log.
    #[must_use]
    pub fn recording(mut self, reads: Arc<ReadLog>) -> Self {
        assert!(
            !self.reads_manifests(),
            "a host reading manifests records no package file"
        );
        self.reads = Some(reads);
        self
    }

    /// A host loading sources relative to `base_path` whose packages are the
    /// `wado.toml` files on disk. The nearest one's path `[build-dependencies]`
    /// name the generators its clauses may run, each by its package's
    /// `[world]."core:kiln/generator"` entry.
    ///
    /// # Panics
    ///
    /// When that manifest does not parse, or a path build dependency declares no
    /// generator: the caller chose this tree as a package.
    #[must_use]
    pub fn reading_manifests(base_path: PathBuf) -> Self {
        let package_dir = base_path.clone();
        Self::reading_manifests_of(base_path, &package_dir)
    }

    /// [`Self::reading_manifests`], with the generators the manifest nearest
    /// `package_dir` declares.
    fn reading_manifests_of(base_path: PathBuf, package_dir: &Path) -> Self {
        Self {
            stubs: HostStubs {
                build_dependencies: manifest_generators(package_dir, &base_path),
                ..HostStubs::default()
            },
            packages: Packages::Manifests,
            ..Self::new(base_path)
        }
    }

    /// This host, answering from `stubs` what a real host would ask its
    /// environment.
    #[must_use]
    pub fn with_stubs(mut self, stubs: HostStubs) -> Self {
        self.stubs = stubs;
        self
    }

    /// What this host answers in place of the environment.
    #[must_use]
    pub fn stubs(&self) -> &HostStubs {
        &self.stubs
    }

    /// Whether the `wado.toml` files on disk say which package a module is in.
    #[must_use]
    pub fn reads_manifests(&self) -> bool {
        matches!(self.packages, Packages::Manifests)
    }

    /// The host the clauses of the generator in `generator_dir` run on, loading
    /// sources relative to `base_path`. A stubbed host keeps its stubs; one
    /// reading manifests resolves the clauses' nicknames through the
    /// generator's own package, as `wado` does.
    #[must_use]
    pub fn for_generator_clauses(&self, base_path: PathBuf, generator_dir: &Path) -> Self {
        match self.packages {
            Packages::Stubbed => Self::new(base_path).with_stubs(self.stubs.clone()),
            Packages::Manifests => Self::reading_manifests_of(base_path, generator_dir),
        }
    }

    /// The host a generator at `base_path` compiles on. A fixture's stubs are
    /// the fixture's, not the generator's, so a stubbed host passes none on; a
    /// package's generator compiles in its own package.
    #[must_use]
    pub fn for_generator(&self, base_path: PathBuf) -> Self {
        match self.packages {
            Packages::Stubbed => Self::new(base_path),
            Packages::Manifests => Self::reading_manifests(base_path),
        }
    }

    /// The diagnostics emitted since this host was created.
    #[must_use]
    pub fn diagnostics(&self) -> Vec<Diagnostic> {
        self.filesystem.diagnostics()
    }

    /// The file `path` names: itself, or the one stubbed for a URL.
    fn local<'p>(&'p self, path: &'p str) -> Result<&'p str, SourceError> {
        if !is_remote(path) {
            return Ok(path);
        }
        self.stubs
            .remote
            .get(path)
            .map(String::as_str)
            .ok_or_else(|| SourceError::NotFound {
                path: path.to_string(),
            })
    }

    /// Record that loading `path`, or its first `extent` bytes, answered
    /// `loaded`. A missing file changes the outcome once it appears, and any
    /// other failure is no file's to vouch for.
    fn record_load(&self, path: &str, extent: Option<u64>, loaded: Result<&[u8], &SourceError>) {
        let Some(reads) = &self.reads else {
            return;
        };
        let key = read_key(&self.filesystem.file(path));
        match loaded {
            Ok(bytes) => {
                let hash = Sha256::digest(bytes).into();
                reads.record(Input::hashed(key, extent, Some(hash)));
            }
            Err(SourceError::NotFound { .. }) => reads.record(Input::of(key, None)),
            Err(
                SourceError::IoError { .. }
                | SourceError::NetworkError { .. }
                | SourceError::IntegrityMismatch(_)
                | SourceError::Unpinned { .. },
            ) => reads.untrack(),
        }
    }

    /// Record that a generator ran, or may have: what it and its own compile
    /// read is on hosts that record nothing.
    pub(crate) fn untrack_reads(&self) {
        if let Some(reads) = &self.reads {
            reads.untrack();
        }
    }
}

impl CompilerHost for StubHost {
    async fn load_source(&self, path: &str) -> Result<Vec<u8>, SourceError> {
        let loaded = self.filesystem.load_source(path).await;
        self.record_load(path, None, loaded.as_deref());
        loaded
    }

    async fn source_exists(&self, path: &str) -> bool {
        let exists = self.filesystem.source_exists(path).await;
        // A present file is recorded whole, since the compile may never read it.
        if let Some(reads) = &self.reads {
            if exists {
                let loaded = self.filesystem.load_source(path).await;
                self.record_load(path, None, loaded.as_deref());
            } else {
                reads.record(file_input(&self.filesystem.file(path), None));
            }
        }
        exists
    }

    async fn open_source(
        &self,
        path: &str,
        integrity: Option<Integrity>,
    ) -> Result<Arc<dyn SourceReader>, SourceError> {
        let path = self.local(path)?;
        let opened = self.filesystem.open_source(path, integrity).await;
        // The part of the file a compile depends on is loaded again.
        if let Err(e) = &opened {
            self.record_load(path, None, Err(e));
        }
        opened
    }

    async fn load_source_prefix(
        &self,
        path: &str,
        extent: Option<u64>,
    ) -> Result<Vec<u8>, SourceError> {
        let path = self.local(path)?;
        let loaded = self.filesystem.load_source_prefix(path, extent).await;
        self.record_load(path, extent, loaded.as_deref());
        loaded
    }

    fn emit_diagnostic(&self, diagnostic: Diagnostic) {
        assert_diagnostic_is_attributed(&diagnostic);
        self.filesystem.collect_diagnostic(diagnostic);
    }

    fn env_var(&self, name: &str) -> Option<String> {
        self.stubs.env.get(name).cloned()
    }

    fn stdlib_module_read(&self, import_path: &str) {
        self.filesystem.stdlib_module_read(import_path);
        if let Some(reads) = &self.reads {
            record_stdlib_module(reads, import_path);
        }
    }

    /// In the nearest stubbed root above the module, compared lexically: a
    /// fixture directory holds no symlink. A stubbed package has no
    /// `[package]`.
    fn module_dir(&self, path: &str) -> ModuleDir {
        if let Packages::Manifests = self.packages {
            return self.filesystem.module_dir(path);
        }
        let base = self.filesystem.base_path();
        let file = normalize_path(&base.join(path));
        let dir = file.parent().expect("a module path names a file");
        let package = self
            .stubs
            .package_roots
            .iter()
            .map(|root| (root, normalize_path(&base.join(root))))
            .filter(|(_, abs)| dir.starts_with(abs))
            .max_by_key(|(_, abs)| abs.components().count())
            .map(|(root, abs)| PackageDir {
                root: root.clone(),
                coordinate: None,
                dir: slash_separated(dir.strip_prefix(abs).expect("filtered on the prefix")),
            });
        ModuleDir {
            package,
            ..ModuleDir::unpackaged(path)
        }
    }

    /// A stubbed package declares no dependencies of its own.
    fn package_index(&self, root: &str) -> DependencyIndex {
        match self.packages {
            Packages::Stubbed => DependencyIndex::default(),
            Packages::Manifests => self.filesystem.package_index(root),
        }
    }

    fn unpackaged_index(&self) -> DependencyIndex {
        self.filesystem.unpackaged_index()
    }

    fn dependency_index(&self) -> DependencyIndex {
        if let Packages::Manifests = self.packages {
            return self.filesystem.dependency_index();
        }
        let mut index = DependencyIndex::default();
        for (name, lib) in &self.stubs.dependencies {
            index.resolved.insert(name.clone(), lib.clone());
            index
                .packages
                .insert(lib.clone(), DependencyIndex::default());
        }
        index
    }

    async fn run_generator(
        &self,
        component_wasm: &[u8],
        request: GeneratorRequest,
    ) -> Result<GeneratorResponse, GeneratorRunnerError> {
        let (engine, component) = GENERATORS.get_or_compile(component_wasm)?;
        generate_for(self, &engine, &component, request).await
    }

    async fn probe_generator(
        &self,
        component_wasm: &[u8],
        request: &ProbeRequest,
    ) -> Result<Vec<Option<u64>>, GeneratorRunnerError> {
        let (engine, component) = GENERATORS.get_or_compile(component_wasm)?;
        probe_for(self, &engine, &component, request).await
    }
}

/// Record the file the stdlib module `import_path` was compiled from, as this
/// process installed it.
#[cfg(not(feature = "dist"))]
fn record_stdlib_module(reads: &ReadLog, import_path: &str) {
    /// Each installed file, by its path under `lib/`.
    static INSTALLED: LazyLock<IndexMap<&'static str, Input>> = LazyLock::new(|| {
        let root = Path::new(DEV_STDLIB_ROOT);
        installed_dev_stdlib()
            .into_iter()
            .map(|(file, source)| (file, file_input(&root.join(file), Some(source.as_bytes()))))
            .collect()
    });
    let file =
        module_file(import_path).unwrap_or_else(|| panic!("{import_path} is no stdlib module"));
    reads.record(INSTALLED[file].clone());
}

/// A `dist` build embeds the stdlib, so its binary stands for the module.
#[cfg(feature = "dist")]
fn record_stdlib_module(_reads: &ReadLog, _import_path: &str) {}

/// A located diagnostic names the file it is in — what a per-document consumer
/// selects on, and without which the LSP drops it. Checked at the host, so the
/// whole fixture corpus enforces it. A span-less diagnostic is about the
/// compilation rather than a place in it, and is exempt.
fn assert_diagnostic_is_attributed(diagnostic: &Diagnostic) {
    if let Some(span) = diagnostic.span.as_ref() {
        assert!(
            !span.file.is_empty(),
            "diagnostic carries a span but no file: {} ({:?}) at {}:{}\n\
             emit it through `Elaborator::emit` / `Logger::error_in`, not `Logger::error`",
            diagnostic.message,
            diagnostic.code,
            span.line,
            span.column,
        );
    }
}

/// The generator each path `[build-dependencies]` entry of the manifest
/// nearest `dir` names, keyed by its nickname, as a path relative to `base`.
/// No manifest above `dir` names none.
fn manifest_generators(dir: &Path, base: &Path) -> IndexMap<String, String> {
    let Some(dir) = nearest_manifest_dir(dir, &Disk) else {
        return IndexMap::new();
    };
    let manifest = read_manifest(&dir);
    manifest
        .build_dependencies
        .iter()
        .filter_map(|(nickname, dependency)| match &dependency.source {
            DependencySource::Path { path, .. } => Some((nickname, dependency, dir.join(path))),
            DependencySource::Git { .. }
            | DependencySource::Registry { .. }
            | DependencySource::Workspace => None,
        })
        .map(|(nickname, dependency, root)| {
            let generator = read_manifest(&root);
            wado_manifest::dependency::check_source_package(
                nickname,
                Some(&dependency.source),
                generator.package.as_ref(),
            )
            .unwrap_or_else(|reason| panic!("{}: {reason}", dir.display()));
            let entry = generator
                .world_entry(GENERATOR_WORLD_FQ)
                .unwrap_or_else(|| {
                    panic!(
                        "{} declares no `{GENERATOR_WORLD_FQ}` world",
                        root.display()
                    )
                })
                .to_string();
            (nickname.clone(), dependency_key(&root.join(entry), base))
        })
        .collect()
}

fn read_manifest(dir: &Path) -> Manifest {
    let path = dir.join(MANIFEST_FILENAME);
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
    resolve_member_manifest(dir, &text, &Disk)
        .unwrap_or_else(|e| panic!("{} does not parse: {e}", path.display()))
}

#[cfg(all(test, not(feature = "dist")))]
mod tests {
    use wado_compiler::{CompilerOptions, compile_with_options};

    use super::*;
    use crate::sync::current_thread_runtime;

    #[test]
    fn a_stdlib_module_is_recorded_as_the_file_it_is_read_from() {
        let reads = Arc::new(ReadLog::default());
        let host = StubHost::new(PathBuf::new()).recording(Arc::clone(&reads));
        host.stdlib_module_read("core:json");
        let file = Path::new(DEV_STDLIB_ROOT).join("core/json.wado");
        let source = std::fs::read(&file).unwrap();
        assert_eq!(reads.reads(), Some(vec![file_input(&file, Some(&source))]));
    }

    /// The interface registry reads every binding, `use`d or not.
    #[test]
    fn a_compile_records_the_bindings_it_does_not_import() {
        let reads = Arc::new(ReadLog::default());
        let host = StubHost::new(PathBuf::new()).recording(Arc::clone(&reads));
        current_thread_runtime()
            .block_on(compile_with_options(
                "export fn run() {}\n",
                &host,
                Some("entry.wado"),
                CompilerOptions::default(),
            ))
            .expect("compiles");
        let worlds = Path::new(DEV_STDLIB_ROOT).join("wasi/http/worlds.wado");
        let worlds = file_input(&worlds, Some(&std::fs::read(&worlds).unwrap()));
        assert!(reads.reads().expect("tracked").contains(&worlds));
    }

    /// The asset fails the load after the loader took the module.
    #[test]
    fn a_stdlib_module_a_failed_load_took_is_recorded() {
        let dir = tempfile::tempdir().unwrap();
        let source = r#"use { println } from "core:cli";
use { two } from "./absent.wat" with { type: "wat" };
"#;
        let reads = Arc::new(ReadLog::default());
        let host = StubHost::new(dir.path().to_path_buf()).recording(Arc::clone(&reads));
        let compiled = current_thread_runtime().block_on(compile_with_options(
            source,
            &host,
            Some("entry.wado"),
            CompilerOptions::default(),
        ));
        assert!(compiled.is_err());
        let cli = Path::new(DEV_STDLIB_ROOT).join("core/cli.wado");
        let cli = file_input(&cli, Some(&std::fs::read(&cli).unwrap()));
        assert!(reads.reads().expect("tracked").contains(&cli));
    }
}
