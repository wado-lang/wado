//! What tells one build of a binary from another without reading it: its size
//! and modification time, as ccache knows a compiler by default. Hashing the
//! contents costs seconds for a dev build, and every rebuild changes both
//! anyway.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

/// The identity of the file at `path`.
///
/// # Errors
///
/// Returns an error if the file's metadata cannot be read.
pub fn file_identity(path: &Path) -> io::Result<String> {
    let stat = fs::metadata(path)?;
    let modified = stat
        .modified()
        .expect("the platform reports a modification time");
    let nanos_since_epoch = match modified.duration_since(UNIX_EPOCH) {
        Ok(after) => i128::try_from(after.as_nanos()),
        Err(before) => i128::try_from(before.duration().as_nanos()).map(|nanos| -nanos),
    }
    .expect("a modification time within i128 nanoseconds of 1970");
    Ok(format!("{}-{nanos_since_epoch}", stat.len()))
}

/// The identity of the running binary. A rebuild beneath a long run replaces
/// the file at the binary's path, which then describes another one, so read it
/// when the run starts. On Linux it is read through the running image itself.
#[must_use]
pub fn running_binary() -> String {
    let exe = running_exe();
    file_identity(&exe)
        .unwrap_or_else(|e| panic!("reading the running binary {}: {e}", exe.display()))
}

#[cfg(target_os = "linux")]
fn running_exe() -> PathBuf {
    PathBuf::from("/proc/self/exe")
}

#[cfg(not(target_os = "linux"))]
fn running_exe() -> PathBuf {
    std::env::current_exe().expect("locating the running binary")
}
