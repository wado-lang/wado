//! Where a `[dependencies]` entry belongs, derived from the manifest and an
//! already-parsed `wado.lock`.
//!
//! Pure: coordinates, versions, and cache paths, no disk touched. Reading the
//! lock and checking what is there is `wado_lsp::host::discovery`'s job.

use std::path::{Path, PathBuf};

use crate::cache::{git_identity, package_directory, registry_cache_relative};
use crate::{
    DependencySource, GitPin, LockedPackage, Manifest, Package, Version, VersionSpecifier,
    registry_url,
};

/// A registry `[dependencies]` entry resolved to its exact lock-pinned version
/// and shared-cache location — the single source of truth shared by the LSP
/// (which reads the cache offline) and the CLI (which fetches a cold cache).
#[derive(Debug)]
pub struct RegistryComponentNeed {
    /// Manifest dependency key — the specifier the loader looks up.
    pub name: String,
    /// `oci://…` registry URL the component is pulled from.
    pub registry_url: String,
    /// `ns:pkg` coordinate.
    pub coordinate: String,
    /// What pins it: its version, and the digest of the manifest it is pulled
    /// by where the pin records one.
    pub pin: LockedPackage,
    /// Absolute path the component occupies in the shared cache.
    pub cache_path: PathBuf,
}

/// Every registry `[dependencies]` entry placed against an already-parsed lock.
/// `Err((name, reason))` explains why one cannot go offline (no registry in
/// scope, no lock pin, or no cache root).
pub fn registry_component_needs_locked(
    manifest: &Manifest,
    locked: &std::collections::BTreeMap<String, LockedPackage>,
    cache_root: Option<&Path>,
) -> Vec<Result<RegistryComponentNeed, (String, String)>> {
    manifest
        .dependencies
        .iter()
        .filter_map(|(name, dep)| match &dep.source {
            DependencySource::Registry {
                registry, package, ..
            } => Some(
                registry_component_need(
                    manifest,
                    name,
                    registry.as_deref(),
                    package,
                    locked,
                    cache_root,
                )
                .map_err(|reason| (name.clone(), reason)),
            ),
            _ => None,
        })
        .collect()
}

pub fn registry_component_need(
    manifest: &Manifest,
    name: &str,
    registry: Option<&str>,
    package: &str,
    locked: &std::collections::BTreeMap<String, LockedPackage>,
    cache_root: Option<&Path>,
) -> Result<RegistryComponentNeed, String> {
    let registry_url = registry_url(&manifest.registries, registry).ok_or_else(|| {
        let alias = registry.unwrap_or("default");
        format!("no `[registries].{alias}` for {package:?}")
    })?;
    // Match by the full lock id (`registry+<url>/<coordinate>`), not the bare
    // coordinate, so the same package hosted on two registries stays distinct.
    let id = registry_lock_id(registry_url, package);
    let pin = locked.get(&id).ok_or_else(|| {
        format!(
            "no version for {package:?}: not pinned by `wado.lock` and not in the cache; \
             run `wado fetch` (or `wado update` to pin it)"
        )
    })?;
    let cache_root =
        cache_root.ok_or_else(|| format!("no cache root for {package:?}; set `WADO_ROOT`"))?;
    let integrity = pin.integrity.as_deref().ok_or_else(|| {
        format!("the `wado.lock` pin of {package:?} records no digest; run `wado update`")
    })?;
    let relative = registry_cache_relative(registry_url, package, None, &pin.version, integrity)
        .ok_or_else(|| format!("cannot place {package:?} in the cache"))?;
    Ok(RegistryComponentNeed {
        name: name.to_string(),
        registry_url: registry_url.clone(),
        coordinate: package.to_string(),
        pin: pin.clone(),
        cache_path: cache_root.join(relative),
    })
}

/// The coordinate `namespace:name` a dependency key or specifier names, without
/// its `@version`. `None` for a `lib:` alias and a bare name, which name no
/// coordinate of their own.
#[must_use]
pub fn key_coordinate(key: &str) -> Option<&str> {
    let (namespace, _) = key.split_once(':')?;
    if namespace == "lib" {
        return None;
    }
    Some(
        key.split_once('@')
            .map_or(key, |(coordinate, _)| coordinate),
    )
}

/// Whether `package`, the `[package]` a dependency's source holds (`None` for
/// a single file), is every package the entry `key` names: its key's
/// coordinate, and the `package` a path source publishes as. `source` is
/// `None` for an entry with no manifest table, such as an inline git `use`.
///
/// # Errors
///
/// The reason, naming both coordinates, when one differs.
pub fn check_source_package(
    key: &str,
    source: Option<&DependencySource>,
    package: Option<&Package>,
) -> Result<(), String> {
    let published = match source {
        Some(DependencySource::Path {
            publish_source: Some(publish),
            ..
        }) => match &**publish {
            DependencySource::Registry { package, .. } => Some(package.as_str()),
            DependencySource::Git { .. }
            | DependencySource::Path { .. }
            | DependencySource::Workspace => None,
        },
        Some(_) | None => None,
    };
    for named in key_coordinate(key).into_iter().chain(published) {
        let Some(package) = package else {
            return Err(format!(
                "`{key}` names the package `{named}`, but its source is a single file, \
                 which declares none; name it with a `lib:` key"
            ));
        };
        let declared = package.unversioned_coordinate();
        if declared != named {
            return Err(format!(
                "`{key}` names the package `{named}`, but its source declares `{declared}`"
            ));
        }
    }
    Ok(())
}

/// The lock id a registry dependency pins under. One implementation, so a pin
/// derived from the cache lands where a lock-derived one would.
#[must_use]
pub fn registry_lock_id(registry_url: &str, package: &str) -> String {
    format!("registry+{registry_url}/{package}")
}

/// The lock id a git package pins under: its repository's identity, however
/// the URL is spelled, and its directory there, after a `#`. A URL with no
/// identity keeps its spelling without a scheme or a `user@`, so no id of today
/// reads as one an older wado wrote (see [`legacy_git_url`]). A `#` or a `%`
/// in the repository is percent-encoded, so the first `#` is the directory's.
#[must_use]
pub fn git_lock_id(url: &str, directory: Option<&str>) -> String {
    let repository = git_identity(url).unwrap_or_else(|| {
        let after_scheme = url.split_once("://").map_or(url, |(_, rest)| rest);
        let after_user = after_scheme
            .rsplit_once('@')
            .map_or(after_scheme, |(_, rest)| rest);
        after_user.trim_matches('/').to_string()
    });
    let repository = repository.replace('%', "%25").replace('#', "%23");
    match package_directory(directory) {
        Some(directory) => format!("git+{repository}#{directory}"),
        None => format!("git+{repository}"),
    }
}

/// The repository URL of a git lock id an older wado wrote,
/// `git+<url as written>/<dependency key>`; `None` for any other id. Only
/// that form holds a scheme, a `user@` or a leading `/`.
#[must_use]
pub fn legacy_git_url(id: &str) -> Option<&str> {
    let rest = id.strip_prefix("git+")?;
    let (url, _key) = rest.rsplit_once('/')?;
    let host = &url[..url.find('/').unwrap_or(url.len())];
    // An `@` or a `:` past the host is part of a path; ahead of the first `/`,
    // one opens a `user@` and the other closes an scp-like host.
    let as_written = url.contains("://") || host.contains(['@', ':']) || url.starts_with('/');
    (as_written && !rest.contains('#')).then_some(url)
}

/// The newest of `candidates` satisfying `specifier`. A candidate that is not
/// semver is skipped, so a stray cache directory resolves nothing.
pub fn best_matching_version<'a>(
    specifier: &str,
    candidates: impl IntoIterator<Item = &'a str>,
) -> Option<String> {
    let spec = VersionSpecifier::parse(specifier).ok()?;
    candidates
        .into_iter()
        .filter_map(|c| Version::parse(c).ok())
        .filter(|v| spec.matches(v))
        .max()
        .map(|v| v.to_string())
}

/// `lock id -> pin` for every git package of `packages`.
pub fn git_pins(packages: &[LockedPackage]) -> std::collections::BTreeMap<String, LockedPackage> {
    packages
        .iter()
        .filter(|pkg| pkg.resolved_ref.is_some())
        .map(|pkg| (pkg.id.clone(), pkg.clone()))
        .collect()
}

/// Whether a lock's `pin` still holds for what `source` declares: a ref's
/// commit for the ref that made it, and a release for a requirement its
/// version meets. A version that is not one meets nothing.
#[must_use]
pub fn admits(source: &DependencySource, pin: &LockedPackage) -> bool {
    let requirement = match source {
        DependencySource::Registry { version, .. } => version,
        DependencySource::Git {
            pin: GitPin::Version(version),
            ..
        } => {
            if pin.git_ref.is_some() {
                return false;
            }
            version
        }
        DependencySource::Git {
            pin: GitPin::Ref(git_ref),
            ..
        } => return pin.git_ref.as_ref() == Some(git_ref),
        DependencySource::Path { .. } | DependencySource::Workspace => {
            unreachable!("a path or workspace dependency takes no pin")
        }
    };
    match (
        VersionSpecifier::parse(requirement),
        Version::parse(&pin.version),
    ) {
        (Ok(spec), Ok(version)) => spec.matches(&version),
        (Ok(_) | Err(_), Err(_)) | (Err(_), Ok(_)) => false,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::Path;

    use super::{
        RegistryComponentNeed, admits, best_matching_version, check_source_package, git_lock_id,
        key_coordinate, legacy_git_url, registry_component_need,
    };
    use crate::{LockedPackage, Manifest};

    // A pin holds for the declaration that made it: a ref's commit for that
    // ref, and a release for a version it meets.
    #[test]
    fn a_pin_holds_for_the_declaration_that_made_it() {
        let source = |pin: &str| {
            let manifest: Manifest = format!(
                "[package]\nnamespace=\"acme\"\nname=\"app\"\nversion=\"0.1.0\"\n\n\
                 [dependencies]\n\"lib:x\" = {{ git = \"https://github.com/acme/x\", {pin} }}\n"
            )
            .parse()
            .unwrap();
            manifest.dependencies["lib:x"].source.clone()
        };
        let pinned = |git_ref: Option<&str>| LockedPackage {
            resolved_ref: Some("c1".to_string()),
            git_ref: git_ref.map(str::to_string),
            ..LockedPackage::registry(String::new(), "1.2.0".to_string(), String::new())
        };
        assert!(admits(&source("ref = \"main\""), &pinned(Some("main"))));
        assert!(!admits(&source("ref = \"dev\""), &pinned(Some("main"))));
        assert!(!admits(&source("ref = \"main\""), &pinned(None)));
        assert!(admits(&source("version = \"^1.0.0\""), &pinned(None)));
        assert!(!admits(
            &source("version = \"^1.0.0\""),
            &pinned(Some("main"))
        ));
        assert!(!admits(&source("version = \"^2.0.0\""), &pinned(None)));
    }

    #[test]
    fn a_key_names_a_coordinate_unless_it_is_an_alias() {
        assert_eq!(key_coordinate("acme:geo"), Some("acme:geo"));
        assert_eq!(key_coordinate("acme:geo@1.0.0"), Some("acme:geo"));
        assert_eq!(key_coordinate("lib:geo"), None);
        assert_eq!(key_coordinate("geo"), None);
    }

    /// The source and `[package]` of the dependency `key` in a manifest whose
    /// `[dependencies]` hold `entry`, its source declaring `declared`.
    fn checked(entry: &str, key: &str, declared: Option<&str>) -> Result<(), String> {
        let consumer: Manifest =
            format!("[package]\nnamespace=\"acme\"\nname=\"app\"\nversion=\"0.1.0\"\n\n[dependencies]\n{entry}\n")
                .parse()
                .unwrap();
        let package = declared.map(|coordinate| {
            let (namespace, name) = coordinate.split_once(':').unwrap();
            let manifest: Manifest = format!(
                "[package]\nnamespace=\"{namespace}\"\nname=\"{name}\"\nversion=\"1.2.0\"\n"
            )
            .parse()
            .unwrap();
            manifest.package.unwrap()
        });
        let source = &consumer.dependencies[key].source;
        check_source_package(key, Some(source), package.as_ref())
    }

    #[test]
    fn a_source_must_hold_the_package_its_key_names() {
        assert_eq!(
            checked(
                r#""acme:geo" = { path = "../geo" }"#,
                "acme:geo",
                Some("acme:geo")
            ),
            Ok(())
        );
        assert_eq!(
            checked(
                r#""acme:geo" = { path = "../geo" }"#,
                "acme:geo",
                Some("acme:map")
            ),
            Err(
                "`acme:geo` names the package `acme:geo`, but its source declares `acme:map`"
                    .to_string()
            )
        );
        assert_eq!(
            checked(r#""lib:geo" = { path = "../geo.wado" }"#, "lib:geo", None),
            Ok(())
        );
        assert_eq!(
            checked(r#""acme:geo" = { path = "../geo.wado" }"#, "acme:geo", None),
            Err(
                "`acme:geo` names the package `acme:geo`, but its source is a single file, \
                 which declares none; name it with a `lib:` key"
                    .to_string()
            )
        );
    }

    #[test]
    fn a_source_must_hold_the_package_it_publishes_as() {
        let entry = r#""lib:shared" = { path = "../shared", package = "wado-lang:shared", version = "^1.2.0" }"#;
        assert_eq!(
            checked(entry, "lib:shared", Some("wado-lang:shared")),
            Ok(())
        );
        assert_eq!(
            checked(entry, "lib:shared", Some("acme:other")),
            Err(
                "`lib:shared` names the package `wado-lang:shared`, but its source declares \
                 `acme:other`"
                    .to_string()
            )
        );
    }

    fn manifest_with_registry_dep() -> Manifest {
        "[package]\nnamespace=\"acme\"\nname=\"app\"\nversion=\"0.1.0\"\n\n\
         [registries]\ndefault=\"oci://ghcr.io\"\n\n\
         [dependencies]\n\"wado-lang:cm-catalog\" = { version = \"^0.1\" }\n"
            .parse()
            .unwrap()
    }

    fn locked(version: &str) -> BTreeMap<String, LockedPackage> {
        let id = "registry+oci://ghcr.io/wado-lang:cm-catalog".to_string();
        BTreeMap::from([(
            id.clone(),
            LockedPackage::registry(id, version.to_string(), "sha256:0123".to_string()),
        )])
    }

    fn need(
        locked: &BTreeMap<String, LockedPackage>,
        cache_root: Option<&Path>,
    ) -> Result<RegistryComponentNeed, String> {
        registry_component_need(
            &manifest_with_registry_dep(),
            "wado-lang:cm-catalog",
            None,
            "wado-lang:cm-catalog",
            locked,
            cache_root,
        )
    }

    #[test]
    fn a_git_lock_id_names_the_repository_and_directory() {
        assert_eq!(
            git_lock_id("git@GitHub.com:acme/mono.git", Some("packages/foo/")),
            "git+github.com/acme/mono#packages/foo"
        );
        assert_eq!(
            git_lock_id("https://github.com/acme/mono", None),
            "git+github.com/acme/mono"
        );
        assert_eq!(
            git_lock_id("https://user@example.com/repo/", None),
            "git+example.com/repo"
        );
        for root in [Some("."), Some("./"), Some("")] {
            assert_eq!(
                git_lock_id("https://github.com/acme/mono", root),
                "git+github.com/acme/mono"
            );
        }
        assert_eq!(
            git_lock_id("https://github.com/acme/mono", Some("./packages//foo/.")),
            "git+github.com/acme/mono#packages/foo"
        );
        // A `#` in the repository is no directory's.
        assert_ne!(
            git_lock_id("/tmp/acme/mono#packages/tool", None),
            git_lock_id("/tmp/acme/mono", Some("packages/tool"))
        );
        assert_eq!(
            git_lock_id("/tmp/acme/mono#x%23", None),
            "git+file/tmp/acme/mono%23x%2523"
        );
    }

    #[test]
    fn a_legacy_git_lock_id_is_told_from_one_of_today() {
        for (id, url) in [
            (
                "git+https://github.com/acme/mono.git/lib:foo",
                "https://github.com/acme/mono.git",
            ),
            (
                "git+git@github.com:acme/mono/bare",
                "git@github.com:acme/mono",
            ),
            ("git+/tmp/t/acme/greet/lib:greet", "/tmp/t/acme/greet"),
            ("git+/tmp/a@b/greet/lib:greet", "/tmp/a@b/greet"),
            (
                "git+git.example:acme/repo/lib:repo",
                "git.example:acme/repo",
            ),
        ] {
            assert_eq!(legacy_git_url(id), Some(url), "{id}");
        }
        for url in [
            "https://github.com/acme/mono",
            "file:///tmp/t/acme/greet",
            "https://user@example.com/repo",
            "/tmp/a@b/repo",
            "file:///tmp/a@b/repo",
            "git.example:acme/repo",
            "not a url",
        ] {
            for directory in [None, Some("packages/foo")] {
                let id = git_lock_id(url, directory);
                assert_eq!(legacy_git_url(&id), None, "{id}");
            }
        }
    }

    #[test]
    fn need_uses_the_lock_version_and_ghq_layout() {
        let n = need(&locked("0.1.0"), Some(Path::new("/cache"))).unwrap();
        assert_eq!(n.name, "wado-lang:cm-catalog");
        assert_eq!(n.coordinate, "wado-lang:cm-catalog");
        assert_eq!(n.pin.version, "0.1.0");
        assert_eq!(n.registry_url, "oci://ghcr.io");
        assert_eq!(
            n.cache_path,
            Path::new("/cache/ghcr.io/wado-lang/cm-catalog/0.1.0/sha256-0123/component.wasm")
        );
    }

    #[test]
    fn a_need_whose_pin_records_no_digest_asks_for_update() {
        let mut locked = locked("0.1.0");
        for pin in locked.values_mut() {
            pin.integrity = None;
        }
        let err = need(&locked, Some(Path::new("/cache"))).unwrap_err();
        assert!(err.contains("records no digest"), "{err}");
    }

    #[test]
    fn need_matches_by_full_lock_id_not_bare_coordinate() {
        // A different registry hosting the same coordinate must not match.
        let id = "registry+oci://other.io/wado-lang:cm-catalog".to_string();
        let other = BTreeMap::from([(
            id.clone(),
            LockedPackage::registry(id, "9.9.9".to_string(), "sha256:0123".to_string()),
        )]);
        let err = need(&other, Some(Path::new("/cache"))).unwrap_err();
        assert!(err.contains("wado update"), "{err}");
    }

    #[test]
    fn need_without_lock_pin_asks_for_update() {
        let err = need(&BTreeMap::new(), Some(Path::new("/cache"))).unwrap_err();
        assert!(err.contains("wado update"), "{err}");
    }

    #[test]
    fn best_matching_version_takes_the_newest_match() {
        assert_eq!(
            best_matching_version("^0.1", ["0.1.0", "0.1.9", "0.2.0"]),
            Some("0.1.9".to_string())
        );
        assert_eq!(best_matching_version("^0.1", ["0.0.29"]), None);
    }

    #[test]
    fn best_matching_version_skips_non_semver_candidates() {
        // A world segment (`core-kiln-generator`) sits beside the version
        // directories, so a cache listing carries names that are not versions.
        assert_eq!(
            best_matching_version("^1.0", ["core-kiln-generator", "1.2.0"]),
            Some("1.2.0".to_string())
        );
    }

    #[test]
    fn need_without_cache_root_asks_for_wado_root() {
        let err = need(&locked("0.1.0"), None).unwrap_err();
        assert!(err.contains("WADO_ROOT"), "{err}");
    }
}
