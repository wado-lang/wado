//! The seam a host serves a package's files through.
//!
//! An edit that renames a declaration reaches every file of its package, the
//! ones no editor has open included, so it needs the package's files listed:
//! its modules, and the Markdown whose `wado` blocks quote them. Which files
//! those are is the CLI's discovery (what git ignores is left out, and so is a
//! package nested inside), and what a Markdown file's blocks are is Marl's
//! reading, which runs on wasmtime. So `wado lsp` installs both, and the server
//! asks them. A server with neither, the wasm build or the browser, offers no
//! such edit.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crate::markdown::FenceReader;

/// The files of one package.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PackageSources {
    /// The module spec (`./src/a.wado`) of each `.wado` file, relative to the
    /// package's root.
    pub modules: Vec<String>,
    /// The path of each `.md` file.
    pub markdown: Vec<PathBuf>,
}

/// What a host serves of a package.
#[derive(Clone, Copy)]
pub struct PackageHost {
    /// Given a package's root directory, its files.
    pub list: fn(&Path) -> Result<PackageSources, String>,
    pub fenced_blocks: FenceReader,
}

static HOST: OnceLock<PackageHost> = OnceLock::new();

/// Install the process's host. The first install wins, so a second call (a
/// nested server, a test) leaves the first in place.
pub fn install(host: PackageHost) {
    let _ = HOST.set(host);
}

/// The installed host, if any.
pub(crate) fn installed() -> Option<PackageHost> {
    HOST.get().copied()
}
