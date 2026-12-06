//! `wado update` — resolve the project's dependency graph and write `wado.lock`.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::Path;
use std::{fs, io};

use wado_host::atomic_write::write_atomic;
use wado_lsp::host::discovery::{Disk, RootLock, nearest_manifest_dir, unchecked_lock_dir};
use wado_manifest::{LOCK_FILENAME, LockFile, LockedPackage, Manifest};

use crate::args::{self, CliExit};
use crate::build_dep::resolve_build_dependencies;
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
        let integrity = dep
            .integrity()
            .await
            .map_err(|e| format!("resolving build-dependencies: {e}"))?;
        build_dependencies.push(dep.locked_package(integrity));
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
    let ids = |packages: &[LockedPackage]| {
        packages
            .iter()
            .map(|p| p.id.clone())
            .collect::<BTreeSet<_>>()
    };
    let Some(dir) = lock.dir() else {
        eprintln!(
            "warning: resolved {:?} afresh, with no wado.lock to pin them",
            ids(&resolved)
        );
        return Ok(());
    };
    let _held = hold_lock_file(dir).map_err(|e| format!("holding wado.lock: {e}"))?;
    let path = dir.join(LOCK_FILENAME);
    let mut file = match read_lock_state(&path)? {
        LockState::Current(lock) | LockState::Migrated(lock) => lock,
        LockState::Absent => LockScope::at(dir.to_path_buf())?.empty_lock(),
        LockState::Unreadable(reason) => return Err(format!("{}: {reason}", path.display())),
    };
    let mut added = Vec::new();
    let mut moved = Vec::new();
    for package in resolved {
        match file.packages.iter_mut().find(|p| p.id == package.id) {
            None => {
                added.push(package.clone());
                file.packages.push(package);
            }
            Some(held)
                if (&held.version, &held.resolved_ref)
                    != (&package.version, &package.resolved_ref) =>
            {
                moved.push(package.clone());
                *held = package;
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
        LockState::Migrated(lock) => {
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
}
