//! The shared dependency cache: a ghq-style `~/wado/` tree (overridable by
//! `WADO_ROOT`) where fetched registry components live, keyed by their source
//! identity so every project shares one immutable copy instead of re-downloading
//! into each project's `build/`.
//!
//! Layout (CLI-subcommands WEP "Dependency Cache Layout"):
//!
//! ```text
//! {root}/{registry-host}/{namespace}/{name}/{version}/{algorithm}-{hex}/component.wasm
//! ```
//!
//! A Kiln generator caches under its package's `core-kiln-generator` world
//! sub-path (the location it publishes to), so a library component and a
//! generator of the same package share the tree without colliding.
//!
//! The path *layout* lives in [`wado_manifest::cache`] — pure, portable string
//! logic — and the `root` in [`wado_lsp::host::discovery::cache_root`], so the CLI (which
//! fetches) and the language server (which reads offline) resolve one identical
//! path. This module adds the concrete `PathBuf`s.

use crate::build_dep::GENERATOR_WORLD_SEGMENT;
use crate::compile::build_dir;
use crate::manifest::package_root;
use crate::run_cache::RunCache;
use std::fs;
use std::path::{Path, PathBuf};
use wado_host::user_config::{user_config, xdg_base_dir};
use wado_lsp::host::discovery::{PackageFiles, RootLock, absolute};

/// The dependency cache root: `$WADO_ROOT`, else `~/wado`. Shares the resolver
/// with the language server so both agree on where the cache lives.
pub fn root() -> Result<PathBuf, String> {
    wado_lsp::host::discovery::cache_root()
        .ok_or_else(|| "cannot locate the home directory; set WADO_ROOT".to_string())
}

/// Hold `name`, a file of the cache's `.locks/`, against every other holder, in
/// this process or another, until the returned file drops.
///
/// # Errors
///
/// The cache's root cannot be found, or the file cannot be opened or held.
pub fn hold(name: &str) -> Result<fs::File, String> {
    let path = root()?.join(".locks").join(name);
    wado_host::atomic_write::hold(&path).map_err(|e| format!("{}: {e}", path.display()))
}

/// Export the user config's `root` as `$WADO_ROOT` when that env var is unset,
/// so the shared [`wado_lsp::host::discovery::cache_root`] resolver (and the
/// embedded LSP server) observe the configured root. Config parsing lives in
/// the single native host, so the crates below it (`wado-manifest`, `wado-lsp`)
/// never pull a TOML parser. Precedence: an existing `$WADO_ROOT` wins; else
/// the config's `root`; else the built-in `~/wado` default applies downstream.
///
/// Must run before any threads start (call it at the top of `main`).
pub fn init_root_from_config() {
    if std::env::var_os("WADO_ROOT").is_some_and(|v| !v.is_empty()) {
        return;
    }
    let Some(root) = &user_config().root else {
        return;
    };
    // SAFETY: called at the start of `main`, before the tokio runtime (and any
    // other threads) are created, so there is no concurrent environment access.
    unsafe { std::env::set_var("WADO_ROOT", root) };
}

/// Where derived files outside any package go: `$XDG_CACHE_HOME/wado`, else
/// `~/.cache/wado`. Not the Wado [`root`], which holds dependencies a build
/// needs rather than what any build can recreate.
pub fn user_cache_dir() -> Option<PathBuf> {
    xdg_base_dir("XDG_CACHE_HOME", ".cache").map(|dir| dir.join("wado"))
}

/// The package a build belongs to: its lock pins the build, and its `build/`
/// holds what the build derives. The package the command builds for: the one
/// whose manifest declares the entry, the one `wado tool` runs a dependency
/// of, else the entry's own. `None` inside for a build in no package.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct BuildOwner(Option<PathBuf>);

impl BuildOwner {
    /// The package holding `entry`, read through `files`.
    #[must_use]
    pub fn of_entry(entry: &Path, files: &dyn PackageFiles) -> Self {
        let entry = absolute(entry);
        Self::of_dir(entry.parent().expect("an entry is a file"), files)
    }

    /// The package holding `dir`, read through `files`.
    #[must_use]
    pub fn of_dir(dir: &Path, files: &dyn PackageFiles) -> Self {
        Self(package_root(dir, files))
    }

    #[must_use]
    pub fn root(&self) -> Option<&Path> {
        self.0.as_deref()
    }

    /// The directory for the `kind` cache: `build/<kind>/` in the package, or
    /// `<user cache>/<kind>/` for a build in no package, so a script run from a
    /// shebang leaves nothing beside itself.
    #[must_use]
    pub fn derived_dir(&self, kind: &str) -> Option<PathBuf> {
        match self.root() {
            Some(root) => Some(build_dir(root).join(kind)),
            None => user_cache_dir().map(|dir| dir.join(kind)),
        }
    }

    /// The lock pinning the build, for a build of `run`: the package's, or for
    /// a build in no package, the one enclosing `base`, its entry's directory.
    #[must_use]
    pub fn lock(&self, base: &Path, run: &RunCache) -> RootLock {
        match self.root() {
            Some(root) => run.root_lock(root),
            None => run.enclosing_lock(base),
        }
    }

    /// [`Self::lock`], read through `files` outside a run.
    #[must_use]
    pub fn lock_in(&self, base: &Path, files: &dyn PackageFiles) -> RootLock {
        match self.root() {
            Some(root) => RootLock::of(root, files),
            None => RootLock::enclosing(base, files),
        }
    }
}

/// The directory holding each cached digest of a registry coordinate at a
/// version, under the shared [`root`].
pub fn component_dir(
    registry_url: &str,
    coordinate: &str,
    version: &str,
) -> Result<PathBuf, String> {
    version_dir_under_root(registry_url, coordinate, None, version)
}

/// The directory holding each cached digest of a Kiln generator component. A
/// generator publishes to its package's `core-kiln-generator` world sub-path,
/// so it caches under that same sub-path — sharing the tree with the package's
/// library component but never colliding with it.
pub fn generator_dir(
    registry_url: &str,
    coordinate: &str,
    version: &str,
) -> Result<PathBuf, String> {
    version_dir_under_root(
        registry_url,
        coordinate,
        Some(GENERATOR_WORLD_SEGMENT),
        version,
    )
}

fn version_dir_under_root(
    registry_url: &str,
    coordinate: &str,
    world_segment: Option<&str>,
    version: &str,
) -> Result<PathBuf, String> {
    let relative = wado_manifest::cache::registry_cache_version_relative(
        registry_url,
        coordinate,
        world_segment,
        version,
    )
    .ok_or_else(|| format!("cannot cache {coordinate}@{version} from {registry_url:?}"))?;
    Ok(root()?.join(relative))
}

#[cfg(test)]
mod tests {
    use crate::cache::{component_dir, generator_dir};
    use std::path::Path;

    // SAFETY: single-threaded test, env restored before returning.
    #[test]
    fn paths_hang_the_shared_layout_off_wado_root() {
        // The layout itself is covered in `wado_manifest::cache`; here just pin
        // that `root()` (env) composes with it. Serialised via one test to avoid
        // process-global env races.
        let prev = std::env::var_os("WADO_ROOT");
        unsafe { std::env::set_var("WADO_ROOT", "/custom/cache") };

        assert_eq!(
            component_dir("oci://ghcr.io", "docs:regex", "0.1.2").unwrap(),
            Path::new("/custom/cache/ghcr.io/docs/regex/0.1.2")
        );
        assert_eq!(
            generator_dir("oci://ghcr.io", "wado-lang:gale", "0.0.9").unwrap(),
            Path::new("/custom/cache/ghcr.io/wado-lang/gale/core-kiln-generator/0.0.9")
        );

        match prev {
            Some(v) => unsafe { std::env::set_var("WADO_ROOT", v) },
            None => unsafe { std::env::remove_var("WADO_ROOT") },
        }
    }
}
