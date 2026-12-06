//! `wado update` — resolve the project's dependency graph and write `wado.lock`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;
use std::{fs, io};

use indexmap::IndexMap;
use wado_host::atomic_write::write_atomic;
use wado_lsp::host::discovery::{Disk, RootLock, nearest_manifest_dir, unchecked_lock_dir};
use wado_manifest::dependency::git_lock_id;
use wado_manifest::{DependencySource, GitPin, LOCK_FILENAME, LockFile, LockedPackage, Manifest};

use crate::args::{self, CliExit};
use crate::build_dep::{locked_generators, resolve_build_dependencies};
use crate::manifest::{LockScope, has_member_lock, hold_lock_file};
use crate::registry::FilesystemProvider;
use crate::run_cache::RunCache;

#[derive(Debug)]
pub struct UpdateOptions {}

fn format_usage() -> String {
    let mut buf = String::new();
    writeln!(buf, "Usage: wado update [options]").unwrap();
    writeln!(buf).unwrap();
    writeln!(
        buf,
        "Resolve the project's dependencies and write wado.lock."
    )
    .unwrap();
    writeln!(buf).unwrap();
    writeln!(buf, "Options:").unwrap();
    writeln!(buf, "  -h, --help  Show this help message").unwrap();
    buf
}

pub fn parse_args(mut parser: lexopt::Parser) -> Result<UpdateOptions, CliExit> {
    let usage = format_usage();
    if let Some(arg) = args::next_arg(&mut parser)? {
        return match arg {
            lexopt::Arg::Long("help") | lexopt::Arg::Short('h') => Err(CliExit::help(usage)),
            other => Err(args::unexpected_arg(other, &usage)),
        };
    }
    Ok(UpdateOptions {})
}

pub async fn run(_opts: UpdateOptions) -> Result<(), CliExit> {
    let scope = LockScope::of_current_dir().await?;
    let lock = resolve_lock(&scope).await.map_err(CliExit::error)?;
    let lock_path = scope.dir.join(LOCK_FILENAME);
    let _held = hold_lock_file(&scope.dir)
        .map_err(|e| CliExit::error(format!("holding wado.lock: {e}")))?;
    write_atomic(&lock_path, lock.to_toml().as_bytes())
        .map_err(|e| CliExit::error(format!("writing wado.lock: {e}")))?;
    eprintln!(
        "Locked {} package(s) → {}",
        lock.packages.len() + lock.build_dependencies.len(),
        lock_path.display()
    );
    Ok(())
}

/// The lock `scope` resolves to afresh.
///
/// # Errors
///
/// What resolving fails with.
async fn resolve_lock(scope: &LockScope) -> Result<LockFile, String> {
    let packages = resolve_scope(scope, &[]).await?;
    // Build-dependencies resolve fresh (empty lock) so a new published version
    // is picked up, then each is pinned with its integrity digest.
    let manifests: Vec<&Manifest> = scope.packages.iter().map(|(_, m)| m).collect();
    let resolved = resolve_build_dependencies(&manifests, &indexmap::IndexMap::new())
        .await
        .map_err(|e| format!("resolving build-dependencies: {e}"))?;
    let mut build_dependencies: Vec<LockedPackage> = Vec::new();
    for dep in &resolved {
        let pin = dep
            .pin()
            .await
            .map_err(|e| format!("resolving build-dependencies: {e}"))?;
        build_dependencies.push(pin);
    }

    // A remote pin is dropped: the next build records what it reads then, as
    // only a build knows how far a Kiln probe reads.
    Ok(LockFile {
        packages,
        build_dependencies,
        ..scope.empty_lock()
    })
}

/// Write `lock` to `path`, which the caller holds, recording it as what `run`
/// later reads there.
fn write_held(path: &Path, lock: &LockFile, run: &RunCache) -> Result<(), String> {
    let text = lock.to_toml();
    write_atomic(path, text.as_bytes()).map_err(|e| format!("writing {}: {e}", path.display()))?;
    run.observe_written(path, text.as_bytes());
    Ok(())
}

/// Record in the lock file each package `lock`'s build resolved afresh that it
/// does not pin yet, or pins where a manifest has moved past, and warn that
/// it was refreshed; a build in no package has
/// no lock file, and only warns. `run` records the lock written, which is what
/// a later run reads.
///
/// # Errors
///
/// The lock file cannot be held, read or written.
pub(crate) fn record_resolved(lock: &RootLock, run: &RunCache) -> Result<(), String> {
    let resolved = lock.resolved();
    if resolved.is_empty() {
        return Ok(());
    }
    let Some(dir) = lock.dir() else {
        eprintln!(
            "warning: resolved {:?} afresh, with no wado.lock to pin them",
            ids(&resolved)
        );
        return Ok(());
    };
    record_pins(dir, run, Section::Packages, resolved)
}

/// The lock ids of `packages`, for a warning.
fn ids(packages: &[LockedPackage]) -> BTreeSet<String> {
    packages.iter().map(|p| p.id.clone()).collect()
}

/// The part of a lock a pin goes in.
#[derive(Clone, Copy)]
enum Section {
    Packages,
    BuildDependencies,
}

impl Section {
    fn of(self, lock: &mut LockFile) -> &mut Vec<LockedPackage> {
        match self {
            Self::Packages => &mut lock.packages,
            Self::BuildDependencies => &mut lock.build_dependencies,
        }
    }

    /// Whether `held` pins something other than `pin` does.
    fn moved(self, held: &LockedPackage, pin: &LockedPackage) -> bool {
        match self {
            Self::Packages => {
                (&held.version, &held.resolved_ref, &held.git_ref)
                    != (&pin.version, &pin.resolved_ref, &pin.git_ref)
            }
            Self::BuildDependencies => {
                (&held.version, &held.integrity) != (&pin.version, &pin.integrity)
            }
        }
    }
}

/// Record `pins` in `section` of the lock file in `dir`, each it does not pin
/// yet or pins otherwise, and warn that it was refreshed. `run` records the
/// lock written.
///
/// # Errors
///
/// The lock file cannot be held, read or written.
fn record_pins(
    dir: &Path,
    run: &RunCache,
    section: Section,
    pins: Vec<LockedPackage>,
) -> Result<(), String> {
    let _held = hold_lock_file(dir).map_err(|e| format!("holding wado.lock: {e}"))?;
    let path = dir.join(LOCK_FILENAME);
    let mut file = match read_lock_state(&path)? {
        LockState::Current(lock) | LockState::Migrated(lock) => lock,
        LockState::Absent => LockScope::at(dir.to_path_buf())?.empty_lock(),
        LockState::Unreadable(reason) => return Err(format!("{}: {reason}", path.display())),
    };
    let mut added = Vec::new();
    let mut moved = Vec::new();
    let held = section.of(&mut file);
    for pin in pins {
        match held.iter_mut().find(|p| p.id == pin.id) {
            None => {
                added.push(pin.clone());
                held.push(pin);
            }
            Some(held) if section.moved(held, &pin) => {
                moved.push(pin.clone());
                *held = pin;
            }
            Some(_) => {}
        }
    }
    if added.is_empty() && moved.is_empty() {
        return Ok(());
    }
    write_held(&path, &file, run)?;
    if !added.is_empty() {
        eprintln!(
            "warning: refreshed {}: pinned {:?}, which it did not pin yet",
            path.display(),
            ids(&added)
        );
    }
    if !moved.is_empty() {
        eprintln!(
            "warning: refreshed {}: pinned {:?} again, as a manifest moved past its pin",
            path.display(),
            ids(&moved)
        );
    }
    Ok(())
}

/// The generator pins of the lock pinning the package at `manifest_root`,
/// once each registry build-dependency its lock scope declares is recorded
/// where the lock does not pin it yet, or pins it where a requirement has
/// moved past. One version meets every member's requirement, as `wado update`
/// selects it.
///
/// # Errors
///
/// A build-dependency cannot be resolved, or the lock cannot be kept.
pub(crate) async fn keep_generator_pins(
    manifest_root: &Path,
    run: &RunCache,
) -> Result<IndexMap<String, LockedPackage>, String> {
    let lock = RootLock::of(manifest_root, run);
    let dir = lock
        .dir()
        .expect("a package's lock has a directory")
        .to_path_buf();
    let scope = LockScope::at(dir.clone())?;
    let manifests: Vec<&Manifest> = scope.packages.iter().map(|(_, m)| m).collect();
    let held = locked_generators(manifest_root, run);
    let resolved = resolve_build_dependencies(&manifests, &held)
        .await
        .map_err(|e| format!("resolving build-dependencies: {e}"))?;
    let mut pins = IndexMap::new();
    for dep in &resolved {
        let pin = dep
            .pin()
            .await
            .map_err(|e| format!("resolving build-dependencies: {e}"))?;
        pins.insert(pin.id.clone(), pin);
    }
    if pins.is_empty() {
        return Ok(pins);
    }
    record_pins(
        &dir,
        run,
        Section::BuildDependencies,
        pins.values().cloned().collect(),
    )?;
    Ok(pins)
}

/// What a lock file's text calls for.
enum LockState {
    Absent,
    Current(LockFile),
    Migrated(LockFile),
    /// Not a lock: a merge conflict or a hand edit leaves one.
    Unreadable(String),
}

/// Read the lock at `path`.
///
/// # Errors
///
/// The file cannot be read for a reason other than its content.
fn read_lock_state(path: &Path) -> Result<LockState, String> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(LockState::Absent),
        Err(e) if e.kind() == io::ErrorKind::InvalidData => {
            return Ok(LockState::Unreadable(e.to_string()));
        }
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    Ok(match LockFile::parse_migrating(&text) {
        Ok((lock, false)) => LockState::Current(lock),
        Ok((lock, true)) => LockState::Migrated(lock),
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
    let mut lock = match read_lock_state(&path)? {
        LockState::Current(lock) | LockState::Migrated(lock) => lock,
        LockState::Absent => scope.empty_lock(),
        LockState::Unreadable(_) => return Ok(()),
    };
    let mut merged = Vec::new();
    for own in &scope.member_locks {
        let outcome = match read_lock_state(own)? {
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
    write_held(&path, &lock, run)?;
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
    let absorbs = has_member_lock(lock_dir)?;
    refresh_scope_lock(lock_dir, run).await?;
    if absorbs {
        absorb_member_locks(&LockScope::at(lock_dir.to_path_buf())?, run)?;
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
    match read_lock_state(&path)? {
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
        read_lock_state(&path)?,
        LockState::Absent | LockState::Current(_)
    ) {
        return Ok(());
    }
    let _held = hold_lock_file(lock_dir)?;
    let reason = match read_lock_state(&path)? {
        LockState::Absent | LockState::Current(_) => return Ok(()),
        LockState::Migrated(mut lock) => {
            record_declared_refs(&mut lock, &LockScope::at(lock_dir.to_path_buf())?);
            write_held(&path, &lock, run)?;
            eprintln!(
                "warning: refreshed {} (migrated from an older wado)",
                path.display()
            );
            return Ok(());
        }
        LockState::Unreadable(reason) => reason,
    };
    match resolve_lock(&LockScope::at(lock_dir.to_path_buf())?).await {
        Ok(lock) => {
            write_held(&path, &lock, run)?;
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
/// `scope` declares it by. An older wado recorded none, and kept a ref's pin
/// whatever the ref; the ref declared now is the one the pin was kept for.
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
        if package.resolved_ref.is_some()
            && package.git_ref.is_none()
            && let Some(git_ref) = declared.get(&package.id)
        {
            package.git_ref = Some((*git_ref).to_string());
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
    let provider = FilesystemProvider::new(scope.dir.clone());
    let roots: Vec<(&Manifest, &str)> = scope
        .packages
        .iter()
        .map(|(relative, manifest)| (manifest, relative.as_str()))
        .collect();
    wado_manifest::resolve_together(&roots, pinned, &provider)
        .await
        .map_err(|e| format!("resolving dependencies: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    // A lock is written only once the scope's members are found: a workspace
    // whose members cannot be listed leaves an older wado's lock as it was.
    #[test]
    fn a_scope_whose_members_cannot_be_found_keeps_its_lock() {
        let tmp = tempfile::tempdir().unwrap();
        let legacy = "version = 1\ndeps-hash = \"\"\n";
        fs::write(tmp.path().join(LOCK_FILENAME), legacy).unwrap();
        fs::write(tmp.path().join("wado-workspace.toml"), "[workspace\n").unwrap();
        assert!(matches!(
            read_lock_state(&tmp.path().join(LOCK_FILENAME)).unwrap(),
            LockState::Migrated(_)
        ));

        let repaired = futures::executor::block_on(repair_scope_lock(tmp.path(), &RunCache::new()));

        assert!(repaired.is_err());
        let lock = fs::read_to_string(tmp.path().join(LOCK_FILENAME)).unwrap();
        assert_eq!(lock, legacy);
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
        let mut lock = LockScope::at(tmp.path().to_path_buf())
            .unwrap()
            .empty_lock();
        lock.build_dependencies.push(LockedPackage::registry(
            GALE.to_string(),
            "1.0.0".to_string(),
            "sha256:one".to_string(),
        ));
        fs::write(tmp.path().join(LOCK_FILENAME), lock.to_toml()).unwrap();
        tmp
    }

    #[test]
    fn a_generator_pin_a_requirement_admits_is_kept_offline() {
        let tmp = package_pinning_gale("^1.0.0");
        let pins =
            futures::executor::block_on(keep_generator_pins(tmp.path(), &RunCache::new())).unwrap();
        assert_eq!(
            (pins[GALE].version.as_str(), pins[GALE].integrity.as_deref()),
            ("1.0.0", Some("sha256:one"))
        );
    }

    #[test]
    fn a_build_records_the_generator_pin_it_selects() {
        let tmp = package_pinning_gale("^2.0.0");
        let moved =
            LockedPackage::registry(GALE.to_string(), "2.0.0".to_string(), "sha256:two".into());
        record_pins(
            tmp.path(),
            &RunCache::new(),
            Section::BuildDependencies,
            vec![moved],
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
            (pin.version.as_str(), pin.integrity.as_deref()),
            ("2.0.0", Some("sha256:two"))
        );
        assert!(lock.packages.is_empty());
    }
}
