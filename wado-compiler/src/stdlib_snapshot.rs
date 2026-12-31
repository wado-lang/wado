//! Per-thread snapshot of the stdlib closure's post-`semantics_with_logger`
//! state, so each compile seeds from it instead of re-running loader → analyze →
//! elaborate over the same stdlib AST. Thread-local because [`Semantics`] is
//! `!Send`, and built over an empty entry source so the loader yields the real
//! closure.

use std::cell::{Cell, OnceCell, RefCell};
use std::fmt::Write as _;
use std::future::Future;
use std::mem::DropGuard;
use std::pin::pin;
use std::rc::Rc;
use std::sync::{Arc, OnceLock};
use std::task::{Context, Poll, Waker};

use crate::Lints;
use crate::analyze::Analyzer;
use crate::ast;
use crate::body_checks::check_bodies;
use crate::cm_type_decls::CmTypeDecls;
use crate::compiler_host::{
    CompilerHost, DependencyIndex, Diagnostic, ErasedHost, GeneratorRequest, GeneratorResponse,
    GeneratorRunnerError, LogLevel, ModuleDir, SourceError,
};
use crate::coverage::CoverageScope;
use crate::defs::{DefId, DefKind, DefTable};
use crate::dependency_snapshot;
use crate::elaborator::liveness::LivenessScope;
use crate::hashmap::{IndexMap, IndexSet};
use crate::loader::{ModuleLoader, cached_stdlib_module, is_bundled_wasm_asset, stdlib_cache_key};
use crate::logger::Logger;
use crate::module_source::ModuleSource;
use crate::name::global_init_function;
use crate::pgo::{Applied, Profile, Reading};
use crate::resolve::Resolutions;
use crate::semantics::{Semantics, semantics_with_logger};
use crate::stdlib;
use crate::tir::{FunctionKind, TirFunction, TirGlobal, TirModule};
use crate::type_table::TypeTable;

thread_local! {
    static SNAPSHOT: OnceCell<Rc<Semantics>> = const { OnceCell::new() };
    /// The snapshot a compile measuring the stdlib seeds from, its stdlib
    /// reified with probes.
    static PROBED_SNAPSHOT: OnceCell<Rc<Semantics>> = const { OnceCell::new() };
    /// The snapshot a compile applying a profile to the stdlib seeds from,
    /// keyed by what it measures and the profile's stdlib part. One at a time:
    /// a thread compiles one package's programs in turn.
    static PROFILED_SNAPSHOT: RefCell<Option<(ProfiledKey, Rc<Semantics>)>> =
        const { RefCell::new(None) };
    /// Re-entry guard for [`get_or_init_snapshot`].  Set to `true`
    /// while [`build_snapshot`] is running.  The synthetic snapshot
    /// build calls through `semantics_with_logger` (which itself looks up
    /// the snapshot) so we must report "no snapshot yet" to the inner
    /// invocation rather than try to enter the `OnceCell` initialiser
    /// recursively — `OnceCell::get_or_init` panics on re-entry.
    static BUILDING: Cell<bool> = const { Cell::new(false) };
}

/// True while [`build_snapshot`] runs. The cache it produces is consumed by
/// every later compile, so nothing built under it may be narrowed to what the
/// synthetic empty entry happens to reach.
pub(crate) fn is_building() -> bool {
    BUILDING.with(Cell::get)
}

/// What a profiled snapshot was built for: the coverage it measures the
/// stdlib with, the stdlib part of the profile it applied, and how it read the
/// counts, against the hot line of the whole profile.
type ProfiledKey = (Option<CoverageScope>, Profile, Reading);

/// Return the current thread's stdlib [`Semantics`] snapshot for a compile
/// measuring `coverage` and applying `profile`, building it on first call by
/// driving the loader and [`semantics_with_logger`] over an empty entry
/// source. [`None`] under [`build_snapshot`] itself, where reading the
/// still-being-built cache would re-enter the `OnceCell` initialiser.
///
/// # Panics
/// If the stdlib closure fails to load or analyze — a build-time inconsistency
/// in the shipped stdlib, which is not recoverable.
pub(crate) fn get_or_init_snapshot(
    coverage: Option<CoverageScope>,
    profile: Option<Applied<'_>>,
) -> Option<Rc<Semantics>> {
    if is_building() {
        return None;
    }
    let probed = coverage.filter(|scope| scope.stdlib);
    let key = profile
        .map(|applied| (applied.profile.stdlib_part(), applied.reading))
        .filter(|(part, _)| !part.is_empty())
        .map(|(part, reading)| (probed, part, reading));
    if let Some(key) = key {
        return Some(PROFILED_SNAPSHOT.with(|cell| {
            if let Some((built, snap)) = &*cell.borrow()
                && *built == key
            {
                return snap.clone();
            }
            let applied = Applied {
                profile: &key.1,
                reading: key.2,
            };
            let snap = Rc::new(build_guarded(probed, Some(applied)));
            *cell.borrow_mut() = Some((key, snap.clone()));
            snap
        }));
    }
    let slot = if probed.is_some() {
        &PROBED_SNAPSHOT
    } else {
        &SNAPSHOT
    };
    Some(slot.with(|cell| {
        cell.get_or_init(|| Rc::new(build_guarded(probed, None)))
            .clone()
    }))
}

/// [`build_snapshot`] with [`BUILDING`] set while it runs.
fn build_guarded(coverage: Option<CoverageScope>, profile: Option<Applied<'_>>) -> Semantics {
    // Drop guard so the flag is cleared even if `build_snapshot` panics —
    // otherwise an upstream `catch_unwind` (test harness, fuzzer) would leave
    // `BUILDING` stuck at `true` for the rest of the thread's lifetime,
    // permanently disabling the cache on that thread.
    BUILDING.with(|c| c.set(true));
    let _guard = DropGuard::new((), |()| BUILDING.with(|c| c.set(false)));
    build_snapshot(coverage, profile)
}

/// Build the current thread's snapshot for compiles measuring `coverage` now,
/// ahead of the first `semantics_with_logger` call.  Intended for parallel
/// batch drivers (e.g. `wado test`) to amortise the snapshot build across
/// worker threads before any compile work is scheduled, instead of paying the
/// cost on each worker's first compile.
///
/// No-op if the snapshot is already built on this thread, or if
/// called re-entrantly from inside `build_snapshot`.
pub fn prewarm(coverage: Option<CoverageScope>) {
    let _ = get_or_init_snapshot(coverage, None);
}

/// Every name in scope without a `use` in a module that imports the prelude,
/// with what it declares, sorted by name.
///
/// # Panics
/// If called from inside [`build_snapshot`].
pub fn prelude_names() -> Vec<(String, DefKind)> {
    let snap = get_or_init_snapshot(None, None)
        .expect("prelude_names is not called while the snapshot builds");
    let resolutions = snap.resolutions().expect("the stdlib snapshot is complete");
    let defs = resolutions.defs();
    let mut names: Vec<(String, DefKind)> = resolutions
        .prelude_names()
        .map(|(name, def)| (name.to_string(), defs.kind(def)))
        .collect();
    names.sort_by(|a, b| a.0.cmp(&b.0));
    names
}

/// Drive the full loader + `semantics_with_logger` pipeline on an empty
/// entry source.  The loader's implicit-modules pass pulls in
/// `core:prelude` and its transitive closure, matching the stdlib
/// subset every real compile loads. Under `coverage`, the stdlib takes the
/// probes a compile measuring it would, and under `profile` the cold markers a
/// compile applying it would.
fn build_snapshot(coverage: Option<CoverageScope>, profile: Option<Applied<'_>>) -> Semantics {
    let snapshot_host = SnapshotHost::default();
    let host = ErasedHost::new(&snapshot_host);
    let logger = Logger::new(&host, LogLevel::Error);

    // `wado-compiler` has no async runtime dependency (it must compile
    // to `wasm32-unknown-unknown`).  The
    // loader future is driven by hand with a no-op waker: every `await`
    // inside it bottoms out either at a `cached_stdlib_module()` lookup or at
    // `SnapshotHost::load_source` (which returns immediately), so a
    // single poll completes the whole pipeline.  No actual suspension
    // can occur — if `Poll::Pending` ever surfaces it means an
    // unexpected I/O point was introduced into the loader, which is a
    // regression worth catching loudly.
    let load_result = poll_to_completion(async {
        ModuleLoader::new(&host, LogLevel::Off)
            .load_all("", Some("<stdlib-snapshot>"))
            .await
    })
    .expect("stdlib snapshot loader should succeed");

    // The snapshot caches stdlib TIR for batch reuse, so build it.
    let mut sem = semantics_with_logger(
        load_result,
        &logger,
        coverage,
        profile,
        &LivenessScope::Compilation,
        None,
        &IndexSet::default(),
    );
    snapshot_host.assert_clean();
    assert!(
        sem.is_complete(),
        "stdlib snapshot should compute semantics cleanly",
    );
    // Every compile it seeds skips its modules in these checks.
    let found = check_bodies(&sem, None, Lints::Off, &logger);
    assert!(
        found.errors.is_empty(),
        "the stdlib passes the checks every program does: {:?}",
        found.errors
    );
    sem.record_checked(found);
    sem
}

/// Drive a future to completion under the assumption that it never
/// truly suspends.  Used to obtain a synchronous result from the
/// loader/semantics pipeline without introducing an async-runtime
/// dependency in `wado-compiler` (which would break the crate's
/// `wasm32-unknown-unknown` build).
///
/// Panics on `Poll::Pending`: the snapshot's loader/host pair never
/// awaits real I/O, so a pending result indicates a regression in the
/// pipeline (e.g. a tokio-specific await snuck into the loader).
fn poll_to_completion<F: Future>(fut: F) -> F::Output {
    let mut fut = pin!(fut);
    let waker = Waker::noop();
    let mut cx = Context::from_waker(waker);
    match fut.as_mut().poll(&mut cx) {
        Poll::Ready(value) => value,
        Poll::Pending => panic!(
            "stdlib snapshot future yielded Pending; the snapshot pipeline must not perform real I/O"
        ),
    }
}

/// Whether a module of `ms`'s kind can be served from a snapshot: one whose
/// parse a later compile can take again. Of the wasm assets only a bundled one
/// is, the others being decoded per compile. An `EntryPoint` never
/// is, and compares equal to any other whatever its filename, so the check
/// keeps a compile's entry from matching a snapshot's synthetic one.
pub(crate) fn is_snapshot_kind(ms: &ModuleSource) -> bool {
    match ms {
        ModuleSource::Core { .. } | ModuleSource::Binding { .. } => true,
        ModuleSource::Wasm { path, .. } => is_bundled_wasm_asset(path),
        ModuleSource::Dependency { .. }
        | ModuleSource::Redirected { .. }
        | ModuleSource::EntryPoint { .. }
        | ModuleSource::Local { .. }
        | ModuleSource::Remote { .. }
        | ModuleSource::Effect(_) => ms.keeps_parse(),
    }
}

/// The modules `snap` serves: the subset of `snap.tir_modules` of a
/// [`is_snapshot_kind`] kind.
pub(crate) fn snapshot_sources(snap: &Semantics) -> IndexSet<ModuleSource> {
    snap.tir_modules
        .keys()
        .filter(|ms| is_snapshot_kind(ms))
        .cloned()
        .collect()
}

/// The entries of `modules` a check judges: all but those a snapshot serves,
/// whose build checked them.
pub(crate) fn judged_modules<'m>(
    modules: &'m IndexMap<ModuleSource, ast::Module>,
    served: &IndexSet<ModuleSource>,
) -> impl Iterator<Item = (&'m ModuleSource, &'m ast::Module)> {
    modules
        .iter()
        .filter(|(source, _)| !served.contains(*source))
}

/// The first module `snap` cached that `modules` carries as a different parse —
/// the condition the snapshot may seed a compile under, its facts keying on
/// `DefId`s only that parse mints (WEP 2026-08-12 §1).
pub(crate) fn reparsed_snapshot_module<'a>(
    snap: &Semantics,
    modules: &'a IndexMap<ModuleSource, ast::Module>,
) -> Option<&'a ModuleSource> {
    let cached = snapshot_sources(snap);
    modules.iter().find_map(|(ms, module)| {
        let reparsed = cached.contains(ms)
            && snap.space_modules.module_of_space(module.ast_id_space()) != Some(ms);
        reparsed.then_some(ms)
    })
}

/// Who takes a rehydrated module's functions.
pub(crate) enum Rehydrate<'a> {
    /// A program, whose passes mutate them: each is copied, memoised by
    /// pointer identity to keep aliasing within the module. A function the
    /// program cannot reach (`live`, as [`kept_by`] reads it) is dropped, not
    /// copied.
    Owned {
        live: &'a IndexSet<DefId>,
        fn_remap: &'a mut IndexMap<*const RefCell<TirFunction>, Rc<RefCell<TirFunction>>>,
    },
    /// A dependency snapshot building, which serves every later program and
    /// which no pass mutates: it keeps every function, shared with the snapshot
    /// it rehydrates from rather than held twice.
    Shared,
}

/// A cached [`TirModule`] for this compile, its `type_table` repointed.
/// Embedded `TypeId`s stay valid, this compile's table being a seeded clone.
pub(crate) fn rehydrate_tir_module(
    snap_module: &TirModule,
    fresh_type_table: &Rc<RefCell<TypeTable>>,
    rehydrate: Rehydrate<'_>,
) -> TirModule {
    let mut new_module = snap_module.clone();
    new_module.type_table = Rc::clone(fresh_type_table);
    let (live, fn_remap) = match rehydrate {
        Rehydrate::Owned { live, fn_remap } => (live, fn_remap),
        Rehydrate::Shared => {
            assert!(
                dependency_snapshot::is_building(),
                "only a dependency snapshot shares a snapshot's functions"
            );
            return new_module;
        }
    };
    new_module.functions = snap_module
        .functions
        .iter()
        .filter(|rc| kept_by(Some(live), &rc.borrow()))
        .map(|rc| clone_fn_rc(rc, fn_remap))
        .collect();
    prune_globals(&mut new_module, Some(live));
    new_module
}

/// Drop from `module` the globals liveness did not reach, each with the
/// function initializing it. `live` is as [`kept_by`] takes it.
pub(crate) fn prune_globals(module: &mut TirModule, live: Option<&IndexSet<DefId>>) {
    let Some(live) = live else { return };
    let is_live = |global: &TirGlobal| global.def_id.is_none_or(|def| live.contains(&def));
    let dead: IndexSet<String> = (module.globals.extract_if(.., |global| !is_live(global)))
        .map(|global| global_init_function(&global.name))
        .collect();
    (module.functions).retain(|function| !dead.contains(&function.borrow().name));
}

/// Whether the program keeps `f`, given the declarations liveness reached, or
/// every declaration where `live` is `None`, as a snapshot being built does.
/// An `unchecked` twin and a default's holder go with the declaration they
/// were made for, and a trait's copy of a default method, which nothing calls,
/// never stays. Any other synthesized function declares nothing, so nothing in
/// the graph can name it and it is never dropped. Nor is a declaration stating
/// its facts: the graph holds no edge for a call through `builtin::`, nor for
/// one a later phase mints.
pub(crate) fn kept_by(live: Option<&IndexSet<DefId>>, f: &TirFunction) -> bool {
    let declaration = match f.kind {
        FunctionKind::UncheckedTwin { of } | FunctionKind::DefaultHolder { of, .. } => Some(of),
        FunctionKind::TraitDefault { .. } => return false,
        FunctionKind::Regular
        | FunctionKind::ValueCopy { .. }
        | FunctionKind::ContractReport
        | FunctionKind::FnCanonicalDispatch { .. }
        | FunctionKind::Dispatcher { .. } => f.def_id,
    };
    declaration
        .is_none_or(|def| f.declared.is_some() || live.is_none_or(|live| live.contains(&def)))
}

fn clone_fn_rc(
    rc: &Rc<RefCell<TirFunction>>,
    remap: &mut IndexMap<*const RefCell<TirFunction>, Rc<RefCell<TirFunction>>>,
) -> Rc<RefCell<TirFunction>> {
    let key: *const RefCell<TirFunction> = Rc::as_ptr(rc);
    if let Some(existing) = remap.get(&key) {
        return existing.clone();
    }
    let fresh = Rc::new(RefCell::new(rc.borrow().clone()));
    remap.insert(key, fresh.clone());
    fresh
}

/// The bundled CM bindings as the loader serves them, and what each type they
/// sign resolves to. The registry reads every binding whatever a compile loads,
/// so the resolver answers them once over all of them.
pub(crate) struct StdlibBindings {
    pub modules: Vec<(&'static str, ast::Module)>,
    pub type_decls: CmTypeDecls,
    /// The import path of each stdlib module these answers come from: the
    /// bindings and what they import.
    pub read: Vec<String>,
}

pub(crate) fn stdlib_bindings() -> &'static StdlibBindings {
    static BINDINGS: OnceLock<StdlibBindings> = OnceLock::new();
    BINDINGS.get_or_init(resolve_stdlib_bindings)
}

fn resolve_stdlib_bindings() -> StdlibBindings {
    let paths: Vec<&'static str> = stdlib::all_binding_modules()
        .iter()
        .map(|(path, _)| *path)
        .chain(stdlib::wit_core_submodules().map(|(path, _)| path))
        .collect();
    let mut entry = String::new();
    for (i, path) in paths.iter().enumerate() {
        writeln!(entry, "use binding{i} from \"{path}\";").expect("writing to a String");
    }
    let snapshot_host = SnapshotHost::default();
    let host = ErasedHost::new(&snapshot_host);
    let logger = Logger::new(&host, LogLevel::Error);
    let load = poll_to_completion(async {
        ModuleLoader::new(&host, LogLevel::Off)
            .load_all(&entry, Some("<stdlib-bindings>"))
            .await
    })
    .expect("every bundled binding loads");
    let mut analyzer = Analyzer::new(&logger).with_interner(Rc::new(RefCell::new(load.interner)));
    analyzer
        .analyze_loaded_modules(
            &load.modules,
            &load.entry_module_source,
            load.implicit_modules,
        )
        .expect("every bundled binding analyzes");
    snapshot_host.assert_clean();
    let symbols = analyzer.into_symbols();
    let defs = Arc::new(DefTable::build(&load.modules, &symbols));
    let resolutions = Resolutions::build(&load.modules, &symbols, defs);
    let modules: Vec<(&'static str, ast::Module)> = paths
        .into_iter()
        .map(|path| {
            let module = cached_stdlib_module(path).expect("a bundled binding is cached");
            (path, module.clone())
        })
        .collect();
    let mut type_decls = CmTypeDecls::default();
    type_decls.bind(
        load.modules.values(),
        modules.iter().map(|(_, module)| module),
        &resolutions,
    );
    StdlibBindings {
        modules,
        type_decls,
        read: load.modules.keys().filter_map(stdlib_cache_key).collect(),
    }
}

/// In-memory [`CompilerHost`] used solely for building the stdlib
/// snapshot.  The entry source is empty and every transitively-loaded
/// module is a stdlib module served from `cached_stdlib_module()`, so
/// `load_source` is unreachable in steady state.
#[derive(Default)]
struct SnapshotHost {
    /// Every diagnostic, so a broken stdlib reports all of them at once.
    errors: std::sync::Mutex<Vec<String>>,
}

impl SnapshotHost {
    fn assert_clean(&self) {
        let errors = self.errors.lock().expect("no reporter panics holding it");
        assert!(
            errors.is_empty(),
            "the stdlib compiles clean:\n{}",
            errors.join("\n")
        );
    }
}

impl CompilerHost for SnapshotHost {
    async fn load_source(&self, path: &str) -> Result<Vec<u8>, SourceError> {
        // The snapshot's closure is the stdlib only; the loader resolves
        // those via `cached_stdlib_module()` without touching this method. A
        // call here would mean the loader tried to pull in a non-stdlib
        // module, which is a regression we want surfaced clearly.
        Err(SourceError::NotFound {
            path: path.to_string(),
        })
    }

    fn emit_diagnostic(&self, diagnostic: Diagnostic) {
        // The stdlib is ours and compiles clean, and the `Logger` above filters
        // below `Error`: anything reaching here is a broken stdlib, not
        // something a user's program can provoke or act on.
        let where_ = diagnostic.span.as_ref().map_or_else(
            || "<stdlib>".to_string(),
            |s| format!("{}:{}:{}", s.file, s.line, s.column),
        );
        self.errors
            .lock()
            .expect("no reporter panics holding it")
            .push(format!(
                "{}: {} at {}",
                diagnostic.severity, diagnostic.message, where_
            ));
    }

    /// The snapshot is the stdlib itself, shared by every compile, each of
    /// which reports the modules it takes.
    fn stdlib_module_read(&self, _import_path: &str) {}

    /// The stdlib lies in no package a manifest roots.
    fn module_dir(&self, path: &str) -> ModuleDir {
        ModuleDir::unpackaged(path)
    }

    fn package_index(&self, root: &str) -> DependencyIndex {
        unreachable!("no module lies in a package, so none is asked for: {root}")
    }

    fn unpackaged_index(&self) -> DependencyIndex {
        unreachable!("no module lies in a package, so all share the entry's scope")
    }

    async fn run_generator(
        &self,
        _component_wasm: &[u8],
        _request: GeneratorRequest,
    ) -> Result<GeneratorResponse, GeneratorRunnerError> {
        // Stdlib has no Kiln invocations.
        Err(GeneratorRunnerError::Unsupported)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::component_model::for_each_signed_type;
    use crate::module_source::ModuleSource;

    #[test]
    fn prelude_names_are_the_prelude_tier_and_its_cases() {
        let names = prelude_names();
        let kind_of = |name: &str| names.iter().find(|(n, _)| n == name).map(|(_, k)| *k);
        assert_eq!(kind_of("i32"), Some(DefKind::BuiltinType));
        assert_eq!(kind_of("Option"), Some(DefKind::Variant));
        assert_eq!(kind_of("Some"), Some(DefKind::VariantCase));
        assert_eq!(kind_of("panic"), Some(DefKind::Function));
        assert!(names.is_sorted_by(|a, b| a.0 <= b.0));
    }

    #[test]
    fn snapshot_builds_and_contains_stdlib_closure() {
        let snap = get_or_init_snapshot(None, None).expect("not re-entering the builder");

        // The implicit-modules pass always pulls in `core:prelude` and
        // its closure.  Verify the snapshot covers them so downstream
        // consumers can rely on the cache hitting for these names.
        let must_have = ["core:prelude", "core:builtin", "core:rt"];
        for name in must_have {
            let found = snap.tir_modules.keys().any(|ms| ms.to_string() == name);
            assert!(
                found,
                "snapshot missing stdlib module {name}: have {:?}",
                snap.tir_modules
                    .keys()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
            );
        }

        // The snapshot is constructed from an empty synthetic entry,
        // so we expect at most one `EntryPoint` module (carrying no
        // items); every other entry must come from a stdlib variant.
        // Consumers in later phases filter by these variants when
        // deciding which modules can be served from the cache.
        let mut entry_count = 0;
        for ms in snap.tir_modules.keys() {
            match ms {
                ModuleSource::Core { .. }
                | ModuleSource::Binding { .. }
                | ModuleSource::Wasm { .. } => {}
                ModuleSource::EntryPoint { .. } => entry_count += 1,
                _ => panic!("snapshot contains non-stdlib module: {ms:?}"),
            }
        }
        assert!(
            entry_count <= 1,
            "expected at most one EntryPoint module, got {entry_count}"
        );
    }

    /// The precondition must hold for an ordinary compile, or every compile
    /// silently re-elaborates the stdlib.
    #[test]
    fn a_plain_compile_carries_the_snapshot_parses() {
        let snap = get_or_init_snapshot(None, None).expect("not re-entering the builder");
        let host = SnapshotHost::default();
        let load_result = poll_to_completion(async {
            ModuleLoader::new(&host, LogLevel::Off)
                .load_all("fn main() {}", Some("plain.wado"))
                .await
        })
        .expect("loader should succeed");

        assert_eq!(
            reparsed_snapshot_module(&snap, &load_result.modules),
            None,
            "a cached module is being re-parsed per compile"
        );
    }

    /// Every type a binding signs names a declaration; a resource method's
    /// `Self` names the resource.
    #[test]
    fn every_binding_type_resolves() {
        let bindings = stdlib_bindings();
        let mut unbound = Vec::new();
        for (path, module) in &bindings.modules {
            for item in &module.items {
                for_each_signed_type(item, &mut |ty| {
                    ty.for_each(&mut |t| match t {
                        ast::Type::Named(n) if bindings.type_decls.decl_at(n.id).is_none() => {
                            unbound.push(format!("{path}: {}", n.name));
                        }
                        ast::Type::Generic(g) if bindings.type_decls.decl_at(g.id).is_none() => {
                            unbound.push(format!("{path}: {}", g.name));
                        }
                        _ => {}
                    });
                });
            }
        }
        assert!(unbound.is_empty(), "{unbound:?}");
    }

    #[test]
    fn snapshot_is_cached_per_thread() {
        let a = get_or_init_snapshot(None, None).expect("not building");
        let b = get_or_init_snapshot(None, None).expect("not building");
        assert!(
            Rc::ptr_eq(&a, &b),
            "second call on same thread must return the cached Rc"
        );
    }
}
