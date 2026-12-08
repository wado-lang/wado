//! What `--locked` and `--offline` forbid this run: changing `wado.lock`, and
//! reaching the network for a dependency. Every writer of a lock and every
//! fetch asks here, so a flag cannot miss one.
//!
//! The setting is process-wide: `main` installs it once, before the
//! subcommand runs.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use wado_manifest::ProviderError;

static LOCKED: AtomicBool = AtomicBool::new(false);
static OFFLINE: AtomicBool = AtomicBool::new(false);
static REFUSED: AtomicBool = AtomicBool::new(false);

pub fn set_graph_access(locked: bool, offline: bool) {
    LOCKED.store(locked, Ordering::Relaxed);
    OFFLINE.store(offline, Ordering::Relaxed);
}

/// Allow a write to a lock, where `change` says what the write changes.
///
/// # Errors
///
/// `--locked` forbids it, said without naming the lock.
pub fn lock_may_change(change: &str) -> Result<(), String> {
    if LOCKED.load(Ordering::Relaxed) {
        REFUSED.store(true, Ordering::Relaxed);
        return Err(format!(
            "{change}, which --locked forbids; run `wado update` and commit the lock"
        ));
    }
    Ok(())
}

/// Whether `--locked` refused a change to a lock this run: the run fails,
/// whatever it made of the refusal.
pub fn lock_change_refused() -> bool {
    REFUSED.load(Ordering::Relaxed)
}

/// [`lock_may_change`] for the lock at `path`, whose error names it.
///
/// # Errors
///
/// As [`lock_may_change`].
pub fn lock_at_may_change(path: &Path, change: &str) -> Result<(), String> {
    lock_may_change(change).map_err(|e| format!("{}: {e}", path.display()))
}

/// [`network_may_be_reached`] for a dependency provider, whose resolution
/// takes what the lock pins where it cannot list.
///
/// # Errors
///
/// [`ProviderError::Offline`] where `--offline` forbids it.
pub fn provider_may_reach(target: &str) -> Result<(), ProviderError> {
    network_may_be_reached(target).map_err(|message| ProviderError::Offline { message })
}

/// Allow reaching `target` over the network.
///
/// # Errors
///
/// `--offline` forbids it.
pub fn network_may_be_reached(target: &str) -> Result<(), String> {
    if OFFLINE.load(Ordering::Relaxed) {
        return Err(format!(
            "{target} is not in the cache, and --offline forbids fetching it"
        ));
    }
    Ok(())
}
