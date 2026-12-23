//! The seam a host lists a package's files through.
//!
//! An edit that renames a declaration reaches every file of its package, the
//! ones no editor has open included, so it needs the package's files listed:
//! its modules, and the Markdown whose `wado` blocks quote them. Which files
//! those are is the CLI's discovery (what git ignores is left out, and so is a
//! package nested inside), so `wado lsp` installs a lister and the server asks
//! it. A server with none, the wasm build or the browser, offers no such edit.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// The files of one package.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PackageSources {
    /// The module spec (`./src/a.wado`) of each `.wado` file, relative to the
    /// package's root.
    pub modules: Vec<String>,
    /// The path of each `.md` file.
    pub markdown: Vec<PathBuf>,
}

type Lister = Box<dyn Fn(&Path) -> Result<PackageSources, String> + Send + Sync>;

static LISTER: OnceLock<Lister> = OnceLock::new();

/// Install the process's lister: given a package's root directory, its files.
/// The first install wins, so a second call (a nested server, a test) leaves
/// the first in place.
pub fn set_lister(f: impl Fn(&Path) -> Result<PackageSources, String> + Send + Sync + 'static) {
    let _ = LISTER.set(Box::new(f));
}

/// Whether a lister is installed.
pub(crate) fn available() -> bool {
    LISTER.get().is_some()
}

/// The files of the package rooted at `root`; `None` where no lister is
/// installed.
pub(crate) fn list(root: &Path) -> Option<Result<PackageSources, String>> {
    LISTER.get().map(|lister| lister(root))
}
