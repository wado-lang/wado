//! `wado update` — resolve the project's dependency graph and write `wado.lock`.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::{fs, io};

use wado_host::atomic_write::write_atomic;
use wado_lsp::host::discovery::{Disk, RootLock, lock_dir, nearest_manifest_dir};
use wado_manifest::{LOCK_FILENAME, LockFile, LockedPackage, Manifest};

use crate::args::{self, CliExit};
use crate::build_dep::resolve_build_dependencies;
use crate::manifest::{LockScope, hold_lock_file};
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
    let scope = LockScope::of_current_dir()?;
    let (lock_path, count) = write_lock(&scope).await.map_err(CliExit::error)?;
    eprintln!("Locked {count} package(s) → {}", lock_path.display());
    Ok(())
}

/// Resolve `scope` afresh and write its lock, answering where and how many
/// packages it pins.
///
/// # Errors
///
/// What resolving or writing fails with.
pub(crate) async fn write_lock(scope: &LockScope) -> Result<(PathBuf, usize), String> {
    let lock = resolve_lock(scope).await?;
    let lock_path = scope.lock_path();
    let count = lock.packages.len() + lock.build_dependencies.len();
    let _held = hold_lock_file(&scope.dir).map_err(|e| format!("holding wado.lock: {e}"))?;
    write_atomic(&lock_path, lock.to_toml().as_bytes())
        .map_err(|e| format!("writing wado.lock: {e}"))?;
    Ok((lock_path, count))
}

/// The lock `scope` resolves to afresh.
///
/// # Errors
///
/// What resolving fails with.
async fn resolve_lock(scope: &LockScope) -> Result<LockFile, String> {
    let packages = resolve_scope(scope).await?;
    // Build-dependencies resolve fresh (empty lock) so a new published version
    // is picked up, then each is pinned with its integrity digest.
    let mut build_dependencies: Vec<LockedPackage> = Vec::new();
    for (_, manifest) in &scope.packages {
        let resolved = resolve_build_dependencies(manifest, &indexmap::IndexMap::new())
            .await
            .map_err(|e| format!("resolving build-dependencies: {e}"))?;
        for dep in &resolved {
            let integrity = dep
                .integrity()
                .await
                .map_err(|e| format!("resolving build-dependencies: {e}"))?;
            let locked = dep.locked_package(integrity);
            if !build_dependencies
                .iter()
                .any(|b| b.id == locked.id && b.version == locked.version)
            {
                build_dependencies.push(locked);
            }
        }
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
/// does not pin yet, and warn that it was refreshed; a build in no package has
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
    let mut file = match fs::read_to_string(&path) {
        Ok(text) => text
            .parse::<LockFile>()
            .map_err(|e| format!("{}: {e}", path.display()))?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            LockScope::at(dir.to_path_buf())?.empty_lock()
        }
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    let mut added = Vec::new();
    for package in resolved {
        if !file.packages.iter().any(|p| p.id == package.id) {
            added.push(package.clone());
            file.packages.push(package);
        }
    }
    if added.is_empty() {
        return Ok(());
    }
    write_held(&path, &file, run)?;
    eprintln!(
        "warning: refreshed {}: pinned {:?}, which it did not pin yet",
        path.display(),
        ids(&added)
    );
    Ok(())
}

/// What a lock file's text calls for.
enum LockState {
    Current,
    Migrated(LockFile),
    /// Not a lock: a merge conflict or a hand edit leaves one.
    Unreadable(String),
}

/// Read the lock at `path`; `Current` where there is none.
///
/// # Errors
///
/// The file cannot be read for a reason other than its content.
fn read_lock_state(path: &Path) -> Result<LockState, String> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(LockState::Current),
        Err(e) if e.kind() == io::ErrorKind::InvalidData => {
            return Ok(LockState::Unreadable(e.to_string()));
        }
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    Ok(match LockFile::parse_migrating(&text) {
        Ok((_, false)) => LockState::Current,
        Ok((lock, true)) => LockState::Migrated(lock),
        Err(e) => LockState::Unreadable(e.to_string()),
    })
}

/// Refresh the lock pinning the package that holds `dir`, warning that it did,
/// where an older wado wrote it or its content is not a lock.
///
/// What an older wado wrote is written back as migrated, pins and all. One
/// that is not a lock is written afresh, best effort, and its remote pins are
/// recorded again by what the next build reads. Where the dependencies cannot
/// be resolved, the lock is removed, since it pinned nothing a build could
/// read. The lock is held from the read that decides to the write, so a
/// concurrent build's refresh is read, not overwritten.
///
/// # Errors
///
/// The lock's place or its packages cannot be read, or the lock cannot be
/// held, read, written or removed.
pub(crate) async fn refresh_lock(dir: &Path, run: &RunCache) -> Result<(), String> {
    let Some(root) = nearest_manifest_dir(dir, &Disk) else {
        return Ok(());
    };
    let lock_dir = lock_dir(&root, &Disk)?;
    let path = lock_dir.join(LOCK_FILENAME);
    if matches!(read_lock_state(&path)?, LockState::Current) {
        return Ok(());
    }
    let _held = hold_lock_file(&lock_dir)?;
    let reason = match read_lock_state(&path)? {
        LockState::Current => return Ok(()),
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
    match resolve_lock(&LockScope::at(lock_dir)?).await {
        Ok(lock) => {
            write_held(&path, &lock, run)?;
            eprintln!("warning: refreshed {} ({reason})", path.display());
        }
        Err(e) => {
            if let Err(e) = fs::remove_file(&path)
                && e.kind() != io::ErrorKind::NotFound
            {
                return Err(format!("{}: {e}", path.display()));
            }
            eprintln!(
                "warning: refreshed {} ({reason}) by removing it, as resolving failed: {e}",
                path.display()
            );
        }
    }
    Ok(())
}

/// Resolve every package of `scope` as one graph.
///
/// # Errors
///
/// What resolution fails with.
pub(crate) async fn resolve_scope(scope: &LockScope) -> Result<Vec<LockedPackage>, String> {
    let provider = FilesystemProvider::new(scope.dir.clone());
    let roots: Vec<(&Manifest, &str)> = scope
        .packages
        .iter()
        .map(|(relative, manifest)| (manifest, relative.as_str()))
        .collect();
    wado_manifest::resolve_together(&roots, &provider)
        .await
        .map_err(|e| format!("resolving dependencies: {e}"))
}
