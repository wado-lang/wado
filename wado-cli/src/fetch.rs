//! `wado fetch` — download the project's dependencies and build-dependencies.
//!
//! Resolves the dependency graph, keeping what the lock pins as a build keeps
//! it, pulls each registry package's Component Model artifact, and checks out
//! each git package with the submodules it reads. Generators are fetched as
//! [`fetch_generators`] says.
//!
//! A registry dependency is a prebuilt component. At compile time the compiler
//! resolves `use … from "ns:pkg"` to a fetched component and composes it in
//! (see `dep_component`, which caches under the shared `~/wado/` tree). `wado
//! fetch` is a warm-the-cache convenience that pulls every component into that
//! same cache ahead of the build.

use indexmap::IndexMap;

use crate::args::CliExit;
use crate::build_dep::{
    GENERATOR_WORLD_FQ, Generators, ResolvedBuildDep, locked_generators, pull_generator,
    resolve_build_dependencies, resolve_source_generators,
};
use crate::dep_component::pull_locked;
use crate::git::materialize_pinned;
use crate::knobs::GraphKnobs;
use crate::manifest::LockScope;
use crate::update::{record_fetched, resolve_scope, scope_lock_pins};
use wado_lsp::host::discovery::{Disk, RootLock};
use wado_manifest::{LockedPackage, LockedSource};

#[derive(Debug)]
pub struct FetchOptions {
    pub graph: GraphKnobs,
}

pub fn parse_args(mut parser: lexopt::Parser) -> Result<FetchOptions, CliExit> {
    let graph = GraphKnobs::parse_only(
        &mut parser,
        "fetch",
        "Download the project's dependencies and build-dependencies.",
    )?;
    Ok(FetchOptions { graph })
}

pub async fn run(_opts: FetchOptions) -> Result<(), CliExit> {
    let scope = LockScope::of_current_dir().await?;
    let pinned = scope_lock_pins(&scope.dir).map_err(CliExit::error)?;
    let packages = resolve_scope(&scope, &pinned)
        .await
        .map_err(CliExit::error)?;

    let undeclared = kept_undeclared(&pinned, &packages);
    fetch_packages(&packages).await.map_err(CliExit::error)?;
    fetch_packages(&undeclared).await.map_err(CliExit::error)?;

    // Build-dependencies are Kiln generators: a registry one published at its
    // package's `core-kiln-generator` world sub-path, pulled into the
    // generator cache, and a git one checked out with what it depends on. The
    // `wado.lock` pin is preferred over a live version listing. What was
    // fetched is recorded before a generator's failure is reported.
    let locked = locked_generators(&RootLock::of(&scope.dir, &Disk));
    let read_generators: Vec<LockedPackage> = locked.values().cloned().collect();
    let generators = async {
        let pins = fetch_generators(&scope, &locked).await?;
        let kept = kept_undeclared(&read_generators, &pins);
        fetch_build_pins(&kept).await?;
        Ok::<_, String>((pins, kept.len()))
    }
    .await;
    let fetched = generators
        .as_ref()
        .map_or(0, |(pins, kept)| pins.len() + kept);
    eprintln!(
        "Fetched {} package(s)",
        packages.len() + undeclared.len() + fetched
    );
    let generators = generators.map(|(pins, _)| pins);
    record_fetched(
        &scope.dir,
        packages,
        &pinned,
        generators.clone().unwrap_or_default(),
        &read_generators,
    )
    .map_err(CliExit::error)?;
    generators
        .map(drop)
        .map_err(|e| CliExit::error(format!("fetching build-dependencies: {e}")))
}

/// The pins of `read`, a section of the lock, that a build reached through no
/// manifest and `selected` lacks. The lock keeps each, so a build takes what
/// it pins, and it is fetched too.
fn kept_undeclared(read: &[LockedPackage], selected: &[LockedPackage]) -> Vec<LockedPackage> {
    read.iter()
        .filter(|pin| pin.undeclared && !selected.iter().any(|p| p.id == pin.id))
        .cloned()
        .collect()
}

/// Fetch each pin of the build-dependency section: a registry generator into
/// the generator cache, and a git one or a package one depends on as
/// [`fetch_packages`] does.
async fn fetch_build_pins(pins: &[LockedPackage]) -> Result<(), String> {
    for pin in pins {
        let registry = matches!(pin.source, LockedSource::Registry { .. });
        if registry && pin.world.contains_key(GENERATOR_WORLD_FQ) {
            fetch_generator(&ResolvedBuildDep::pinned(pin)).await?;
        } else {
            fetch_packages(std::slice::from_ref(pin)).await?;
        }
    }
    Ok(())
}

/// Pull the registry generator `dep` into the generator cache.
async fn fetch_generator(dep: &ResolvedBuildDep) -> Result<(), String> {
    let path = pull_generator(dep).await?;
    eprintln!(
        "Fetched {}@{} (generator) → {}",
        dep.coordinate,
        dep.version,
        path.display()
    );
    Ok(())
}

/// Pull each registry package of `packages` by its digest, and check out each
/// git one at its commit.
async fn fetch_packages(packages: &[LockedPackage]) -> Result<(), String> {
    for package in packages {
        match &package.source {
            LockedSource::Registry { integrity } => {
                let (coordinate, out) = pull_locked(package, integrity).await?;
                let out = out?;
                eprintln!("Fetched {coordinate}@{} → {out}", package.version);
            }
            LockedSource::Git(git) => {
                let dir = materialize_pinned(package)
                    .await
                    .map_err(|e| format!("materializing {}: {e}", package.id))?;
                eprintln!(
                    "Fetched {}@{} → {}",
                    git.url,
                    package.version,
                    dir.display()
                );
            }
        }
    }
    Ok(())
}

/// Resolve the build-dependencies of `scope` and fetch each: a registry
/// generator into the generator cache, a git one and what it depends on as
/// packages are. Answers the pin of each. Separated so `run` can treat a
/// failure as a non-fatal warning.
async fn fetch_generators(
    scope: &LockScope,
    locked: &IndexMap<String, LockedPackage>,
) -> Result<Vec<LockedPackage>, String> {
    let mut pins = Vec::new();
    for dep in resolve_build_dependencies(scope, &[], locked, Generators::All).await? {
        fetch_generator(&dep).await?;
        pins.push(dep.pin().await?);
    }
    let sources = resolve_source_generators(scope, &[], locked, Generators::All).await?;
    fetch_packages(&sources).await?;
    pins.extend(sources);
    Ok(pins)
}

/// Split a registry lock id `registry+<url>/<ns>:<pkg>` into its registry URL,
/// `ns:pkg` coordinate, and bare package name. Non-registry ids yield `None`.
pub(crate) fn split_registry_id(id: &str) -> Option<(&str, &str, &str)> {
    let rest = id.strip_prefix("registry+")?;
    let (registry_url, coordinate) = rest.rsplit_once('/')?;
    let (_namespace, name) = coordinate.split_once(':')?;
    Some((registry_url, coordinate, name))
}

#[cfg(test)]
mod tests {
    use super::split_registry_id;

    #[test]
    fn splits_a_registry_id() {
        let (url, coord, name) =
            split_registry_id("registry+oci://ghcr.io/wado-lang:cm-catalog").unwrap();
        assert_eq!(url, "oci://ghcr.io");
        assert_eq!(coord, "wado-lang:cm-catalog");
        assert_eq!(name, "cm-catalog");
    }

    #[test]
    fn splits_a_registry_id_with_prefix() {
        let (url, coord, name) = split_registry_id("registry+oci://ghcr.io/acme/ns:pkg").unwrap();
        assert_eq!(url, "oci://ghcr.io/acme");
        assert_eq!(coord, "ns:pkg");
        assert_eq!(name, "pkg");
    }

    #[test]
    fn ignores_non_registry_id() {
        assert!(split_registry_id("git+https://example.com/foo/ns:pkg").is_none());
    }
}
