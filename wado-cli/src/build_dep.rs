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

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use indexmap::IndexMap;

use wado_compiler::kiln::GeneratorSpec;
use wado_manifest::dependency::{git_lock_id, registry_lock_id};
use wado_manifest::{
    DependencySource, LockedPackage, LockedSource, Manifest, Version, VersionSpecifier,
    registry_url,
};

use crate::cache::generator_dir;
use crate::dep_component::{inline_version_of, pull_pinned};
use crate::fetch::split_registry_id;
use crate::manifest::LockScope;
use crate::oci;
use crate::registry::FilesystemProvider;
use crate::registry::parse_version_tag;

/// The specifier grammar lives with [`wado_compiler::kiln::GeneratorSpec`], the
/// type that carries it: the LSP resolves the same `module:` string against the
/// same `[build-dependencies]` table, off the compiler crate alone.
pub use wado_compiler::kiln::{GENERATOR_WORLD_FQ, SpecParts, parse_spec, spec_key};

/// The OCI repository sub-path a Kiln generator publishes to (`wado publish`
/// maps the `core:kiln/generator` world to this segment).
pub const GENERATOR_WORLD_SEGMENT: &str = "core-kiln-generator";

/// The requirements `package` is declared with, parsed.
///
/// # Errors
///
/// A requirement is not one.
pub fn parse_requirements(
    package: &str,
    requirements: &[&str],
) -> Result<Vec<VersionSpecifier>, String> {
    requirements
        .iter()
        .map(|req| {
            VersionSpecifier::parse(req)
                .map_err(|e| format!("invalid version requirement `{req}` for `{package}`: {e}"))
        })
        .collect()
}

/// The highest version published at the generator's world sub-path matching
/// every one of `requirements`. Tags are listed on the sub-path repository —
/// which can be public on GHCR while the bare repository is private.
pub async fn resolve_generator_version(
    registry_url: &str,
    package: &str,
    requirements: &[VersionSpecifier],
) -> Result<String, String> {
    let reference = oci::world_reference(registry_url, package, GENERATOR_WORLD_SEGMENT, "0.0.0")?;
    let tags = oci::list_tags(&reference)
        .await
        .map_err(|e| format!("listing versions of `{package}`: {e}"))?;
    newest_matching(
        tags.iter().filter_map(|t| parse_version_tag(t)),
        requirements,
    )
    .map(|v| v.to_string())
    .ok_or_else(|| {
        let wanted: Vec<String> = requirements.iter().map(|r| format!("`{r}`")).collect();
        format!(
            "no published version of `{package}` matches {}",
            wanted.join(" and ")
        )
    })
}

fn newest_matching(
    versions: impl Iterator<Item = Version>,
    requirements: &[VersionSpecifier],
) -> Option<Version> {
    versions
        .filter(|v| requirements.iter().all(|r| r.matches(v)))
        .max()
}

/// The pin `locked`, a lock's build graph, holds of the generator component
/// of the registry package `id`, where its version meets every one of
/// `requirements`; a pin a requirement has moved past pins nothing.
#[must_use]
pub fn locked_version<'a>(
    locked: &'a [LockedPackage],
    id: &str,
    requirements: &[VersionSpecifier],
) -> Option<&'a LockedPackage> {
    generator_pin(locked, id).filter(|pin| {
        Version::parse(&pin.version).is_ok_and(|v| requirements.iter().all(|r| r.matches(&v)))
    })
}

/// The pin `locked`, a lock's build graph, holds of the generator component of
/// the registry package `id`, apart from any pin of the package itself.
fn generator_pin<'a>(locked: &'a [LockedPackage], id: &str) -> Option<&'a LockedPackage> {
    locked
        .iter()
        .find(|pin| pin.id == id && pin.component() == Some(GENERATOR_WORLD_FQ))
}

/// A resolved build-dependency: the coordinate, its registry URL, the chosen
/// version, and the digest a lock pin records for it.
#[derive(Clone)]
pub struct ResolvedBuildDep {
    pub coordinate: String,
    pub registry_url: String,
    pub version: String,
    pub integrity: Option<String>,
}

impl ResolvedBuildDep {
    /// The registry generator `pin` pins, at its version and digest.
    #[must_use]
    pub fn pinned(pin: &LockedPackage) -> Self {
        assert_eq!(pin.component(), Some(GENERATOR_WORLD_FQ));
        let (registry_url, coordinate, _) =
            split_registry_id(&pin.id).expect("a registry pin's id names its registry");
        Self {
            coordinate: coordinate.to_string(),
            registry_url: registry_url.to_string(),
            version: pin.version.clone(),
            integrity: pin.integrity().map(str::to_string),
        }
    }

    /// This one with the digest `locked` pins for its version: the one a lock
    /// records is what runs, whoever named the version.
    #[must_use]
    pub fn locked_in(self, locked: &[LockedPackage]) -> Self {
        let integrity = generator_pin(
            locked,
            &registry_lock_id(&self.registry_url, &self.coordinate),
        )
        .filter(|pin| pin.version == self.version)
        .and_then(|pin| pin.integrity().map(str::to_string));
        Self { integrity, ..self }
    }

    /// The OCI reference of the generator component (world sub-path).
    pub fn reference(&self) -> Result<oci::OciReference, String> {
        oci::world_reference(
            &self.registry_url,
            &self.coordinate,
            GENERATOR_WORLD_SEGMENT,
            &self.version,
        )
    }

    /// The lock entry pinning this build-dependency: the digest its pin
    /// records, else the one its tag names now.
    ///
    /// # Errors
    ///
    /// The registry cannot say the digest.
    pub async fn pin(&self) -> Result<LockedPackage, String> {
        let integrity = match &self.integrity {
            Some(integrity) => integrity.clone(),
            None => oci::manifest_digest(&self.reference()?)
                .await
                .map_err(|e| format!("resolving integrity of `{}`: {e}", self.coordinate))?,
        };
        Ok(self.locked_package(integrity))
    }

    /// The lock entry for this build-dependency, given its integrity digest.
    #[must_use]
    pub fn locked_package(&self, integrity: String) -> LockedPackage {
        LockedPackage::new(
            registry_lock_id(&self.registry_url, &self.coordinate),
            self.version.clone(),
            LockedSource::Registry {
                integrity,
                component: Some(GENERATOR_WORLD_FQ.to_string()),
            },
        )
    }
}

/// Resolve the registry `[build-dependencies]` entries of `scope` and of the
/// packages `beyond` it to one version per generator, which meets every
/// manifest's requirement of it: the members of a workspace, and the packages
/// a build of one reaches, run one generator at the version its lock pins.
/// `locked`, the lock's build graph, pins the version and digest without a
/// registry listing where it meets them; pass none to always resolve the
/// highest matching version fresh. A git entry is
/// [`resolve_source_generators`]'s, and a path one compiles from source, not
/// pinned, as a path `[dependencies]` entry is not locked.
///
/// # Errors
///
/// A requirement is invalid, or no published version meets them all.
pub(crate) async fn resolve_build_dependencies(
    scope: &LockScope,
    beyond: &[&Manifest],
    locked: &[LockedPackage],
    generators: Generators<'_>,
) -> Result<Vec<ResolvedBuildDep>, String> {
    let mut requirements: IndexMap<(String, String), Vec<String>> = IndexMap::new();
    let declaring = scope.packages.iter().map(|(_, manifest)| manifest);
    for manifest in declaring.chain(beyond.iter().copied()) {
        for (key, dep) in &manifest.build_dependencies {
            let DependencySource::Registry {
                registry,
                package,
                version,
            } = &dep.source
            else {
                continue;
            };
            let Some(registry_url) =
                registry_url(&manifest.registries, registry.as_deref()).cloned()
            else {
                // A build reaches a generator by its id, which an entry with
                // no registry has none of; its own clause reports the entry.
                if let Generators::Only(_) = generators {
                    continue;
                }
                return Err(format!(
                    "build-dependency `{key}`: no registry in scope (set [registries].default)"
                ));
            };
            let id = registry_lock_id(&registry_url, package);
            if generators.takes(&id) {
                let reqs = requirements
                    .entry((registry_url, package.clone()))
                    .or_insert_with(|| generators.required_of(&id).collect());
                reqs.push(version.clone());
            }
        }
    }
    let mut out = Vec::new();
    for ((registry_url, coordinate), reqs) in requirements {
        let reqs: Vec<&str> = reqs.iter().map(String::as_str).collect();
        let specs = parse_requirements(&coordinate, &reqs)?;
        out.push(select_generator(registry_url, coordinate, &specs, locked).await?);
    }
    Ok(out)
}

/// Which registry generators a resolution of build-dependencies selects.
#[derive(Clone, Copy)]
pub enum Generators<'a> {
    /// Every one declared: what a lock records and a fetch pulls.
    All,
    /// Those of these lock ids: what one build runs, which needs no other.
    /// Each maps to the versions its clauses name with `@`, which it must be.
    Only(&'a BTreeMap<String, BTreeSet<String>>),
}

impl Generators<'_> {
    fn takes(self, id: &str) -> bool {
        match self {
            Self::All => true,
            Self::Only(ids) => ids.contains_key(id),
        }
    }

    /// What the clauses of a build require of the generator `id`.
    fn required_of(self, id: &str) -> impl Iterator<Item = String> {
        let exact = match self {
            Self::All => None,
            Self::Only(ids) => ids.get(id),
        };
        exact.into_iter().flatten().map(|v| format!("={v}"))
    }
}

/// The lock id of the registry or git generator `manifest` declares as `key`.
#[must_use]
pub fn generator_id(manifest: &Manifest, key: &str) -> Option<String> {
    let source = &manifest.build_dependencies.get(key)?.source;
    match source {
        DependencySource::Registry {
            registry, package, ..
        } => {
            let url = registry_url(&manifest.registries, registry.as_deref())?;
            Some(registry_lock_id(url, package))
        }
        DependencySource::Git { .. } => git_generator_id(source),
        DependencySource::Path { .. } | DependencySource::Workspace => None,
    }
}

/// The version of `coordinate` meeting every one of `requirements`: the one
/// `locked` pins, with its digest, where it meets them, else the newest
/// published one.
///
/// # Errors
///
/// No pin meets them, and the registry lists no version that does.
pub async fn select_generator(
    registry_url: String,
    coordinate: String,
    requirements: &[VersionSpecifier],
    locked: &[LockedPackage],
) -> Result<ResolvedBuildDep, String> {
    let id = registry_lock_id(&registry_url, &coordinate);
    let (version, integrity) = match locked_version(locked, &id, requirements) {
        Some(pin) => (pin.version.clone(), pin.integrity().map(str::to_string)),
        None => (
            resolve_generator_version(&registry_url, &coordinate, requirements).await?,
            None,
        ),
    };
    Ok(ResolvedBuildDep {
        coordinate,
        registry_url,
        version,
        integrity,
    })
}

/// The generator a clause names, through the manifest governing its file.
#[derive(Clone)]
pub(crate) enum ClauseGenerator {
    /// The `[build-dependencies]` entry of this lock id, at the version the
    /// clause names with `@`, if it names one.
    Declared { id: String, exact: Option<String> },
    /// One no manifest declares, which the clause names by its own fields.
    Inline(ResolvedBuildDep),
}

impl ClauseGenerator {
    /// The lock id of the generator the clause runs.
    #[must_use]
    pub fn id(&self) -> String {
        match self {
            Self::Declared { id, .. } => id.clone(),
            Self::Inline(dep) => registry_lock_id(&dep.registry_url, &dep.coordinate),
        }
    }
}

/// The generator the clause naming `spec` runs, resolved through `manifest`,
/// which governs the clause's file as `declared_in` names it, if any does. A
/// path entry is the caller's to compile from source before asking.
///
/// # Errors
///
/// The clause names inline a generator the manifest declares, names one it
/// does not declare without naming it inline, or names it inline wrongly; or
/// the entry names no registry in reach or a source a generator cannot have.
pub(crate) fn clause_generator(
    spec: &GeneratorSpec,
    manifest: Option<&Manifest>,
    declared_in: &str,
) -> Result<ClauseGenerator, String> {
    let parts = parse_spec(&spec.spec);
    let declared = manifest.and_then(|m| Some((m, m.build_dependencies.get(parts.key)?)));
    let Some((manifest, dep)) = declared else {
        if spec.version.is_none() && spec.registry.is_none() && parts.version.is_none() {
            return Err(format!(
                "generator `{}` is not in the [build-dependencies] of {declared_in}",
                spec.spec
            ));
        }
        let registries = manifest.map(|m| &m.registries);
        return inline_generator(spec, registries.unwrap_or(&IndexMap::new()))
            .map(ClauseGenerator::Inline);
    };
    if spec.version.is_some() || spec.registry.is_some() {
        return Err(format!(
            "inline `version`/`registry` are not allowed for `{}`, which {declared_in} \
             declares in [build-dependencies] (manifest and inline are exclusive)",
            parts.key
        ));
    }
    let id = match &dep.source {
        DependencySource::Registry {
            registry, package, ..
        } => {
            let url = registry_url(&manifest.registries, registry.as_deref()).ok_or_else(|| {
                format!(
                    "{declared_in} has no `[registries].{}` for `{}`",
                    registry.as_deref().unwrap_or("default"),
                    parts.key
                )
            })?;
            registry_lock_id(url, package)
        }
        DependencySource::Git { url, directory, .. } => git_lock_id(url, directory.as_deref()),
        DependencySource::Path { .. } => {
            return Err(format!(
                "build-dependency `{}` of {declared_in} declares no `{GENERATOR_WORLD_FQ}` world",
                parts.key
            ));
        }
        DependencySource::Workspace => {
            return Err(format!(
                "build-dependency `{}` of {declared_in} must be a registry, git or path entry; \
                 a workspace source is not supported",
                parts.key
            ));
        }
    };
    Ok(ClauseGenerator::Declared {
        id,
        exact: parts.version.map(str::to_string),
    })
}

/// The generator a `use` site names inline as `spec`, at exactly the version it
/// names, from the registry it names, else the `default` of `registries`.
///
/// # Errors
///
/// No registry is in reach, or the version is missing or not exact.
fn inline_generator(
    spec: &GeneratorSpec,
    registries: &IndexMap<String, String>,
) -> Result<ResolvedBuildDep, String> {
    let parts = parse_spec(&spec.spec);
    let registry_url = spec
        .registry
        .clone()
        .or_else(|| registries.get("default").cloned())
        .ok_or_else(|| {
            format!(
                "generator `{}` names no registry, and no `[registries].default` is in reach",
                spec.spec
            )
        })?;
    let version = inline_version_of(parts.key, parts.version, spec.version.as_deref())
        .map_err(|message| format!("generator {message}"))?;
    Ok(ResolvedBuildDep {
        coordinate: parts.key.to_string(),
        registry_url,
        version,
        integrity: None,
    })
}

/// The git `[build-dependencies]` generators of `scope` and of the packages
/// `beyond` it that `generators` selects, and every package they depend on,
/// resolved as one graph by the solver `[dependencies]` are, keeping what
/// `locked` pins where a solution can and holding what the build has `taken`.
/// A generator compiles from its source, so this is its build's lock,
/// whatever lock its repository holds.
///
/// # Errors
///
/// What resolution fails with.
pub(crate) async fn resolve_source_generators(
    scope: &LockScope,
    beyond: &[&Manifest],
    locked: &[LockedPackage],
    taken: &[LockedPackage],
    generators: Generators<'_>,
) -> Result<Vec<LockedPackage>, String> {
    let generators_only = |(relative, manifest): (&'_ str, &Manifest)| {
        let dependencies: IndexMap<_, _> = manifest
            .build_dependencies
            .iter()
            .filter(|(_, dep)| {
                git_generator_id(&dep.source).is_some_and(|id| generators.takes(&id))
            })
            .map(|(key, dep)| (key.clone(), dep.clone()))
            .collect();
        (!dependencies.is_empty()).then(|| {
            let generators_only = Manifest {
                dependencies,
                dev_dependencies: IndexMap::new(),
                build_dependencies: IndexMap::new(),
                ..manifest.clone()
            };
            (generators_only, relative.to_string())
        })
    };
    let mut roots: Vec<(Manifest, String)> = scope
        .packages
        .iter()
        .map(|(relative, manifest)| (relative.as_str(), manifest))
        .filter_map(generators_only)
        .collect();
    let declaring = roots.len();
    // Only git sources are taken, which name no directory of their own, so a
    // package beyond the scope needs none.
    roots.extend(
        beyond
            .iter()
            .map(|manifest| ("", *manifest))
            .filter_map(generators_only),
    );
    if roots.is_empty() {
        return Ok(Vec::new());
    }
    let roots: Vec<(&Manifest, &str)> = roots.iter().map(|(m, dir)| (m, dir.as_str())).collect();
    let pinned: Vec<LockedPackage> = locked
        .iter()
        .filter(|pin| pin.component().is_none())
        .cloned()
        .collect();
    let provider = FilesystemProvider::new(scope.dir.clone());
    let solution = wado_manifest::resolve_with_beyond(&roots, None, &pinned, taken, &provider)
        .await
        .map_err(|e| format!("resolving git build-dependencies: {e}"))?;
    let declared: BTreeSet<&str> = (0..declaring)
        .flat_map(|root| solution.reached_by(root).map(|p| p.id.as_str()))
        .collect();
    Ok(solution
        .packages
        .iter()
        .map(|pin| LockedPackage {
            undeclared: !declared.contains(pin.id.as_str()),
            ..pin.clone()
        })
        .collect())
}

/// The lock id of the generator `source` names from git.
fn git_generator_id(source: &DependencySource) -> Option<String> {
    let DependencySource::Git { url, directory, .. } = source else {
        return None;
    };
    Some(git_lock_id(url, directory.as_deref()))
}

/// The lock entries of the generators `generators` selects among those of
/// `scope` and of `beyond`: each registry one with the digest
/// its pin records, else the one its tag names now, and each git one with what
/// it depends on, holding the packages the build has `taken`.
///
/// # Errors
///
/// A build-dependency cannot be resolved, or the registry cannot say a digest.
pub(crate) async fn pin_build_dependencies(
    scope: &LockScope,
    beyond: &[&Manifest],
    locked: &[LockedPackage],
    taken: &[LockedPackage],
    generators: Generators<'_>,
) -> Result<Vec<LockedPackage>, String> {
    let declared: BTreeSet<String> = scope
        .packages
        .iter()
        .flat_map(|(_, manifest)| {
            manifest
                .build_dependencies
                .keys()
                .filter_map(|key| generator_id(manifest, key))
        })
        .collect();
    let mut pins = Vec::new();
    let resolving = async {
        for dep in resolve_build_dependencies(scope, beyond, locked, generators).await? {
            let pin = dep.pin().await?;
            pins.push(LockedPackage {
                undeclared: !declared.contains(&pin.id),
                ..pin
            });
        }
        pins.extend(resolve_source_generators(scope, beyond, locked, taken, generators).await?);
        Ok(())
    };
    resolving
        .await
        .map_err(|e: String| format!("resolving build-dependencies: {e}"))?;
    Ok(pins)
}

/// Make the generator cache hold the component `pin` pins, pulled by its
/// digest unless the cache holds it, and return its path: where the Kiln
/// provider reads it at compile time.
///
/// # Errors
///
/// The registry or the cache fails.
pub async fn pull_generator(pin: &LockedPackage) -> Result<PathBuf, String> {
    let dep = ResolvedBuildDep::pinned(pin);
    let integrity = pin.integrity().expect("a registry pin records a digest");
    let version_dir = generator_dir(&dep.registry_url, &dep.coordinate, &dep.version)?;
    pull_pinned(&version_dir, || dep.reference(), integrity)
        .await
        .map_err(|e| {
            format!(
                "fetching generator `{}@{}`: {e}",
                dep.coordinate, dep.version
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use wado_lsp::host::discovery::{Disk, Graph, RootLock};
    use wado_manifest::LOCK_FILENAME;

    #[test]
    fn resolved_build_dep_locked_package_pins_integrity_and_world() {
        let dep = ResolvedBuildDep {
            coordinate: "wado-lang:gale".to_string(),
            registry_url: "oci://ghcr.io".to_string(),
            version: "0.0.9".to_string(),
            integrity: None,
        };
        let pkg = dep.locked_package("sha256:abc".to_string());
        assert_eq!(pkg.id, "registry+oci://ghcr.io/wado-lang:gale");
        assert_eq!(pkg.version, "0.0.9");
        assert_eq!(pkg.integrity(), Some("sha256:abc"));
        assert_eq!(pkg.component(), Some(GENERATOR_WORLD_FQ));
    }

    fn gale(version: &str, integrity: &str) -> LockedPackage {
        ResolvedBuildDep {
            coordinate: "wado-lang:gale".to_string(),
            registry_url: "oci://ghcr.io".to_string(),
            version: version.to_string(),
            integrity: None,
        }
        .locked_package(integrity.to_string())
    }

    #[test]
    fn a_generator_pin_is_not_its_packages_pin() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(LOCK_FILENAME),
            "[[build-dependency]]\n\
             id = \"registry+oci://ghcr.io/wado-lang:gale\"\nversion = \"0.0.9\"\n\
             integrity = \"sha256:library\"\ndeps = []\n\
             [[build-dependency]]\n\
             id = \"registry+oci://ghcr.io/wado-lang:gale\"\nversion = \"0.0.9\"\n\
             integrity = \"sha256:generator\"\ncomponent = \"core:kiln/generator\"\n\
             deps = []\n",
        )
        .unwrap();
        let locked = RootLock::of(dir.path(), &Disk)
            .in_graph(Graph::Build)
            .pinned_with_components();
        let pin = locked_version(&locked, "registry+oci://ghcr.io/wado-lang:gale", &[]).unwrap();
        assert_eq!(pin.integrity(), Some("sha256:generator"));
    }

    fn specs(requirements: &[&str]) -> Vec<VersionSpecifier> {
        parse_requirements("wado-lang:gale", requirements).unwrap()
    }

    #[test]
    fn an_inline_generator_at_a_locked_version_takes_the_locked_digest() {
        let locked = [gale("1.0.0", "sha256:locked")];
        let digest = |version: &str| {
            let spec = GeneratorSpec {
                spec: "wado-lang:gale".to_string(),
                version: Some(version.to_string()),
                registry: Some("oci://ghcr.io".to_string()),
                pin: None,
            };
            inline_generator(&spec, &IndexMap::new())
                .unwrap()
                .locked_in(&locked)
                .integrity
        };
        assert_eq!(digest("1.0.0").as_deref(), Some("sha256:locked"));
        assert_eq!(digest("2.0.0"), None);
    }

    /// The error naming the generator `spec` (with `version` beside it) of a
    /// clause in a file no manifest governs.
    fn inline_clause_error(spec: &str, version: Option<&str>) -> String {
        let spec = GeneratorSpec {
            spec: spec.to_string(),
            version: version.map(str::to_string),
            registry: Some("oci://127.0.0.1:1".to_string()),
            pin: None,
        };
        let Err(message) = clause_generator(&spec, None, "`main.wado`") else {
            panic!("{spec:?} resolved");
        };
        message
    }

    // An inline generator source names one version, as any inline source does:
    // with no lock to resolve a range, a range would move under the same source.
    #[test]
    fn an_inline_generator_version_is_exact() {
        for (spec, version, expected) in [
            ("ns:x", Some("^1.0.0"), "must be exact"),
            ("ns:x", None, "needs a version"),
            ("ns:x@1.0.0", Some("1.0.0"), "use one"),
        ] {
            let message = inline_clause_error(spec, version);
            assert!(message.contains(expected), "{spec} {version:?}: {message}");
        }
    }

    #[test]
    fn an_undeclared_generator_named_by_nothing_inline_is_not_in_build_dependencies() {
        let spec = GeneratorSpec::from("ns:x");
        let Err(message) = clause_generator(&spec, None, "`main.wado`") else {
            panic!("an undeclared generator resolved");
        };
        assert!(
            message.contains("is not in the [build-dependencies] of `main.wado`"),
            "{message}"
        );
    }

    #[test]
    fn latest_is_a_generator_requirement() {
        let versions = ["0.1.0", "2.0.0", "3.0.0-rc.1"].map(|v| Version::parse(v).unwrap());
        assert_eq!(
            newest_matching(versions.into_iter(), &specs(&["latest"])),
            Some(Version::parse("2.0.0").unwrap())
        );
    }

    #[test]
    fn one_version_meets_every_members_requirement() {
        let versions = ["1.0.0", "1.4.0", "2.0.0"].map(|v| Version::parse(v).unwrap());
        assert_eq!(
            newest_matching(versions.clone().into_iter(), &specs(&["^1.0.0", "latest"])),
            Some(Version::parse("1.4.0").unwrap())
        );
        assert_eq!(
            newest_matching(versions.into_iter(), &specs(&["=1.0.0", "=2.0.0"])),
            None
        );
    }

    #[test]
    fn a_pin_a_requirement_moved_past_pins_nothing() {
        let id = "registry+oci://ghcr.io/wado-lang:gale";
        let locked = [gale("1.0.0", "sha256:a")];
        let version = |req| locked_version(&locked, id, &specs(&[req])).map(|p| p.version.as_str());
        assert_eq!(version("^1.0.0"), Some("1.0.0"));
        assert_eq!(version("=2.0.0"), None);
    }
}
