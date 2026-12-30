//! Per-thread snapshots of a compile's dependency packages and of the stdlib
//! modules it imports beyond the prelude's closure, seeded from the stdlib
//! snapshot ([`crate::stdlib_snapshot`]) and served the same way: a compile
//! whose such modules are the ones a snapshot was built over, parsed alike and
//! including the same files, skips elaborating them.
//!
//! A compile reports nothing in that code but errors, and a snapshot
//! is built only from code that has none, so serving one hides nothing. A build
//! that fails is not used, and the compile reports what it finds.

use std::cell::{Cell, RefCell};
use std::mem::DropGuard;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use sha2::{Digest, Sha256};

use crate::Lints;
use crate::ast::{AstIdSpace, Item, declares_extern_handle};
use crate::body_checks::check_bodies;
use crate::compiler_host::{
    CompilerHost, DependencyIndex, Diagnostic, ErasedHost, GeneratorRequest, GeneratorResponse,
    GeneratorRunnerError, LogLevel, ModuleDir, ProbeRequest, Severity, SourceError, SourceReader,
};
use crate::compiler_trace;
use crate::elaborator::liveness::LivenessScope;
use crate::hashmap::{IndexMap, IndexSet};
use crate::loader::{LoadResult, ModuleLoader};
use crate::logger::Logger;
use crate::module_path::entry_dir_of;
use crate::module_source::ModuleSource;
use crate::name::synthesized_module_path;
use crate::remote::Integrity;
use crate::semantics::{Semantics, semantics_with_logger};
use crate::stdlib_snapshot::{
    get_or_init_snapshot, is_snapshot_kind, reparsed_snapshot_module, snapshot_sources,
};

/// The modules a snapshot serves, in a fixed order.
type Key = Vec<KeyedModule>;

/// A module and all that its elaboration read of it.
#[derive(PartialEq, Eq)]
struct KeyedModule {
    source: ModuleSource,
    /// What the output and the diagnostics call it. Two packages may name one
    /// `source` differently.
    name: String,
    parse: AstIdSpace,
    /// What its imports resolved to.
    imports: Vec<ModuleSource>,
    /// The SHA-256 of each file it includes, in the order its parse names
    /// them.
    included: Vec<[u8; 32]>,
}

/// What this thread knows of one set of modules it compiled over.
enum Slot {
    /// One compile over them, which builds nothing: a snapshot pays only when a
    /// second compile reuses it, and a one-shot `wado compile` never does.
    Seen,
    /// The snapshot of them, or `None` where none can serve them, so the same
    /// parses do not build again.
    Built(Option<Rc<Semantics>>),
}

/// How many sets of modules a thread remembers. One package's programs import
/// a few sets of stdlib modules between them, and each snapshot held costs
/// memory on every compiling thread.
const REMEMBERED: usize = 4;

thread_local! {
    /// The sets last compiled over, the latest last.
    static SNAPSHOTS: RefCell<Vec<(Key, Slot)>> = const { RefCell::new(Vec::new()) };
    /// Set while [`build`] runs.
    static BUILDING: Cell<bool> = const { Cell::new(false) };
}

/// True while a dependency snapshot builds. Like the stdlib's, it serves every
/// later program, so nothing built under it may be narrowed to what its
/// synthetic entry reaches.
pub(crate) fn is_building() -> bool {
    BUILDING.with(Cell::get)
}

/// The snapshot of the modules [`key_of`] names in `load`, built on the second
/// compile of them this thread remembers. `None` where `load` has none, or
/// where no snapshot can serve them.
pub(crate) async fn dependency_snapshot(
    load: &LoadResult,
    host: &ErasedHost<'_>,
) -> Option<Rc<Semantics>> {
    let key = key_of(load);
    if key.is_empty() {
        return None;
    }
    if let Some(unservable) = key.iter().find(|module| !servable(load, &module.source)) {
        compiler_trace!("dependency_snapshot", "cannot serve {}", unservable.name);
        return None;
    }
    let remembered = SNAPSHOTS.with_borrow_mut(|sets| {
        let at = sets.iter().position(|(set, _)| *set == key)?;
        Some(sets.remove(at).1)
    });
    let (slot, snapshot) = match remembered {
        Some(Slot::Built(snapshot)) => (Slot::Built(snapshot.clone()), snapshot),
        Some(Slot::Seen) => {
            // Built where the compile reads them, it serves the compile unless
            // a module came back as another parse, as one decoded per compile does.
            let snapshot = build(load, host, &key)
                .await
                .filter(|snapshot| reparsed_snapshot_module(snapshot, &load.modules).is_none())
                .map(Rc::new);
            compiler_trace!(
                "dependency_snapshot",
                "{} over {} modules",
                if snapshot.is_some() {
                    "built"
                } else {
                    "refused"
                },
                key.len()
            );
            (Slot::Built(snapshot.clone()), snapshot)
        }
        None => (Slot::Seen, None),
    };
    SNAPSHOTS.with_borrow_mut(|sets| {
        if sets.len() == REMEMBERED {
            sets.remove(0);
        }
        sets.push((key, slot));
    });
    snapshot
}

/// The modules of `load` a program neither wrote nor could change, and what
/// they reach: its dependencies' modules, and the stdlib's outside `stdlib`,
/// which the stdlib snapshot serves.
fn second_layer<'l>(
    load: &'l LoadResult,
    stdlib: &IndexSet<ModuleSource>,
) -> IndexSet<&'l ModuleSource> {
    let mut reached: IndexSet<&ModuleSource> = load
        .modules
        .keys()
        .filter(|source| {
            matches!(source, ModuleSource::Dependency { .. })
                || ((source.is_core() || source.is_binding()) && !stdlib.contains(*source))
        })
        .collect();
    let mut next = 0;
    while let Some(source) = reached.get_index(next) {
        next += 1;
        let imported = load.imports.get(*source).map_or(&[][..], Vec::as_slice);
        reached.extend(imported.iter().filter(|target| !stdlib.contains(*target)));
    }
    reached
}

/// Put `load`'s modules in the order the layers of an index hold them: what
/// `stdlib` serves, then the dependencies by name, then the program's own as
/// loaded. An index over a snapshot is walked from the bottom layer, so a walk
/// goes the same way whichever snapshots serve the compile.
pub(crate) fn order_by_layer(load: &mut LoadResult, stdlib: &Semantics) {
    #[derive(PartialEq, Eq, PartialOrd, Ord)]
    enum Place {
        Stdlib(usize),
        Dependency(String),
        Own(usize),
    }
    let served = snapshot_sources(stdlib);
    let second = second_layer(load, &served);
    let mut places: IndexMap<ModuleSource, Place> = (load.modules.keys().enumerate())
        .map(|(loaded, source)| {
            let place = if served.contains(source) {
                let at = stdlib.modules.get_index_of(source);
                Place::Stdlib(at.expect("a snapshot holds the modules it serves"))
            } else if second.contains(source) {
                Place::Dependency(source.to_string())
            } else {
                Place::Own(loaded)
            };
            (source.clone(), place)
        })
        .collect();
    load.modules
        .sort_by_cached_key(|source, _| places.swap_remove(source));
}

/// [`second_layer`] of `load` as a snapshot of it is found, ordered by name.
fn key_of(load: &LoadResult) -> Key {
    let stdlib = get_or_init_snapshot(None, None)
        .expect("no compile picks a dependency snapshot while the stdlib's builds");
    let reached = second_layer(load, &snapshot_sources(&stdlib));
    let mut key: Key = reached
        .into_iter()
        .map(|source| {
            let module = &load.modules[source];
            let name = source.to_string();
            KeyedModule {
                source: source.clone(),
                parse: module.ast_id_space(),
                imports: load.imports.get(source).cloned().unwrap_or_default(),
                included: (module.include_paths().keys())
                    .map(|path| &load.included_files[&[name.clone(), path.clone()]])
                    .map(|bytes| Sha256::digest(bytes).into())
                    .collect(),
                name,
            }
        })
        .collect();
    key.sort_by(|a, b| a.name.cmp(&b.name));
    key
}

/// Whether a snapshot can serve `source`: a module whose parse a later compile
/// takes again, declaring no resource a program could extend, since `extends`
/// validation reads the parent's methods from a pass a served module skips. A
/// module of the entry's own package is the compile's to judge for dead code.
fn servable(load: &LoadResult, source: &ModuleSource) -> bool {
    let module = &load.modules[source];
    is_snapshot_kind(source)
        && !source.is_entry_package()
        && !module
            .items
            .iter()
            .any(|item| matches!(item, Item::Resource(decl) if declares_extern_handle(&decl.attrs)))
}

/// Load the modules `key` names from an empty entry beside `load`'s, so they
/// resolve as `load`'s did, and elaborate them on the stdlib snapshot. `None`
/// where they load other modules or parses, or report an error.
async fn build(load: &LoadResult, host: &ErasedHost<'_>, key: &Key) -> Option<Semantics> {
    let build_host = BuildHost {
        host,
        failed: AtomicBool::new(false),
    };
    let host = ErasedHost::new(&build_host);
    let dir = entry_dir_of(Some(&load.entry_module_source));
    let entry = synthesized_module_path(&dir, "dependencies");
    let roots = key.iter().map(|module| module.source.clone()).collect();
    let loaded = ModuleLoader::new(&host, LogLevel::Off)
        .with_invocations(load.invocations.clone())
        .with_roots(roots)
        .load_all("", Some(&entry))
        .await
        .ok()?;
    if key_of(&loaded) != *key {
        return None;
    }
    BUILDING.with(|building| building.set(true));
    let _guard = DropGuard::new((), |()| BUILDING.with(|building| building.set(false)));
    let logger = Logger::new(&host, LogLevel::Error);
    let mut semantics = semantics_with_logger(
        loaded,
        &logger,
        None,
        None,
        &LivenessScope::Compilation,
        None,
        &IndexSet::default(),
    );
    if !semantics.is_complete() || build_host.failed.load(Ordering::Relaxed) {
        return None;
    }
    // A compile seeded from the snapshot skips its modules in these checks.
    let found = check_bodies(&semantics, None, Lints::Off, &logger);
    if !found.errors.is_empty() {
        return None;
    }
    semantics.record_checked(found);
    Some(semantics)
}

/// The compile's host, for a snapshot build: it reads what the compile reads,
/// and keeps the diagnostics, which are the compile's to report.
struct BuildHost<'a> {
    host: &'a ErasedHost<'a>,
    failed: AtomicBool,
}

#[deny(clippy::missing_trait_methods)]
impl CompilerHost for BuildHost<'_> {
    fn load_source(&self, path: &str) -> impl Future<Output = Result<Vec<u8>, SourceError>> + Send {
        self.host.load_source(path)
    }

    fn source_exists(&self, path: &str) -> impl Future<Output = bool> + Send {
        self.host.source_exists(path)
    }

    fn open_source(
        &self,
        path: &str,
        integrity: Option<Integrity>,
    ) -> impl Future<Output = Result<Arc<dyn SourceReader>, SourceError>> + Send {
        self.host.open_source(path, integrity)
    }

    fn load_source_prefix(
        &self,
        path: &str,
        extent: Option<u64>,
    ) -> impl Future<Output = Result<Vec<u8>, SourceError>> + Send {
        self.host.load_source_prefix(path, extent)
    }

    fn load_remote(
        &self,
        url: &str,
        extent: Option<u64>,
        integrity: Option<Integrity>,
    ) -> impl Future<Output = Result<Vec<u8>, SourceError>> + Send {
        self.host.load_remote(url, extent, integrity)
    }

    fn load_file(
        &self,
        path: &str,
        extent: Option<u64>,
        integrity: Option<Integrity>,
    ) -> impl Future<Output = Result<Vec<u8>, SourceError>> + Send {
        self.host.load_file(path, extent, integrity)
    }

    fn emit_diagnostic(&self, diagnostic: Diagnostic) {
        if matches!(diagnostic.severity, Severity::Fatal | Severity::Error) {
            self.failed.store(true, Ordering::Relaxed);
        }
    }

    fn phase_starting(&self) {
        self.host.phase_starting();
    }

    fn save_internal_artifact(&self, file_stem: &str, bytes: &[u8]) -> Option<String> {
        self.host.save_internal_artifact(file_stem, bytes)
    }

    fn run_generator(
        &self,
        component_wasm: &[u8],
        request: GeneratorRequest,
    ) -> impl Future<Output = Result<GeneratorResponse, GeneratorRunnerError>> + Send {
        self.host.run_generator(component_wasm, request)
    }

    fn probe_generator(
        &self,
        component_wasm: &[u8],
        request: &ProbeRequest,
    ) -> impl Future<Output = Result<Vec<Option<u64>>, GeneratorRunnerError>> + Send {
        self.host.probe_generator(component_wasm, request)
    }

    fn dependency_index(&self) -> DependencyIndex {
        self.host.dependency_index()
    }

    fn serves_core(&self) -> bool {
        self.host.serves_core()
    }

    fn module_dir(&self, path: &str) -> ModuleDir {
        self.host.module_dir(path)
    }

    fn package_index(&self, root: &str) -> DependencyIndex {
        self.host.package_index(root)
    }

    fn unpackaged_index(&self) -> DependencyIndex {
        self.host.unpackaged_index()
    }

    fn env_var(&self, name: &str) -> Option<String> {
        self.host.env_var(name)
    }

    fn stdlib_module_read(&self, import_path: &str) {
        self.host.stdlib_module_read(import_path);
    }
}
