//! Writing a file so no reader ever sees it half-written, and holding a lock
//! file so writers take turns.

use std::io::{self, Write as _};
use std::path::Path;

const STAGING_INFIX: &str = ".tmp-wado-";

/// The sibling [`write_atomic`] stages `file_name` in, unique per process and
/// per thread so two writers never rename away each other's temp.
pub fn staging_file_name(file_name: &str) -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);

    format!(
        "{file_name}{STAGING_INFIX}{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    )
}

#[must_use]
pub fn is_staging_file(file_name: &str) -> bool {
    file_name.contains(STAGING_INFIX)
}

/// Write `bytes` to `path` atomically. A crash or a concurrent writer can only
/// leave a stray staging file, never a half-written one the `is_file()` cache
/// check would then trust forever.
///
/// # Errors
///
/// Fails when the parent directory cannot be created or the file cannot be
/// written or renamed into place.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_file_name(staging_file_name(
        &path.file_name().unwrap_or_default().to_string_lossy(),
    ));
    // Synced first, so a crash never leaves the rename without the data.
    let staged = std::fs::File::create(&tmp)
        .and_then(|mut file| {
            file.write_all(bytes)?;
            file.sync_all()
        })
        .and_then(|()| std::fs::rename(&tmp, path));
    if staged.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    staged
}

/// Hold the file at `path` against every other holder, in this process or
/// another, until the returned file drops, so concurrent writers of what it
/// guards take turns.
///
/// # Errors
///
/// Fails when the parent directory cannot be created or the file cannot be
/// opened or held.
pub fn hold(path: &Path) -> io::Result<std::fs::File> {
    let file = open_hold(path)?;
    file.lock()?;
    Ok(file)
}

/// Hold the file at `path` as [`hold`] does, or `None` where another holder
/// has it now.
///
/// # Errors
///
/// As [`hold`].
pub fn try_hold(path: &Path) -> io::Result<Option<std::fs::File>> {
    let file = open_hold(path)?;
    held(file.try_lock(), file)
}

/// Hold the file at `path` alongside every other shared holder, against any
/// [`hold`] of it, until the returned file drops; `None` where such a hold has
/// it now.
///
/// # Errors
///
/// As [`hold`].
pub fn try_hold_shared(path: &Path) -> io::Result<Option<std::fs::File>> {
    let file = open_hold(path)?;
    held(file.try_lock_shared(), file)
}

fn held(
    locked: Result<(), std::fs::TryLockError>,
    file: std::fs::File,
) -> io::Result<Option<std::fs::File>> {
    match locked {
        Ok(()) => Ok(Some(file)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(e)) => Err(e),
    }
}

fn open_hold(path: &Path) -> io::Result<std::fs::File> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)
}

#[cfg(test)]
mod tests {
    use super::write_atomic;

    #[test]
    fn write_atomic_is_concurrency_safe_for_the_same_path() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ghcr.io/ns/pkg/0.1.0/component.wasm");
        let bytes: Vec<u8> = (0..4096).map(|i| (i % 251) as u8).collect();

        const THREADS: usize = 32;
        let barrier = std::sync::Barrier::new(THREADS);
        let results = std::thread::scope(|s| {
            let handles: Vec<_> = (0..THREADS)
                .map(|_| {
                    s.spawn(|| {
                        barrier.wait();
                        write_atomic(&path, &bytes)
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().unwrap())
                .collect::<Vec<_>>()
        });

        for r in &results {
            assert!(r.is_ok(), "a concurrent write_atomic failed: {r:?}");
        }
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
    }
}
