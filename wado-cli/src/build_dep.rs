//! Registry resolution for `[build-dependencies]` — the build-time Kiln
//! generator graph.
//!
//! A `[build-dependencies]` entry names a package whose `core:kiln/generator`
//! world is consumed as a generator. Unlike a `[dependencies]` library (pulled
//! from the bare repository), a generator is published to the package's
//! `core-kiln-generator` world sub-path, so both version selection and the
//! integrity digest resolve against that sub-path.
//!
//! These primitives are shared by `wado update` (write `[[build-dependency]]`
//! into the lock), `wado fetch` (pre-pull the generator component), and the Kiln
//! provider (resolve `module: "ns:name"` at compile time).

use std::path::Path;

use indexmap::IndexMap;
use wado_lsp::host::discovery::{PackageFiles, RootLock};

use wado_manifest::dependency::registry_lock_id;
use wado_manifest::{DependencySource, LockedPackage, Manifest, registry_url};

use crate::cache::generator_path;
use crate::oci;
use crate::registry::parse_version_tag;
use wado_host::atomic_write::write_atomic;

/// The specifier grammar lives with [`wado_compiler::kiln::GeneratorSpec`], the
/// type that carries it: the LSP resolves the same `module:` string against the
/// same `[build-dependencies]` table, off the compiler crate alone.
pub use wado_compiler::kiln::{GENERATOR_WORLD_FQ, SpecParts, parse_spec, spec_key};

/// The OCI repository sub-path a Kiln generator publishes to (`wado publish`
/// maps the `core:kiln/generator` world to this segment).
pub const GENERATOR_WORLD_SEGMENT: &str = "core-kiln-generator";

/// The highest version published at the generator's world sub-path matching
/// `req`. Tags are listed on the sub-path repository — which can be public on
/// GHCR while the bare repository is private.
pub async fn resolve_generator_version(
    registry_url: &str,
    package: &str,
    req: &str,
) -> Result<String, String> {
    let req = semver::VersionReq::parse(req)
        .map_err(|e| format!("invalid version requirement `{req}` for `{package}`: {e}"))?;
    let reference = oci::world_reference(registry_url, package, GENERATOR_WORLD_SEGMENT, "0.0.0")?;
    let tags = oci::list_tags(&reference)
        .await
        .map_err(|e| format!("listing versions of `{package}`: {e}"))?;
    tags.iter()
        .filter_map(|t| parse_version_tag(t))
        .filter(|v| req.matches(v))
        .max()
        .map(|v| v.to_string())
        .ok_or_else(|| format!("no published version of `{package}` matches `{req}`"))
}

/// A resolved build-dependency: the coordinate, its registry URL, and the chosen
/// version. The integrity digest is not read here (it needs an extra registry
/// round-trip and is only wanted by `wado update`); call [`ResolvedBuildDep::integrity`].
pub struct ResolvedBuildDep {
    pub coordinate: String,
    pub registry_url: String,
    pub version: String,
}

impl ResolvedBuildDep {
    /// The OCI reference of the generator component (world sub-path).
    pub fn reference(&self) -> Result<oci::OciReference, String> {
        oci::world_reference(
            &self.registry_url,
            &self.coordinate,
            GENERATOR_WORLD_SEGMENT,
            &self.version,
        )
    }

    /// The sub-path artifact's manifest digest — the lock's `integrity`. One
    /// registry round-trip; called by `wado update` only.
    pub async fn integrity(&self) -> Result<String, String> {
        oci::manifest_digest(&self.reference()?)
            .await
            .map_err(|e| format!("resolving integrity of `{}`: {e}", self.coordinate))
    }

    /// The lock entry for this build-dependency, given its integrity digest.
    #[must_use]
    pub fn locked_package(&self, integrity: String) -> LockedPackage {
        LockedPackage {
            id: registry_lock_id(&self.registry_url, &self.coordinate),
            version: self.version.clone(),
            url: None,
            resolved_ref: None,
            directory: None,
            integrity: Some(integrity),
            dev: false,
            // Record which world of the package is pinned; the entry path is
            // empty because a registry generator is a prebuilt component, not a
            // source tree.
            world: IndexMap::from([(GENERATOR_WORLD_FQ.to_string(), String::new())]),
            deps: Vec::new(),
        }
    }
}

/// Resolve every registry `[build-dependencies]` entry to its generator
/// coordinate + version. `locked` (`coordinate -> version`, from `wado.lock`)
/// pins the version without a registry listing when present; pass an empty map
/// to always resolve the highest matching version fresh. Path/git/workspace
/// build-deps are skipped (path generators are compiled from source, not pinned,
/// mirroring how path `[dependencies]` are not locked).
pub async fn resolve_build_dependencies(
    manifest: &Manifest,
    locked: &IndexMap<String, String>,
) -> Result<Vec<ResolvedBuildDep>, String> {
    let mut out = Vec::new();
    for (key, dep) in &manifest.build_dependencies {
        let DependencySource::Registry {
            registry,
            package,
            version,
        } = &dep.source
        else {
            continue;
        };
        let registry_url = registry_url(&manifest.registries, registry.as_deref())
            .cloned()
            .ok_or_else(|| {
                format!("build-dependency `{key}`: no registry in scope (set [registries].default)")
            })?;
        let chosen = match locked.get(package).cloned() {
            Some(v) => v,
            None => resolve_generator_version(&registry_url, package, version).await?,
        };
        out.push(ResolvedBuildDep {
            coordinate: package.clone(),
            registry_url,
            version: chosen,
        });
    }
    Ok(out)
}

/// Pull each resolved build-dependency's generator component into the shared
/// `~/wado/` cache, the location the Kiln provider reads at compile time.
/// Returns the number pulled.
pub async fn fetch_build_dependencies(resolved: &[ResolvedBuildDep]) -> Result<usize, String> {
    for dep in resolved {
        let out = generator_path(&dep.registry_url, &dep.coordinate, &dep.version)?;
        if out.is_file() {
            continue;
        }
        let bytes = oci::pull_component(&dep.reference()?).await.map_err(|e| {
            format!(
                "fetching generator `{}@{}`: {e}",
                dep.coordinate, dep.version
            )
        })?;
        write_atomic(&out, &bytes).map_err(|e| format!("writing {}: {e}", out.display()))?;
    }
    Ok(resolved.len())
}

/// Read the locked generator versions (`coordinate -> version`) from the
/// `wado.lock` pinning the project, if present. Used by the provider to resolve
/// a `module: "ns:name"` spec deterministically without a registry version
/// listing; one a lock does not pin, unreadable or not, resolves live.
#[must_use]
pub fn locked_generator_versions(
    manifest_root: &Path,
    files: &dyn PackageFiles,
) -> IndexMap<String, String> {
    let mut out = IndexMap::new();
    let lock = RootLock::of(manifest_root, files);
    let Ok(Some(lock)) = lock.get() else {
        return out;
    };
    for pkg in &lock.build_dependencies {
        // A build-dep lock id is `registry+<url>/<ns>:<pkg>`; the coordinate is
        // the `<ns>:<pkg>` tail after the last `/`.
        if let Some((_, coordinate)) = pkg.id.rsplit_once('/') {
            out.insert(coordinate.to_string(), pkg.version.clone());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use wado_lsp::host::discovery::Disk;
    use wado_manifest::LOCK_FILENAME;

    #[test]
    fn resolved_build_dep_locked_package_pins_integrity_and_world() {
        let dep = ResolvedBuildDep {
            coordinate: "wado-lang:gale".to_string(),
            registry_url: "oci://ghcr.io".to_string(),
            version: "0.0.9".to_string(),
        };
        let pkg = dep.locked_package("sha256:abc".to_string());
        assert_eq!(pkg.id, "registry+oci://ghcr.io/wado-lang:gale");
        assert_eq!(pkg.version, "0.0.9");
        assert_eq!(pkg.integrity.as_deref(), Some("sha256:abc"));
        assert!(pkg.world.contains_key(GENERATOR_WORLD_FQ));
    }

    #[test]
    fn locked_generator_versions_reads_build_dependency_section() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(LOCK_FILENAME),
            "version = 1\ndeps-hash = \"sha256:x\"\n\n\
             [[build-dependency]]\n\
             id = \"registry+oci://ghcr.io/wado-lang:gale\"\n\
             version = \"0.0.9\"\n\
             integrity = \"sha256:abc\"\n\
             deps = []\n",
        )
        .unwrap();
        let versions = locked_generator_versions(dir.path(), &Disk);
        assert_eq!(
            versions.get("wado-lang:gale").map(String::as_str),
            Some("0.0.9")
        );
    }
}
