//! `wado fetch` — download the project's dependencies.
//!
//! Resolves the dependency graph, keeping what the lock pins as a build keeps
//! it, pulls each registry package's Component Model artifact, and checks out
//! each git package with the submodules it reads.
//!
//! A registry dependency is a prebuilt component. At compile time the compiler
//! resolves `use … from "ns:pkg"` to a fetched component and composes it in
//! (see `dep_component`, which caches under the shared `~/wado/` tree). `wado
//! fetch` is a warm-the-cache convenience that pulls every component into that
//! same cache ahead of the build.

use std::fmt::Write as _;

use indexmap::IndexMap;

use crate::args::CliExit;
use crate::build_dep::{
    Generators, locked_generators, pull_generator, resolve_build_dependencies,
    resolve_source_generators,
};
use crate::dep_component::pull_component;
use crate::git::materialize_package;
use crate::knobs::GraphKnobs;
use crate::manifest::LockScope;
use crate::update::{record_fetched, resolve_scope, scope_lock_pins};
use wado_host::sync::joined;
use wado_lsp::host::discovery::{Disk, RootLock};
use wado_manifest::{LockedPackage, LockedSource, Manifest};

#[derive(Debug)]
pub struct FetchOptions {
    pub graph: GraphKnobs,
}

fn format_usage() -> String {
    let mut buf = String::new();
    writeln!(buf, "Usage: wado fetch [options]").unwrap();
    writeln!(buf).unwrap();
    writeln!(buf, "Download the project's registry dependencies.").unwrap();
    writeln!(buf).unwrap();
    writeln!(buf, "Options:").unwrap();
    write!(buf, "{}", GraphKnobs::only_options_help()).unwrap();
    buf
}

pub fn parse_args(mut parser: lexopt::Parser) -> Result<FetchOptions, CliExit> {
    let graph = GraphKnobs::parse_only(&mut parser, &format_usage())?;
    Ok(FetchOptions { graph })
}

pub async fn run(_opts: FetchOptions) -> Result<(), CliExit> {
    let scope = LockScope::of_current_dir().await?;
    let pinned = scope_lock_pins(&scope.dir).map_err(CliExit::error)?;
    let packages = resolve_scope(&scope, &pinned)
        .await
        .map_err(CliExit::error)?;

    fetch_packages(&packages).await.map_err(CliExit::error)?;

    // Build-dependencies are Kiln generators: a registry one published at its
    // package's `core-kiln-generator` world sub-path, pulled into the
    // generator cache, and a git one checked out with what it depends on. This
    // is best-effort: the provider still resolves lazily at compile time, so a
    // build-dependency that cannot be pre-fetched here (offline, missing
    // registry) is a warning, not a hard failure that would leave the
    // just-fetched `[dependencies]` orphaned. The `wado.lock` pin is preferred
    // over a live version listing.
    let locked = locked_generators(&RootLock::of(&scope.dir, &Disk));
    let generators = match fetch_generators(&scope, &locked).await {
        Ok(pins) => pins,
        Err(e) => {
            eprintln!("warning: skipping build-dependency pre-fetch: {e}");
            Vec::new()
        }
    };

    eprintln!("Fetched {} package(s)", packages.len() + generators.len());
    let read_generators: Vec<LockedPackage> = locked.into_values().collect();
    record_fetched(&scope.dir, packages, &pinned, generators, &read_generators)
        .map_err(CliExit::error)
}

/// Pull each registry package of `packages` by its digest, and check out each
/// git one at its commit.
async fn fetch_packages(packages: &[LockedPackage]) -> Result<(), String> {
    for package in packages {
        match &package.source {
            LockedSource::Registry { integrity } => {
                let (registry_url, coordinate, _name) = split_registry_id(&package.id)
                    .ok_or_else(|| format!("unexpected lock id {:?}", package.id))?;
                let out =
                    pull_component(registry_url, coordinate, &package.version, Some(integrity))
                        .await?;
                eprintln!("Fetched {coordinate}@{} → {out}", package.version);
            }
            LockedSource::Git(git) => {
                let (version, git_for_task) = (package.version.clone(), git.clone());
                let worktree = joined(
                    tokio::task::spawn_blocking(move || {
                        materialize_package(
                            &git_for_task.url,
                            &version,
                            &git_for_task.commit,
                            git_for_task.directory.as_deref(),
                        )
                    })
                    .await,
                )
                .map_err(|e| format!("materializing {}: {e}", package.id))?;
                eprintln!(
                    "Fetched {}@{} → {}",
                    git.url,
                    package.version,
                    worktree.display()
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
    let manifests: Vec<&Manifest> = scope.packages.iter().map(|(_, m)| m).collect();
    let mut pins = Vec::new();
    for dep in resolve_build_dependencies(&manifests, locked, Generators::All).await? {
        let path = pull_generator(&dep).await?;
        eprintln!(
            "Fetched {}@{} (generator) → {}",
            dep.coordinate,
            dep.version,
            path.display()
        );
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
