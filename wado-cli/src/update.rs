//! `wado update` — resolve the project's dependency graph and write `wado.lock`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::{fs, io};

use indexmap::IndexMap;
use wado_compiler::CompilerOptions;
use wado_host::atomic_write::write_atomic;
use wado_lsp::host::discovery::{
    Disk, Graph, PackageFiles, RootLock, nearest_manifest_dir, unchecked_lock_dir,
};
use wado_manifest::dependency::git_lock_id;
use wado_manifest::{
    DependencySource, GitPin, LOCK_FILENAME, LockFile, LockedPackage, LockedSource, Manifest,
    PinKey, Solution,
};

use crate::args::CliExit;
use crate::build;
use crate::build_dep::{ClauseGenerator, Generators, pin_build_dependencies};
use crate::check::{CheckWorld, analyze};
use crate::compile::{Settled, build_load};
use crate::compiler_host::FilesystemCompilerHost;
use crate::discover;
use crate::graph_access::{lock_at_may_change, set_graph_access};
use crate::knobs::GraphKnobs;
use crate::manifest::{
    LockScope, ProjectManifest, has_member_lock, hold_lock_file, hold_lock_for_update,
};
use crate::registry::FilesystemProvider;
use crate::run_cache::RunCache;
use crate::test::{TEST_WORLD, test_filters};

#[derive(Debug)]
pub struct UpdateOptions {
    pub graph: GraphKnobs,
}

pub fn parse_args(mut parser: lexopt::Parser) -> Result<UpdateOptions, CliExit> {
    let graph = GraphKnobs::parse_only(
        &mut parser,
        "update",
        "Resolve the project's dependencies and write wado.lock.",
    )?;
    Ok(UpdateOptions { graph })
}

/// Resolve the scope's manifests afresh, then build every entry of every
/// member, as `wado build` and `wado test` would, for what only a build reaches
/// to be recorded as a build records it: a remote file, a package no manifest
/// declares, a dependency's generator. Another process reading the lock fails
/// while the update runs, and so does the update while one reads it. Under
/// `--locked` the lock is written all
/// the same and then held to its text before, so the check is the update. An
/// update that fails leaves the lock as it was: the fresh lock has dropped what
/// only the builds record again. The lock's repair, and the member locks it
/// merges away, are part of the update, and so undone with it.
pub async fn run(opts: UpdateOptions) -> Result<(), CliExit> {
    let dir = LockScope::current_dir()?;
    let _updating = hold_lock_for_update(&dir).map_err(CliExit::error)?;
    let lock_path = dir.join(LOCK_FILENAME);
    let member_locks = LockScope::at(dir.clone(), &Disk)
        .map_err(CliExit::error)?
        .member_locks;
    let before = Snapshot::of([lock_path.clone()].into_iter().chain(member_locks))
        .map_err(CliExit::error)?;
    set_graph_access(false, opts.graph.offline);
    let updated = async {
        let scope = LockScope::repaired(dir).await?;
        update(&scope, opts.graph.offline).await
    }
    .await;
    set_graph_access(opts.graph.locked, opts.graph.offline);
    let refused = before
        .first_changed()
        .map_err(CliExit::error)?
        .and_then(|path| lock_at_may_change(path, "resolving afresh changes it").err());
    if updated.is_err() || refused.is_some() {
        before.restore().map_err(CliExit::error)?;
    }
    if let Some(e) = refused {
        return Err(CliExit::error(e));
    }
    let lock = updated?;
    eprintln!(
        "Locked {} package(s) → {}",
        lock.packages.len() + lock.build_dependencies.len(),
        lock_path.display()
    );
    Ok(())
}

/// The bytes of each of some files, or that it is absent, to put back.
struct Snapshot(Vec<(PathBuf, Option<Vec<u8>>)>);

impl Snapshot {
    fn of(paths: impl IntoIterator<Item = PathBuf>) -> Result<Self, String> {
        let mut held = Vec::new();
        for path in paths {
            let bytes = read_if_present(&path)?;
            held.push((path, bytes));
        }
        Ok(Self(held))
    }

    /// The first file the snapshot holds that has changed since.
    fn first_changed(&self) -> Result<Option<&Path>, String> {
        for (path, was) in &self.0 {
            if read_if_present(path)? != *was {
                return Ok(Some(path));
            }
        }
        Ok(None)
    }

    fn restore(&self) -> Result<(), String> {
        for (path, bytes) in &self.0 {
            match bytes {
                Some(bytes) => write_atomic(path, bytes)
                    .map_err(|e| format!("writing {}: {e}", path.display()))?,
                None => remove_if_present(path)?,
            }
        }
        Ok(())
    }
}

fn read_if_present(path: &Path) -> Result<Option<Vec<u8>>, String> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("reading {}: {e}", path.display())),
    }
}

/// [`run`]'s update of the lock of `scope`, which it answers. Offline, no
/// version can be listed, no digest asked for and no remote file read, so each
/// pin of the lock keeps its place: one a manifest declares is held where a
/// solution can, and one only a build reached stays as it is.
async fn update(scope: &LockScope, offline: bool) -> Result<LockFile, CliExit> {
    let (packages, generators, remotes) = if offline {
        let lock = RootLock::of(&scope.dir, &Disk);
        (
            scope_lock_pins(&scope.dir).map_err(CliExit::error)?,
            lock.in_graph(Graph::Build).pinned_with_components(),
            lock.get()
                .map_err(CliExit::error)?
                .map(|file| file.remotes.clone())
                .unwrap_or_default(),
        )
    } else {
        (Vec::new(), Vec::new(), Vec::new())
    };
    // An undeclared pin is held where a manifest now declares its package,
    // and kept as it is where none does.
    let mut fresh = resolve_lock(scope, &packages, &generators)
        .await
        .map_err(CliExit::error)?;
    for (section, kept) in [
        (&mut fresh.packages, packages),
        (&mut fresh.build_dependencies, generators),
    ] {
        let absent: Vec<_> = kept
            .into_iter()
            .filter(|pin| pin.undeclared && !section.iter().any(|p| p.key() == pin.key()))
            .collect();
        section.extend(absent);
    }
    fresh.remotes = remotes;
    {
        let _held = hold_lock_file(&scope.dir)
            .map_err(|e| CliExit::error(format!("holding wado.lock: {e}")))?;
        write_atomic(&scope.dir.join(LOCK_FILENAME), fresh.to_toml().as_bytes())
            .map_err(|e| CliExit::error(format!("writing wado.lock: {e}")))?;
    }
    // One run builds every entry, so the entries take one pin of each package
    // in the one lock they write, and acquire once what their walks share. Each
    // compiles from its own walk as far as a build reads, so what only the
    // compiler loads, a remote Wasm asset or include, is pinned.
    let run = Arc::new(RunCache::new());
    for (relative, _) in &scope.packages {
        let project = build::project_at(&scope.dir.join(relative), "a member is a package")?;
        for (entry, world) in entries(&project)? {
            let base = entry.parent().map(Path::to_path_buf).unwrap_or_default();
            let (host, invocations) = Box::pin(build_load(
                &entry,
                Some(project.clone()),
                FilesystemCompilerHost::new(base).with_shared_run_cache(Arc::clone(&run)),
                false,
                "update",
                &mut Settled::default(),
            ))
            .await?;
            let source = fs::read_to_string(&entry)
                .map_err(|e| CliExit::error(format!("reading '{}': {e}", entry.display())))?;
            let options = CompilerOptions {
                invocations,
                ..Default::default()
            };
            // `wado test` expects a `#![TODO]` module to fail its compile.
            let tested = matches!(&world, CheckWorld::Target(fq) if fq == TEST_WORLD);
            match analyze(&source, &entry, &host, world, options).await {
                Err(failure) if tested && failure.is_todo_module => {}
                Err(_) => return Err(CliExit::silent_failure(1)),
                Ok(()) if host.has_errors() => return Err(CliExit::silent_failure(1)),
                Ok(()) => {}
            }
        }
    }
    match read_lock_state(&scope.dir.join(LOCK_FILENAME), &Disk).map_err(CliExit::error)? {
        LockState::Current(lock) => Ok(lock),
        LockState::Absent | LockState::Migrated(_) | LockState::Unreadable(_) => {
            unreachable!("the lock update wrote is current")
        }
    }
}

/// The entries a build of `project` starts from, each under the world it is
/// compiled for: each world it declares, and each file `wado test` runs.
fn entries(project: &ProjectManifest) -> Result<Vec<(PathBuf, CheckWorld)>, CliExit> {
    let mut entries: Vec<(PathBuf, CheckWorld)> = build::declared_worlds(project)?
        .into_iter()
        .map(|target| {
            let world = CheckWorld::of(&target);
            (target.entry, world)
        })
        .collect();
    for file in discover::package_files(&project.root, &|pkg| test_filters(pkg, &[]))? {
        if !entries.iter().any(|(entry, _)| *entry == file) {
            entries.push((file, CheckWorld::Target(TEST_WORLD.to_string())));
        }
    }
    Ok(entries)
}

/// The lock `scope`'s manifests resolve to, keeping what `pinned` and
/// `generators` pin and resolving the rest afresh.
///
/// # Errors
///
/// What resolving fails with.
async fn resolve_lock(
    scope: &LockScope,
    pinned: &[LockedPackage],
    generators: &[LockedPackage],
) -> Result<LockFile, String> {
    let packages = resolve_scope(scope, pinned).await?;
    let build_dependencies =
        pin_build_dependencies(scope, &[], generators, &[], Generators::All).await?;

    // No remote pin: only a build knows how far a Kiln probe reads.
    Ok(LockFile {
        packages,
        build_dependencies,
        ..LockFile::default()
    })
}

/// Write `lock` to `path`, which the caller holds, recording it as what `run`
/// later reads there. `change` says what the write changes, for `--locked` to
/// refuse.
fn write_held(path: &Path, lock: &LockFile, run: &RunCache, change: &str) -> Result<(), String> {
    lock_at_may_change(path, change)?;
    let text = lock.to_toml();
    write_atomic(path, text.as_bytes()).map_err(|e| format!("writing {}: {e}", path.display()))?;
    run.observe_written(path, text.as_bytes());
    Ok(())
}

/// Record in the lock file each pin of either graph `lock`'s build took that
/// it does not pin yet, or pins where a manifest has moved past, and warn that
/// it was refreshed; a build in no package has no lock file, and only warns.
/// `run` records the lock written, which is what a later run reads.
///
/// # Errors
///
/// The lock file cannot be held, read or written.
pub(crate) fn record_resolved(lock: &RootLock, run: &RunCache) -> Result<(), String> {
    for graph in [Graph::Program, Graph::Build] {
        let lock = lock.in_graph(graph);
        let resolved = lock.resolved_with_components();
        if resolved.is_empty() {
            continue;
        }
        let Some(dir) = lock.dir() else {
            let afresh = lock.resolved_afresh();
            if !afresh.is_empty() {
                eprintln!(
                    "warning: resolved {:?} afresh, with no wado.lock to pin them",
                    ids(&afresh)
                );
            }
            continue;
        };
        let read = match lock.get() {
            Ok(Some(file)) => graph.of(file).to_vec(),
            Ok(None) | Err(_) => Vec::new(),
        };
        // Only a resolution of the scope's programs says what no manifest
        // reaches; a generator's pin keeps the mark it was taken with.
        let declared = match graph {
            Graph::Program => lock.reached_by_scope(),
            Graph::Build => None,
        };
        record_pins(dir, run, graph, resolved, &read, declared.as_ref())?;
    }
    Ok(())
}

/// Record in the lock in `dir` what `wado fetch` resolved: its `packages`, a
/// resolution of the whole scope, read from `read`, and the generators it
/// pinned, read from `read_generators`, where it resolved them: each is a
/// resolution of everything its graph reaches, so a pin it did not reach is
/// dropped.
///
/// # Errors
///
/// As [`record_pins`].
pub(crate) fn record_fetched(
    dir: &Path,
    packages: Vec<LockedPackage>,
    read: &[LockedPackage],
    generators: Option<Vec<LockedPackage>>,
    read_generators: &[LockedPackage],
) -> Result<(), String> {
    let run = RunCache::new();
    let declared = packages.iter().map(LockedPackage::key).collect();
    record_pins(dir, &run, Graph::Program, packages, read, Some(&declared))?;
    let Some(generators) = generators else {
        return Ok(());
    };
    let declared = generators
        .iter()
        .filter(|p| !p.undeclared)
        .map(LockedPackage::key)
        .collect();
    record_pins(
        dir,
        &run,
        Graph::Build,
        generators,
        read_generators,
        Some(&declared),
    )
}

/// What `packages` are pins of, for a warning.
fn ids(packages: &[LockedPackage]) -> BTreeSet<String> {
    packages.iter().map(|p| p.key().to_string()).collect()
}

/// Whether `held` pins something other than `pin` does: another version,
/// commit, ref or digest.
fn pins_otherwise(held: &LockedPackage, pin: &LockedPackage) -> bool {
    let git_ref = |p: &LockedPackage| p.git().and_then(|git| git.git_ref.clone());
    (&held.version, held.source.exact(), git_ref(held))
        != (&pin.version, pin.source.exact(), git_ref(pin))
}

/// What `pin` holds, for an error: its version and its commit or digest.
fn pin_label(pin: &LockedPackage) -> String {
    format!("{} ({})", pin.version, pin.source.exact())
}

/// Record `pins` in `section` of the lock file in `dir`, each it does not pin
/// yet or pins otherwise, and warn that it was refreshed. `read` is the
/// section as the build read it when it selected `pins`. `run` records the
/// lock written.
///
/// `declared` is what a resolution of the whole lock scope, where the build
/// ran one, reached from the scope's manifests. Every other pin of `pins` is
/// then undeclared, and every other pin of `read` that is not, and that the
/// lock still holds as read, pins nothing and is dropped.
///
/// # Errors
///
/// The lock file cannot be held, read or written, or another build pinned one
/// of `pins` otherwise since `read`: the two builds took different versions,
/// and writing over its pin would leave the lock naming what that one did not
/// build.
fn record_pins(
    dir: &Path,
    run: &RunCache,
    graph: Graph,
    pins: Vec<LockedPackage>,
    read: &[LockedPackage],
    declared: Option<&BTreeSet<PinKey>>,
) -> Result<(), String> {
    let _held = hold_lock_file(dir).map_err(|e| format!("holding wado.lock: {e}"))?;
    let path = dir.join(LOCK_FILENAME);
    let mut file = match read_lock_state(&path, run)? {
        LockState::Current(lock) | LockState::Migrated(lock) => lock,
        LockState::Absent => LockFile::default(),
        LockState::Unreadable(reason) => return Err(format!("{}: {reason}", path.display())),
    };
    let mut added = Vec::new();
    let mut moved = Vec::new();
    let mut remarked = Vec::new();
    let mut redrawn = Vec::new();
    let held = graph.of_mut(&mut file);
    for mut pin in pins {
        let found = held.iter_mut().find(|p| p.key() == pin.key());
        pin.undeclared = match (declared, &found) {
            (Some(declared), _) => !declared.contains(&pin.key()),
            // A build that resolved no scope knows only that it reached the
            // package, not that no manifest does.
            (None, Some(held)) => held.undeclared && pin.undeclared,
            (None, None) => pin.undeclared,
        };
        match found {
            None => {
                added.push(pin.clone());
                held.push(pin);
            }
            Some(held) if pins_otherwise(held, &pin) => {
                let pinned_since = read
                    .iter()
                    .find(|p| p.key() == pin.key())
                    .is_none_or(|was| pins_otherwise(was, held));
                if pinned_since {
                    return Err(format!(
                        "{}: another build pinned {} at {} while this one took {}; build again",
                        path.display(),
                        pin.key(),
                        pin_label(held),
                        pin_label(&pin)
                    ));
                }
                moved.push(pin.clone());
                *held = pin;
            }
            // A resolution of the whole scope says all it records of each
            // package now, whatever pin it keeps.
            Some(held) if declared.is_some() && *held != pin => {
                *held = pin.clone();
                redrawn.push(pin);
            }
            Some(held) => {
                if held.undeclared != pin.undeclared {
                    held.undeclared = pin.undeclared;
                    remarked.push(pin);
                }
            }
        }
    }
    let mut dropped = Vec::new();
    if let Some(declared) = declared {
        held.retain(|pin| {
            let stale = !pin.undeclared
                && !declared.contains(&pin.key())
                && read.iter().any(|was| was == pin);
            if stale {
                dropped.push(pin.clone());
            }
            !stale
        });
    }
    let changes: Vec<String> = [
        (!added.is_empty()).then(|| format!("pinned {:?}, which it did not pin yet", ids(&added))),
        (!moved.is_empty()).then(|| {
            format!(
                "pinned {:?} again, as a manifest moved past its pin",
                ids(&moved)
            )
        }),
        (!redrawn.is_empty()).then(|| {
            format!(
                "recorded anew what {:?} depend on and how, as a manifest changed it",
                ids(&redrawn)
            )
        }),
        (!remarked.is_empty()).then(|| {
            format!(
                "marked {:?} anew as declared or not, as what reaches them changed",
                ids(&remarked)
            )
        }),
        (!dropped.is_empty()).then(|| {
            format!(
                "dropped {:?}, which no manifest reaches any more",
                ids(&dropped)
            )
        }),
    ]
    .into_iter()
    .flatten()
    .collect();
    if changes.is_empty() {
        return Ok(());
    }
    write_held(&path, &file, run, &changes.join("; "))?;
    for change in changes {
        eprintln!("warning: refreshed {}: {change}", path.display());
    }
    Ok(())
}

/// The pins of the generators the `clauses` of a build run, by lock id, that
/// `lock`, the build's, holds in its build graph, once each its lock scope or a
/// package of `beyond` declares is taken, with what a git one depends on, and
/// recorded where the lock does not pin it yet, or pins it where a requirement
/// has moved past. One version meets every member's requirement and every
/// version a clause names, as `wado update` selects it. A generator the build
/// does not run is left to `wado update`, so its source is never asked. A
/// build in no package, from `entry_dir`, has no lock file: it resolves what a
/// package of `beyond` declares afresh, as that package's `[dependencies]` are.
/// A generator a clause names inline is pinned as one no manifest declares.
///
/// # Errors
///
/// A build-dependency cannot be resolved, a pin disagrees with one the build
/// took already, a nested generator's preparation's among them, a git pin is
/// not the version a clause names, or the lock cannot be kept.
pub(crate) async fn keep_generator_pins(
    lock: &RootLock,
    entry_dir: &Path,
    run: &RunCache,
    clauses: &[ClauseGenerator],
    beyond: &[&Manifest],
) -> Result<IndexMap<String, LockedPackage>, String> {
    let mut reached: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for clause in clauses {
        if let ClauseGenerator::Declared { id, exact } = clause {
            reached.entry(id.clone()).or_default().extend(exact.clone());
        }
    }
    let build = lock.in_graph(Graph::Build);
    let scope = if let Some(dir) = build.dir() {
        LockScope::at(dir.to_path_buf(), run)?
    } else {
        build.get()?;
        LockScope {
            dir: entry_dir.to_path_buf(),
            packages: Vec::new(),
            member_locks: Vec::new(),
        }
    };
    let locked = build.pinned_with_components();
    let mut pins = pin_build_dependencies(
        &scope,
        beyond,
        &locked,
        &build.resolved(),
        Generators::Only(&reached),
    )
    .await?;
    for clause in clauses {
        if let ClauseGenerator::Inline(dep) = clause {
            let pin = dep.clone().locked_in(&locked).pin().await?;
            pins.push(LockedPackage {
                undeclared: true,
                ..pin
            });
        }
    }
    build.take(pins.clone())?;
    record_resolved(lock, run)?;
    let generators = generators_among(pins, &reached);
    for (id, exact) in &reached {
        let pin = &generators[id];
        if let Some(other) = exact.iter().find(|v| **v != pin.version) {
            return Err(format!(
                "a clause names `{id}` at {other}, which the build pins at {}",
                pin.version
            ));
        }
    }
    Ok(generators)
}

/// The pins among `pins` of the generators `reached`, by id: a registry
/// generator's component and a git generator's package, apart from what they
/// depend on, which may be another pin of one id.
fn generators_among(
    pins: Vec<LockedPackage>,
    reached: &BTreeMap<String, BTreeSet<String>>,
) -> IndexMap<String, LockedPackage> {
    pins.into_iter()
        .filter(|pin| match &pin.source {
            LockedSource::Registry { component, .. } => component.is_some(),
            LockedSource::Git(_) => reached.contains_key(&pin.id),
        })
        .map(|pin| (pin.id.clone(), pin))
        .collect()
}

/// What a lock file's text calls for.
enum LockState {
    Absent,
    Current(LockFile),
    Migrated(LockFile),
    /// Not a lock: a merge conflict or a hand edit leaves one.
    Unreadable(String),
}

/// Read the lock at `path`. One an older wado wrote takes the refs the
/// manifests of its scope, read through `files`, declare, so each of its ref
/// pins holds.
///
/// # Errors
///
/// The file cannot be read for a reason other than its content, or the
/// manifests of an older lock's scope cannot be read.
fn read_lock_state(path: &Path, files: &dyn PackageFiles) -> Result<LockState, String> {
    let text = match files.read(path) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(LockState::Absent),
        Err(e) if e.kind() == io::ErrorKind::InvalidData => {
            return Ok(LockState::Unreadable(e.to_string()));
        }
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    Ok(match LockFile::parse_migrating(&text) {
        Ok((lock, false)) => LockState::Current(lock),
        Ok((mut lock, true)) => {
            let dir = path.parent().expect("a lock file lies in a directory");
            record_declared_refs(&mut lock, &LockScope::at(dir.to_path_buf(), files)?);
            LockState::Migrated(lock)
        }
        Err(e) => LockState::Unreadable(e.to_string()),
    })
}

/// Remove the file at `path`, which another process may have removed first.
fn remove_if_present(path: &Path) -> Result<(), String> {
    if let Err(e) = fs::remove_file(path)
        && e.kind() != io::ErrorKind::NotFound
    {
        return Err(format!("{}: {e}", path.display()));
    }
    Ok(())
}

/// Merge the lock each member of `scope` holds of its own into the scope's
/// lock, and remove it, warning that it did. A member's lock that is not one
/// pins nothing to merge, and is removed all the same. A scope's lock that is
/// not one is left, members' and all, for a build to write afresh first.
///
/// # Errors
///
/// A lock cannot be held, read, written or removed.
pub(crate) fn absorb_member_locks(scope: &LockScope, run: &RunCache) -> Result<(), String> {
    if scope.member_locks.is_empty() {
        return Ok(());
    }
    let _held = hold_lock_file(&scope.dir)?;
    let path = scope.dir.join(LOCK_FILENAME);
    let mut lock = match read_lock_state(&path, run)? {
        LockState::Current(lock) | LockState::Migrated(lock) => lock,
        LockState::Absent => LockFile::default(),
        LockState::Unreadable(_) => return Ok(()),
    };
    let mut merged = Vec::new();
    for own in &scope.member_locks {
        let outcome = match read_lock_state(own, run)? {
            // Another build merged it first.
            LockState::Absent => continue,
            LockState::Current(member) | LockState::Migrated(member) => {
                lock.absorb(member);
                "merged into".to_string()
            }
            LockState::Unreadable(reason) => format!("removed ({reason}) in favor of"),
        };
        merged.push((own, outcome));
    }
    write_held(
        &path,
        &lock,
        run,
        "the locks members hold of their own are merged into it",
    )?;
    for (own, outcome) in merged {
        remove_if_present(own)?;
        eprintln!(
            "warning: {} {outcome} {}, which pins every member of the workspace",
            own.display(),
            path.display()
        );
    }
    Ok(())
}

/// Refresh the lock pinning the package that holds `dir`, warning that it did,
/// where an older wado wrote it or its content is not a lock.
///
/// What an older wado wrote is written back as migrated, pins and all. One
/// that is not a lock is written afresh, best effort, and its remote pins are
/// recorded again by what the next build reads. Where the dependencies cannot
/// be resolved, the lock is removed, since it pinned nothing a build could
/// read. The lock is held from the read that decides to the write, so a
/// concurrent build's refresh is read, not overwritten. Then a lock a
/// workspace member holds of its own is merged into the workspace's.
///
/// # Errors
///
/// The lock's place or its packages cannot be read, or a lock cannot be held,
/// read, written or removed.
pub(crate) async fn refresh_lock(dir: &Path, run: &RunCache) -> Result<(), String> {
    let Some(root) = nearest_manifest_dir(dir, &Disk) else {
        return Ok(());
    };
    repair_scope_lock(&unchecked_lock_dir(&root, &Disk), run).await
}

/// [`refresh_lock`] for the lock in `lock_dir`.
///
/// # Errors
///
/// As [`refresh_lock`].
pub(crate) async fn repair_scope_lock(lock_dir: &Path, run: &RunCache) -> Result<(), String> {
    let path = lock_dir.join(LOCK_FILENAME);
    run.hold_read_lock(&path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let absorbs = has_member_lock(lock_dir, run)?;
    refresh_scope_lock(lock_dir, run).await?;
    if absorbs {
        absorb_member_locks(&LockScope::at(lock_dir.to_path_buf(), run)?, run)?;
    }
    Ok(())
}

/// The packages the lock in `lock_dir` pins, which [`repair_scope_lock`] has
/// made one.
///
/// # Errors
///
/// The lock cannot be read, or is still not one.
pub(crate) fn scope_lock_pins(lock_dir: &Path) -> Result<Vec<LockedPackage>, String> {
    let path = lock_dir.join(LOCK_FILENAME);
    match read_lock_state(&path, &Disk)? {
        LockState::Current(lock) | LockState::Migrated(lock) => Ok(lock.packages),
        LockState::Absent => Ok(Vec::new()),
        LockState::Unreadable(reason) => Err(format!("{}: {reason}", path.display())),
    }
}

/// [`refresh_lock`]'s own part: the lock in `lock_dir`, migrated or written
/// afresh.
async fn refresh_scope_lock(lock_dir: &Path, run: &RunCache) -> Result<(), String> {
    let path = lock_dir.join(LOCK_FILENAME);
    if matches!(
        read_lock_state(&path, run)?,
        LockState::Absent | LockState::Current(_)
    ) {
        return Ok(());
    }
    let _held = hold_lock_file(lock_dir)?;
    let reason = match read_lock_state(&path, run)? {
        LockState::Absent | LockState::Current(_) => return Ok(()),
        LockState::Migrated(lock) => {
            write_held(&path, &lock, run, "it is migrated from an older wado")?;
            eprintln!(
                "warning: refreshed {} (migrated from an older wado)",
                path.display()
            );
            return Ok(());
        }
        LockState::Unreadable(reason) => reason,
    };
    let change = format!("it is written afresh ({reason})");
    lock_at_may_change(&path, &change)?;
    match resolve_lock(&LockScope::at(lock_dir.to_path_buf(), run)?, &[], &[]).await {
        Ok(lock) => {
            write_held(&path, &lock, run, &change)?;
            eprintln!("warning: refreshed {} ({reason})", path.display());
        }
        Err(e) => {
            remove_if_present(&path)?;
            eprintln!(
                "warning: refreshed {} ({reason}) by removing it, as resolving failed: {e}",
                path.display()
            );
        }
    }
    Ok(())
}

/// Record on each git pin of `lock` that records no ref the ref a package of
/// `scope` declares it by, where that ref names the pinned commit itself. An
/// older wado recorded no ref and kept a pin whatever the ref, so a pin under
/// any other ref has no known origin, stays unrecorded, and resolves again.
fn record_declared_refs(lock: &mut LockFile, scope: &LockScope) {
    let declared: BTreeMap<String, &str> = scope
        .packages
        .iter()
        .flat_map(|(_, manifest)| {
            manifest
                .dependencies
                .values()
                .chain(manifest.dev_dependencies.values())
        })
        .filter_map(|dep| match &dep.source {
            DependencySource::Git {
                url,
                pin: GitPin::Ref(git_ref),
                directory,
            } => Some((git_lock_id(url, directory.as_deref()), git_ref.as_str())),
            DependencySource::Git { .. }
            | DependencySource::Registry { .. }
            | DependencySource::Path { .. }
            | DependencySource::Workspace => None,
        })
        .collect();
    for package in &mut lock.packages {
        if let LockedSource::Git(git) = &mut package.source
            && git.git_ref.is_none()
            && let Some(git_ref) = declared.get(&package.id)
            && git.commit == *git_ref
        {
            git.git_ref = Some((*git_ref).to_string());
        }
    }
}

/// Resolve every package of `scope` as one graph, keeping what is `pinned`
/// where a solution can.
///
/// # Errors
///
/// What resolution fails with.
pub(crate) async fn resolve_scope(
    scope: &LockScope,
    pinned: &[LockedPackage],
) -> Result<Vec<LockedPackage>, String> {
    Ok(resolve_scope_with(scope, None, pinned, &[]).await?.packages)
}

/// Resolve every package of `scope` as one graph, with `beyond`, a package
/// at a directory relative to the scope's that no member is, keeping what is
/// `pinned` where a solution can, and holding what is `taken`. What only
/// `beyond` reaches is undeclared.
///
/// # Errors
///
/// What resolution fails with.
pub(crate) async fn resolve_scope_with(
    scope: &LockScope,
    beyond: Option<(&Manifest, &str)>,
    pinned: &[LockedPackage],
    taken: &[LockedPackage],
) -> Result<Solution, String> {
    let provider = FilesystemProvider::new(scope.dir.clone());
    let roots: Vec<(&Manifest, &str)> = scope
        .packages
        .iter()
        .map(|(relative, manifest)| (manifest, relative.as_str()))
        .collect();
    wado_manifest::resolve_with_beyond(&roots, beyond, pinned, taken, &provider)
        .await
        .map_err(|e| format!("resolving dependencies: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build_dep::GENERATOR_WORLD_FQ;
    use crate::fingerprint::Input;

    // A lock is written only once the scope's members are found: a workspace
    // whose members cannot be listed leaves an older wado's lock as it was.
    #[test]
    fn a_scope_whose_members_cannot_be_found_keeps_its_lock() {
        let tmp = tempfile::tempdir().unwrap();
        let legacy = "version = 1\ndeps-hash = \"\"\n";
        fs::write(tmp.path().join(LOCK_FILENAME), legacy).unwrap();
        fs::write(tmp.path().join("wado-workspace.toml"), "[workspace\n").unwrap();
        assert!(
            LockFile::parse_migrating(legacy).unwrap().1,
            "an older wado's lock"
        );

        let repaired = futures::executor::block_on(repair_scope_lock(tmp.path(), &RunCache::new()));

        assert!(repaired.is_err());
        let lock = fs::read_to_string(tmp.path().join(LOCK_FILENAME)).unwrap();
        assert_eq!(lock, legacy);
    }

    // An older wado's git pin records no ref, so only a ref naming the pinned
    // commit itself vouches for it; any other ref resolves again.
    #[test]
    fn an_older_git_pin_is_kept_only_for_a_ref_naming_its_commit() {
        let migrated_ref = |declared: &str| {
            let tmp = tempfile::tempdir().unwrap();
            fs::write(
                tmp.path().join("wado.toml"),
                format!(
                    "[package]\nnamespace = \"acme\"\nname = \"app\"\nversion = \"0.1.0\"\n\n\
                     [dependencies]\n\"lib:x\" = {{ git = \"https://github.com/acme/x\", ref = \"{declared}\" }}\n"
                ),
            )
            .unwrap();
            fs::write(
                tmp.path().join(LOCK_FILENAME),
                "version = 1\ndeps-hash = \"\"\n\n[[package]]\nid = \"git+github.com/acme/x\"\n\
                 version = \"1.0.0\"\nurl = \"https://github.com/acme/x\"\nresolved-ref = \"c1\"\n",
            )
            .unwrap();
            let LockState::Migrated(lock) =
                read_lock_state(&tmp.path().join(LOCK_FILENAME), &Disk).unwrap()
            else {
                panic!("an older wado's lock migrates");
            };
            lock.packages[0].git().and_then(|git| git.git_ref.clone())
        };
        assert_eq!(migrated_ref("c1"), Some("c1".to_string()));
        assert_eq!(migrated_ref("main"), None);
    }

    const GALE: &str = "registry+oci://ghcr.io/wado-lang:gale";

    /// A package whose lock pins `wado-lang:gale` at 1.0.0, with the build
    /// dependency on it declared as `requirement`.
    fn package_pinning_gale(requirement: &str) -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        fs::write(
            tmp.path().join("wado.toml"),
            format!(
                "[package]\nnamespace = \"acme\"\nname = \"app\"\nversion = \"0.1.0\"\n\n\
                 [registries]\ndefault = \"oci://ghcr.io\"\n\n\
                 [build-dependencies]\n\"wado-lang:gale\" = {{ version = \"{requirement}\" }}\n"
            ),
        )
        .unwrap();
        let lock = LockFile {
            build_dependencies: vec![gale_pin("1.0.0", "sha256:one")],
            ..LockFile::default()
        };
        fs::write(tmp.path().join(LOCK_FILENAME), lock.to_toml()).unwrap();
        tmp
    }

    /// The pin of the generator `wado-lang:gale` publishes.
    fn gale_pin(version: &str, integrity: &str) -> LockedPackage {
        LockedPackage::new(
            GALE.to_string(),
            version.to_string(),
            LockedSource::Registry {
                integrity: integrity.to_string(),
                component: Some(GENERATOR_WORLD_FQ.to_string()),
            },
        )
    }

    /// The pin of the package `wado-lang:gale` itself.
    fn gale_package(version: &str, integrity: &str) -> LockedPackage {
        LockedPackage::registry(GALE.to_string(), version.to_string(), integrity.to_string())
    }

    /// Keep the generator pins of the package in `dir` that the build reaches
    /// as `reached`, through `lock`.
    fn keep_generators(
        lock: &RootLock,
        dir: &Path,
        run: &RunCache,
        reached: &[&str],
    ) -> Result<IndexMap<String, LockedPackage>, String> {
        let clauses: Vec<_> = reached
            .iter()
            .map(|id| ClauseGenerator::Declared {
                id: (*id).to_string(),
                exact: None,
            })
            .collect();
        futures::executor::block_on(keep_generator_pins(lock, dir, run, &clauses, &[]))
    }

    /// [`keep_generators`] through a lock of the build of `dir` alone.
    fn keep_generators_at(
        dir: &Path,
        run: &RunCache,
        reached: &[&str],
    ) -> Result<IndexMap<String, LockedPackage>, String> {
        keep_generators(&RootLock::of(dir, run), dir, run, reached)
    }

    #[test]
    fn a_pin_another_build_recorded_since_this_one_read_is_not_overwritten() {
        let tmp = package_pinning_gale("^2.0.0");
        let err = record_pins(
            tmp.path(),
            &RunCache::new(),
            Graph::Build,
            vec![gale_pin("2.0.0", "sha256:two")],
            &[],
            None,
        )
        .unwrap_err();
        assert!(err.contains("another build pinned"), "{err}");
        let lock = fs::read_to_string(tmp.path().join(LOCK_FILENAME)).unwrap();
        assert!(lock.contains("sha256:one"), "{lock}");
    }

    #[test]
    fn a_package_pinned_since_at_another_digest_of_its_version_is_not_overwritten() {
        let tmp = package_pinning_gale("^1.0.0");
        let path = tmp.path().join(LOCK_FILENAME);
        let mut lock: LockFile = fs::read_to_string(&path).unwrap().parse().unwrap();
        lock.packages.push(gale_package("1.0.0", "sha256:one"));
        fs::write(&path, lock.to_toml()).unwrap();
        let err = record_pins(
            tmp.path(),
            &RunCache::new(),
            Graph::Program,
            vec![gale_package("1.0.0", "sha256:two")],
            &[],
            None,
        )
        .unwrap_err();
        assert!(
            err.contains("1.0.0 (sha256:one) while this one took 1.0.0 (sha256:two)"),
            "{err}"
        );
    }

    #[test]
    fn a_resolution_of_the_scope_records_what_a_kept_pin_depends_on_now() {
        let tmp = package_pinning_gale("^1.0.0");
        let path = tmp.path().join(LOCK_FILENAME);
        let depending_on = |dep: &str| LockedPackage {
            deps: vec![dep.to_string()],
            ..gale_package("1.0.0", "sha256:one")
        };
        let read = vec![depending_on("x@1.0.0")];
        fs::write(
            &path,
            LockFile {
                packages: read.clone(),
                ..LockFile::default()
            }
            .to_toml(),
        )
        .unwrap();
        record_pins(
            tmp.path(),
            &RunCache::new(),
            Graph::Program,
            vec![depending_on("x@1.1.0")],
            &read,
            Some(&BTreeSet::from([gale_package("1.0.0", "sha256:one").key()])),
        )
        .unwrap();
        let lock: LockFile = fs::read_to_string(&path).unwrap().parse().unwrap();
        assert_eq!(lock.packages[0].deps, ["x@1.1.0"]);
    }

    // After a resolution of the whole scope, a pin it did not reach from the
    // manifests pins nothing: it is dropped, unless a `use` clause or a package
    // outside the scope reached it, or another build pinned it since this one
    // read the lock. A pin it reached from the manifests is declared again.
    #[test]
    fn a_resolution_of_the_scope_drops_the_pins_it_did_not_reach() {
        let tmp = tempfile::tempdir().unwrap();
        let pin = |name: &str, undeclared: bool| LockedPackage {
            undeclared,
            ..LockedPackage::registry(
                format!("registry+oci://ghcr.io/acme:{name}"),
                "1.0.0".to_string(),
                "sha256:00".to_string(),
            )
        };
        let read = vec![pin("kept", true), pin("reached", true), pin("stale", false)];
        let lock = LockFile {
            packages: [read.clone(), vec![pin("since", false)]].concat(),
            ..LockFile::default()
        };
        fs::write(tmp.path().join(LOCK_FILENAME), lock.to_toml()).unwrap();
        let declared = BTreeSet::from([pin("reached", false).key()]);

        record_pins(
            tmp.path(),
            &RunCache::new(),
            Graph::Program,
            vec![pin("reached", false)],
            &read,
            Some(&declared),
        )
        .unwrap();

        let lock: LockFile = fs::read_to_string(tmp.path().join(LOCK_FILENAME))
            .unwrap()
            .parse()
            .unwrap();
        let mut pins: Vec<(&str, bool)> = lock
            .packages
            .iter()
            .map(|p| {
                (
                    p.id.trim_start_matches("registry+oci://ghcr.io/"),
                    p.undeclared,
                )
            })
            .collect();
        pins.sort_unstable();
        assert_eq!(
            pins,
            [
                ("acme:kept", true),
                ("acme:reached", false),
                ("acme:since", false)
            ]
        );
    }

    // A fetch that resolved its generators drops a declared generator pin it
    // no longer reached; one whose generators failed drops none.
    #[test]
    fn a_fetch_drops_a_generator_pin_only_once_it_resolved_them() {
        let pin = LockedPackage::registry(
            "registry+oci://ghcr.io/acme:gone".to_string(),
            "1.0.0".to_string(),
            "sha256:00".to_string(),
        );
        for (generators, kept) in [(Some(Vec::new()), 0), (None, 1)] {
            let tmp = tempfile::tempdir().unwrap();
            let lock = LockFile {
                build_dependencies: vec![pin.clone()],
                ..LockFile::default()
            };
            fs::write(tmp.path().join(LOCK_FILENAME), lock.to_toml()).unwrap();

            record_fetched(
                tmp.path(),
                Vec::new(),
                &[],
                generators,
                std::slice::from_ref(&pin),
            )
            .unwrap();

            let lock: LockFile = fs::read_to_string(tmp.path().join(LOCK_FILENAME))
                .unwrap()
                .parse()
                .unwrap();
            assert_eq!(lock.build_dependencies.len(), kept);
        }
    }

    // A resolution of the scope writes each pin it reached as it reached it,
    // whatever part changed, and drops only what it did not reach under the
    // key the lock holds it by, and as it read it.
    #[test]
    fn a_resolution_of_the_scope_keeps_whole_entries_by_their_key() {
        let tmp = tempfile::tempdir().unwrap();
        let id = |name: &str| format!("registry+oci://ghcr.io/acme:{name}");
        let library = |name: &str| {
            LockedPackage::registry(id(name), "1.0.0".to_string(), "sha256:00".to_string())
        };
        let component = |name: &str| LockedPackage {
            source: LockedSource::Registry {
                integrity: "sha256:01".to_string(),
                component: Some(GENERATOR_WORLD_FQ.to_string()),
            },
            ..library(name)
        };
        let dev = LockedPackage {
            dev: true,
            ..library("dev")
        };
        let marked = LockedPackage {
            undeclared: true,
            ..library("marked")
        };
        let read = vec![dev.clone(), marked, library("shared"), component("shared")];
        let live = LockFile {
            build_dependencies: vec![
                dev,
                library("marked"),
                library("shared"),
                component("shared"),
            ],
            ..LockFile::default()
        };
        fs::write(tmp.path().join(LOCK_FILENAME), live.to_toml()).unwrap();
        let reached = vec![library("dev"), library("shared")];
        let declared = reached.iter().map(LockedPackage::key).collect();

        record_pins(
            tmp.path(),
            &RunCache::new(),
            Graph::Build,
            reached,
            &read,
            Some(&declared),
        )
        .unwrap();

        let lock: LockFile = fs::read_to_string(tmp.path().join(LOCK_FILENAME))
            .unwrap()
            .parse()
            .unwrap();
        let mut held: Vec<(String, bool, bool)> = lock
            .build_dependencies
            .iter()
            .map(|p| (p.key().to_string(), p.dev, p.undeclared))
            .collect();
        held.sort_unstable();
        assert_eq!(
            held,
            [
                (id("dev"), false, false),
                (id("marked"), false, false),
                (id("shared"), false, false),
            ]
        );
    }

    // A pin another build moved after this one read the lock is that build's,
    // so a resolution that did not reach it leaves it.
    #[test]
    fn a_resolution_drops_no_pin_moved_since_it_read_the_lock() {
        let tmp = tempfile::tempdir().unwrap();
        let at = |integrity: &str| {
            LockedPackage::registry(
                "registry+oci://ghcr.io/acme:moved".to_string(),
                "1.0.0".to_string(),
                integrity.to_string(),
            )
        };
        let lock = LockFile {
            packages: vec![at("sha256:02")],
            ..LockFile::default()
        };
        fs::write(tmp.path().join(LOCK_FILENAME), lock.to_toml()).unwrap();

        record_pins(
            tmp.path(),
            &RunCache::new(),
            Graph::Program,
            Vec::new(),
            &[at("sha256:01")],
            Some(&BTreeSet::new()),
        )
        .unwrap();

        let lock: LockFile = fs::read_to_string(tmp.path().join(LOCK_FILENAME))
            .unwrap()
            .parse()
            .unwrap();
        assert_eq!(lock.packages.len(), 1);
    }

    #[test]
    fn a_member_holding_a_lock_of_its_own_keeps_no_generator_pin() {
        let tmp = tempfile::tempdir().unwrap();
        fs::write(
            tmp.path()
                .join(wado_manifest::workspace::WORKSPACE_FILENAME),
            "[workspace]\nmembers = [\"app\"]\n",
        )
        .unwrap();
        let member = tmp.path().join("app");
        fs::create_dir(&member).unwrap();
        fs::write(
            member.join("wado.toml"),
            "[package]\nnamespace = \"acme\"\nname = \"app\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        fs::write(member.join(LOCK_FILENAME), "").unwrap();
        let err = keep_generators_at(&member, &RunCache::new(), &[]).unwrap_err();
        assert!(err.contains("pins a member of the workspace"), "{err}");
    }

    #[test]
    fn a_generator_pin_a_requirement_admits_is_kept_offline() {
        let tmp = package_pinning_gale("^1.0.0");
        let pins = keep_generators_at(tmp.path(), &RunCache::new(), &[GALE]).unwrap();
        assert_eq!(
            (pins[GALE].version.as_str(), pins[GALE].integrity()),
            ("1.0.0", Some("sha256:one"))
        );
    }

    // A nested generator's preparation keeps the generator the build took
    // already, over what the lock it reads pins, so the build runs one.
    #[test]
    fn a_generator_pin_the_build_took_is_kept_over_the_lock() {
        let tmp = package_pinning_gale("^2.0.0");
        let run = RunCache::new();
        let lock = RootLock::of(tmp.path(), &run);
        lock.in_graph(Graph::Build)
            .take(vec![gale_pin("2.0.0", "sha256:two")])
            .unwrap();
        let pins = keep_generators(&lock, tmp.path(), &run, &[GALE]).unwrap();
        assert_eq!(pins[GALE].integrity(), Some("sha256:two"));
    }

    #[test]
    fn a_generator_the_build_does_not_run_is_not_resolved() {
        // `^2.0.0` moved past the pin: resolving it would list the registry.
        let tmp = package_pinning_gale("^2.0.0");
        let pins = keep_generators_at(tmp.path(), &RunCache::new(), &[]).unwrap();
        assert!(pins.is_empty(), "{pins:?}");
    }

    #[test]
    fn a_build_records_reading_every_member_a_generator_pin_answers_to() {
        let tmp = tempfile::tempdir().unwrap();
        write_member(tmp.path(), "a", "0.1.0");
        write_member(tmp.path(), "b", "0.1.0");
        let reads = generator_pin_reads(tmp.path());
        write_member(tmp.path(), "b", "0.2.0");
        assert!(!reads.iter().all(Input::unchanged), "{reads:?}");
    }

    #[test]
    fn a_member_a_glob_newly_matches_changes_what_a_build_read() {
        let tmp = tempfile::tempdir().unwrap();
        write_member(tmp.path(), "a", "0.1.0");
        let reads = generator_pin_reads(tmp.path());
        write_member(tmp.path(), "b", "0.1.0");
        assert!(!reads.iter().all(Input::unchanged), "{reads:?}");
    }

    /// Write member `name` of a workspace in `ws` that takes every directory.
    fn write_member(ws: &Path, name: &str, version: &str) {
        fs::write(
            ws.join("wado-workspace.toml"),
            "[workspace]\nmembers = [\"*\"]\n",
        )
        .unwrap();
        fs::create_dir_all(ws.join(name)).unwrap();
        fs::write(
            ws.join(name).join("wado.toml"),
            format!(
                "[package]\nnamespace = \"acme\"\nname = \"{name}\"\nversion = \"{version}\"\n"
            ),
        )
        .unwrap();
    }

    /// What keeping member `a`'s generator pins read, each input as it holds now.
    fn generator_pin_reads(ws: &Path) -> Vec<Input> {
        let run = RunCache::new().scoped();
        keep_generators_at(&ws.join("a"), &run, &[]).unwrap();
        let reads = run.reads().expect("tracked");
        assert!(reads.iter().all(Input::unchanged), "{reads:?}");
        reads
    }

    #[test]
    fn a_build_records_the_generator_pin_it_selects() {
        let tmp = package_pinning_gale("^2.0.0");
        record_pins(
            tmp.path(),
            &RunCache::new(),
            Graph::Build,
            vec![gale_pin("2.0.0", "sha256:two")],
            &[gale_pin("1.0.0", "sha256:one")],
            None,
        )
        .unwrap();
        let lock: LockFile = fs::read_to_string(tmp.path().join(LOCK_FILENAME))
            .unwrap()
            .parse()
            .unwrap();
        let [pin] = lock.build_dependencies.as_slice() else {
            panic!("one generator pin: {lock:?}");
        };
        assert_eq!(
            (pin.version.as_str(), pin.integrity()),
            ("2.0.0", Some("sha256:two"))
        );
        assert_eq!(lock.packages, Vec::new());
    }
}
