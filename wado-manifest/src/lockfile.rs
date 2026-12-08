use std::collections::BTreeMap;
use std::fmt::{self, Write as _};
use std::str::FromStr;

use indexmap::IndexMap;
use serde::Deserialize;

use crate::dependency::{git_lock_id, legacy_git_url};

/// The lock file's name, in the package root beside `wado.toml`.
pub const LOCK_FILENAME: &str = "wado.lock";

/// A parsed `wado.lock` file.
///
/// As of WEP M9, `wado.lock` is pin-only: it contains `[[package]]`,
/// `[[build-dependency]]` and `[[remote]]` entries but no Kiln
/// generator-cache state. Per-invocation cache state lives next to the
/// generated outputs as `<output_dir>/<primary>.kiln.json`. Older
/// lockfiles that contain `[[generator-cache]]` sections still parse
/// cleanly — the unknown table is ignored — but newly written lockfiles
/// never emit it.
///
/// It carries no format version: a lock that cannot be read is written afresh,
/// and what an older wado wrote is migrated as it is read
/// ([`LockFile::parse_migrating`]).
#[derive(Debug, Clone, Default)]
pub struct LockFile {
    /// Resolved packages.
    pub packages: Vec<LockedPackage>,
    /// Resolved build dependencies (Kiln generator modules).
    pub build_dependencies: Vec<LockedPackage>,
    /// The digest each remote file was first read with, which every later
    /// read is held to.
    pub remotes: Vec<LockedRemote>,
}

/// A `[[remote]]` entry: the digest of the first `extent` bytes of `url`, or
/// of the whole file where `extent` is absent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockedRemote {
    pub url: String,
    pub extent: Option<u64>,
    /// `sha256:` and 64 lowercase hex digits.
    pub integrity: String,
}

/// Where a locked package is read from, exactly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LockedSource {
    /// A component pulled from its registry by the digest of its manifest:
    /// the package's own, or where `component` names a world, the component
    /// the package publishes for that world. The two are two artifacts at two
    /// digests, which one build may both take.
    Registry {
        integrity: String,
        component: Option<String>,
    },
    /// A package read from one commit of a git repository.
    Git(LockedGit),
}

impl LockedSource {
    /// What pins the package exactly: a registry package's digest, or a git
    /// package's commit.
    #[must_use]
    pub fn exact(&self) -> &str {
        match self {
            Self::Registry { integrity, .. } => integrity,
            Self::Git(git) => &git.commit,
        }
    }

    /// Where a git package is read from.
    #[must_use]
    pub fn git(&self) -> Option<&LockedGit> {
        match self {
            Self::Registry { .. } => None,
            Self::Git(git) => Some(git),
        }
    }
}

/// Where a locked git package is read from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockedGit {
    /// The repository URL as a manifest writes it, which the id, naming the
    /// repository however it is spelled, cannot fetch from.
    pub url: String,
    /// The commit SHA.
    pub commit: String,
    /// The `ref` a manifest declared, which `commit` is the commit of; absent
    /// where a `version` selected the commit.
    pub git_ref: Option<String>,
    /// The package's directory inside its repository; the root where absent.
    pub directory: Option<String>,
}

/// What one pin is a pin of: a package, or the component a registry package
/// publishes for a world. One build takes one pin of each.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PinKey {
    pub id: String,
    pub component: Option<String>,
}

impl fmt::Display for PinKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.component {
            Some(world) => write!(f, "{} ({world} component)", self.id),
            None => f.write_str(&self.id),
        }
    }
}

/// A single resolved package in the lock file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockedPackage {
    /// Resolved package id (e.g., `"registry+https://wa.dev/docs:regex"`).
    pub id: String,
    /// Exact resolved version.
    pub version: String,
    /// Where the package is read from, exactly.
    pub source: LockedSource,
    /// Whether this is a dev-only dependency.
    pub dev: bool,
    /// Whether no manifest of the lock's scope reaches the package: a `use`
    /// clause or a package outside the scope did. A build reaching another
    /// part of the scope does not reach it, so only `wado update` drops it.
    pub undeclared: bool,
    /// CM world FQ name → entry-point path, mirroring the manifest `[world]`
    /// table. Serialized as a `world = { ... }` inline table.
    pub world: IndexMap<String, String>,
    /// Dependencies as `"id@version"` references.
    pub deps: Vec<String>,
}

impl LockedPackage {
    /// The entry for a prebuilt registry component, pulled by `integrity`.
    #[must_use]
    pub fn registry(id: String, version: String, integrity: String) -> Self {
        Self::new(
            id,
            version,
            LockedSource::Registry {
                integrity,
                component: None,
            },
        )
    }

    /// What this pin is a pin of.
    #[must_use]
    pub fn key(&self) -> PinKey {
        PinKey {
            id: self.id.clone(),
            component: self.component().map(str::to_string),
        }
    }

    /// The world whose component this registry pin pulls, rather than the
    /// package's own.
    #[must_use]
    pub fn component(&self) -> Option<&str> {
        match &self.source {
            LockedSource::Registry { component, .. } => component.as_deref(),
            LockedSource::Git(_) => None,
        }
    }

    /// The entry for `id` at `version`, read from `source`, reached at run
    /// time from a manifest, and depending on nothing.
    #[must_use]
    pub fn new(id: String, version: String, source: LockedSource) -> Self {
        Self {
            id,
            version,
            source,
            dev: false,
            undeclared: false,
            world: IndexMap::new(),
            deps: Vec::new(),
        }
    }

    /// The digest a registry package is pulled by.
    #[must_use]
    pub fn integrity(&self) -> Option<&str> {
        match &self.source {
            LockedSource::Registry { integrity, .. } => Some(integrity),
            LockedSource::Git(_) => None,
        }
    }

    /// Where a git package is read from.
    #[must_use]
    pub fn git(&self) -> Option<&LockedGit> {
        self.source.git()
    }

    /// Mark this package reached the way `other`, one pin of it, is as well:
    /// at run time where either is, and from a manifest where either is.
    pub fn reached_as_well(&mut self, other: &Self) {
        self.dev &= other.dev;
        self.undeclared &= other.undeclared;
    }
}

impl FromStr for LockFile {
    type Err = LockFileError;

    fn from_str(toml_str: &str) -> Result<Self, Self::Err> {
        Self::parse_migrating(toml_str).map(|(lock, _)| lock)
    }
}

impl LockFile {
    /// Parse `toml_str`, migrating what an older wado wrote: the `version` and
    /// `deps-hash` headers, dropped, and a git id naming the repository by the URL as
    /// written, renamed to its identity, and every `deps` reference to it with
    /// it. Answers whether anything was migrated, for the caller to write the
    /// lock back.
    ///
    /// # Errors
    ///
    /// The text is not TOML, or lacks a required field.
    pub fn parse_migrating(toml_str: &str) -> Result<(Self, bool), LockFileError> {
        let raw: RawLockFile = toml::from_str::<RawLockFile>(toml_str)
            .map_err(|e| LockFileError::Toml(e.to_string()))?;
        let had_header = raw.version.is_some() || raw.deps_hash.is_some();

        let mut migrated = had_header;
        let mut convert = |raws: Option<Vec<RawLockedPackage>>| {
            raws.unwrap_or_default()
                .into_iter()
                .map(|raw| {
                    let (package, moved) = convert_locked_package(raw)?;
                    migrated |= moved;
                    Ok(package)
                })
                .collect::<Result<Vec<_>, LockFileError>>()
        };
        let mut packages = convert(raw.package)?;
        let mut build_dependencies = convert(raw.build_dependency)?;

        // `[[generator-cache]]` sections from older lockfiles are tolerated
        // but ignored — the new design (WEP M9) records that state in
        // `<output_dir>/<primary>.kiln.json`.

        let remotes = raw
            .remote
            .unwrap_or_default()
            .into_iter()
            .map(|raw| LockedRemote {
                url: raw.url,
                extent: raw.extent,
                integrity: raw.integrity,
            })
            .collect();

        let renamed = migrate_git_ids(&mut packages) | migrate_git_ids(&mut build_dependencies);
        Ok((
            LockFile {
                packages,
                build_dependencies,
                remotes,
            },
            migrated || renamed,
        ))
    }

    /// Add what `other` pins and this lock does not: a package or a
    /// build-dependency by its [`PinKey`], a remote by its URL and extent.
    /// This lock's pin wins where both pin one, reached as both reach it.
    pub fn absorb(&mut self, other: LockFile) {
        for (held, theirs) in [
            (&mut self.packages, other.packages),
            (&mut self.build_dependencies, other.build_dependencies),
        ] {
            for package in theirs {
                match held.iter_mut().find(|p| p.key() == package.key()) {
                    Some(held) => held.reached_as_well(&package),
                    None => held.push(package),
                }
            }
        }
        for remote in other.remotes {
            if !self
                .remotes
                .iter()
                .any(|r| r.url == remote.url && r.extent == remote.extent)
            {
                self.remotes.push(remote);
            }
        }
    }

    /// Serialize to deterministic TOML string.
    ///
    /// Packages are sorted by their [`PinKey`] then `version` for determinism.
    /// Build dependencies appear as `[[build-dependency]]` sections sorted the
    /// same way. As of WEP M9 the lockfile carries no Kiln generator-cache state.
    #[must_use]
    pub fn to_toml(&self) -> String {
        let mut out = String::new();
        out.push_str("# This file is auto-generated by wado. Do not edit manually.\n");
        for (section, header) in [
            (&self.packages, "[[package]]"),
            (&self.build_dependencies, "[[build-dependency]]"),
        ] {
            let mut sorted: Vec<&LockedPackage> = section.iter().collect();
            sorted.sort_by(|a, b| {
                a.key()
                    .cmp(&b.key())
                    .then_with(|| a.version.cmp(&b.version))
            });
            for pkg in sorted {
                write_locked_package(&mut out, pkg, header);
            }
        }

        let mut sorted_remotes: Vec<&LockedRemote> = self.remotes.iter().collect();
        sorted_remotes.sort_by(|a, b| a.url.cmp(&b.url).then_with(|| a.extent.cmp(&b.extent)));
        for remote in sorted_remotes {
            out.push_str("\n[[remote]]\n");
            let _ = writeln!(out, "url = {:?}", remote.url);
            if let Some(extent) = remote.extent {
                let _ = writeln!(out, "extent = {extent}");
            }
            let _ = writeln!(out, "integrity = {:?}", remote.integrity);
        }

        out
    }
}

fn write_locked_package(out: &mut String, pkg: &LockedPackage, header: &str) {
    out.push('\n');
    out.push_str(header);
    out.push('\n');
    let _ = writeln!(out, "id = {:?}", pkg.id);
    let _ = writeln!(out, "version = {:?}", pkg.version);
    match &pkg.source {
        LockedSource::Registry {
            integrity,
            component,
        } => {
            let _ = writeln!(out, "integrity = {integrity:?}");
            if let Some(world) = component {
                let _ = writeln!(out, "component = {world:?}");
            }
        }
        LockedSource::Git(git) => {
            let _ = writeln!(out, "url = {:?}", git.url);
            let _ = writeln!(out, "resolved-ref = {:?}", git.commit);
            if let Some(git_ref) = &git.git_ref {
                let _ = writeln!(out, "ref = {git_ref:?}");
            }
            if let Some(directory) = &git.directory {
                let _ = writeln!(out, "directory = {directory:?}");
            }
        }
    }
    if pkg.dev {
        out.push_str("dev = true\n");
    }
    if pkg.undeclared {
        out.push_str("undeclared = true\n");
    }
    if !pkg.world.is_empty() {
        out.push_str("world = { ");
        for (i, (fq, path)) in pkg.world.iter().enumerate() {
            if i > 0 {
                out.push_str(", ");
            }
            let _ = write!(out, "{fq:?} = {path:?}");
        }
        out.push_str(" }\n");
    }
    if pkg.deps.is_empty() {
        out.push_str("deps = []\n");
    } else {
        out.push_str("deps = [");
        for (i, dep) in pkg.deps.iter().enumerate() {
            if i > 0 {
                out.push_str(", ");
            }
            let _ = write!(out, "{dep:?}");
        }
        out.push_str("]\n");
    }
}

/// Errors from lock file parsing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LockFileError {
    /// TOML syntax error.
    Toml(String),
    /// Missing required field.
    MissingField { package_id: String, field: String },
    /// An id naming neither a registry nor a git package.
    UnknownSource { package_id: String },
}

impl fmt::Display for LockFileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LockFileError::Toml(msg) => write!(f, "lock file TOML error: {msg}"),
            LockFileError::MissingField { package_id, field } => {
                write!(f, "missing field `{field}` in lock file ({package_id})")
            }
            LockFileError::UnknownSource { package_id } => write!(
                f,
                "lock file id {package_id:?} begins with neither `registry+` nor `git+`"
            ),
        }
    }
}

impl std::error::Error for LockFileError {}

// --- Raw serde types ---

#[derive(Deserialize)]
struct RawLockFile {
    /// The format version an older wado wrote, read only to migrate it away.
    version: Option<serde::de::IgnoredAny>,
    /// The manifest hash an older wado wrote, read only to migrate it away.
    #[serde(rename = "deps-hash")]
    deps_hash: Option<serde::de::IgnoredAny>,
    package: Option<Vec<RawLockedPackage>>,
    #[serde(rename = "build-dependency")]
    build_dependency: Option<Vec<RawLockedPackage>>,
    // `[[generator-cache]]` from older lockfiles is silently ignored
    // since WEP M9. We accept the table without parsing its rows so old
    // checkouts still load cleanly.
    #[serde(rename = "generator-cache", default)]
    _generator_cache: Option<serde::de::IgnoredAny>,
    remote: Option<Vec<RawLockedRemote>>,
}

#[derive(Deserialize)]
struct RawLockedRemote {
    url: String,
    extent: Option<u64>,
    integrity: String,
}

#[derive(Deserialize)]
struct RawLockedPackage {
    id: Option<String>,
    version: Option<String>,
    url: Option<String>,
    #[serde(rename = "resolved-ref")]
    resolved_ref: Option<String>,
    #[serde(rename = "ref")]
    git_ref: Option<String>,
    directory: Option<String>,
    integrity: Option<String>,
    component: Option<String>,
    dev: Option<bool>,
    undeclared: Option<bool>,
    world: Option<IndexMap<String, String>>,
    deps: Option<Vec<String>>,
}

/// Rename each git id of `packages` an older wado wrote to the id it has
/// today, and every `deps` reference with it. Two old ids may name one
/// package, whose entries then fold into one. Answers whether anything was
/// renamed.
fn migrate_git_ids(packages: &mut Vec<LockedPackage>) -> bool {
    let renamed: BTreeMap<String, String> = packages
        .iter_mut()
        .filter_map(|package| {
            let url = legacy_git_url(&package.id)?;
            let directory = package.git().and_then(|git| git.directory.as_deref());
            let id = git_lock_id(url, directory);
            Some((std::mem::replace(&mut package.id, id.clone()), id))
        })
        .collect();
    if renamed.is_empty() {
        return false;
    }
    for package in packages.iter_mut() {
        for dep in &mut package.deps {
            if let Some((id, version)) = dep.rsplit_once('@')
                && let Some(renamed) = renamed.get(id)
            {
                *dep = format!("{renamed}@{version}");
            }
        }
    }
    let mut folded: Vec<LockedPackage> = Vec::with_capacity(packages.len());
    for package in packages.drain(..) {
        match folded
            .iter_mut()
            .find(|p| p.key() == package.key() && p.version == package.version)
        {
            Some(first) => first.reached_as_well(&package),
            None => folded.push(package),
        }
    }
    *packages = folded;
    true
}

fn convert_locked_package(raw: RawLockedPackage) -> Result<(LockedPackage, bool), LockFileError> {
    let id = raw.id.ok_or_else(|| LockFileError::MissingField {
        package_id: "(unknown)".to_string(),
        field: "id".to_string(),
    })?;
    let version = raw.version.ok_or_else(|| LockFileError::MissingField {
        package_id: id.clone(),
        field: "version".to_string(),
    })?;
    let missing = |field: &str| LockFileError::MissingField {
        package_id: id.clone(),
        field: field.to_string(),
    };
    let source = if id.starts_with("git+") {
        LockedSource::Git(LockedGit {
            url: raw
                .url
                .or_else(|| legacy_git_url(&id).map(str::to_string))
                .ok_or_else(|| missing("url"))?,
            commit: raw.resolved_ref.ok_or_else(|| missing("resolved-ref"))?,
            git_ref: raw.git_ref,
            directory: raw.directory,
        })
    } else if id.starts_with("registry+") {
        LockedSource::Registry {
            integrity: raw.integrity.ok_or_else(|| missing("integrity"))?,
            component: raw.component,
        }
    } else {
        return Err(LockFileError::UnknownSource { package_id: id });
    };
    let mut package = LockedPackage {
        id,
        version,
        source,
        dev: raw.dev.unwrap_or(false),
        undeclared: raw.undeclared.unwrap_or(false),
        world: raw.world.unwrap_or_default(),
        deps: raw.deps.unwrap_or_default(),
    };
    let migrated = migrate_component(&mut package);
    Ok((package, migrated))
}

/// Move the component an older wado recorded as a `world` of no entry path
/// into the source, where it is part of what the pin is a pin of. Answers
/// whether it moved one.
fn migrate_component(package: &mut LockedPackage) -> bool {
    let LockedSource::Registry { component, .. } = &mut package.source else {
        return false;
    };
    if component.is_some() {
        return false;
    }
    let mut worlds = package.world.iter();
    let (Some((world, entry)), None) = (worlds.next(), worlds.next()) else {
        return false;
    };
    if !entry.is_empty() {
        return false;
    }
    *component = Some(world.clone());
    package.world.clear();
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXAMPLE_LOCK: &str = r#"
# This file is auto-generated by wado. Do not edit manually.
[[package]]
id = "registry+https://wa.dev/docs:regex"
version = "0.1.2"
integrity = "sha256:a1b2c3d4e5f6"
world = { "wasi:cli/command" = "src/main.wado" }
deps = ["registry+https://wa.dev/docs:regex-utils@0.3.0"]

[[package]]
id = "registry+https://wa.dev/docs:regex-utils"
version = "0.3.0"
integrity = "sha256:f6e5d4c3b2a1"
deps = []

[[package]]
id = "git+https://github.com/user/router.git/user:router"
version = "1.0.2"
resolved-ref = "abc1234def5678901234567890abcdef12345678"
deps = ["registry+https://wa.dev/tools:utils@0.5.1"]
"#;

    #[test]
    fn parse_lock_file() {
        let lock: LockFile = EXAMPLE_LOCK.parse().unwrap();
        assert_eq!(lock.packages.len(), 3);

        let regex = &lock.packages[0];
        assert_eq!(regex.id, "registry+https://wa.dev/docs:regex");
        assert_eq!(regex.version, "0.1.2");
        assert_eq!(regex.integrity(), Some("sha256:a1b2c3d4e5f6"));
        assert!(!regex.dev);
        assert_eq!(regex.deps.len(), 1);
        assert_eq!(
            regex.world.get("wasi:cli/command").map(String::as_str),
            Some("src/main.wado")
        );

        let router = &lock.packages[2];
        assert!(router.git().is_some());
        assert!(router.world.is_empty());
    }

    #[test]
    fn roundtrip() {
        let lock: LockFile = EXAMPLE_LOCK.parse().unwrap();
        let serialized = lock.to_toml();
        let (reparsed, migrated) = LockFile::parse_migrating(&serialized).unwrap();
        assert!(!migrated, "{serialized}");
        assert_eq!(reparsed.packages.len(), lock.packages.len());
        // The `[world]` inline table survives the round trip. Packages are
        // re-sorted by id on serialize, so match by id rather than position.
        let regex = reparsed
            .packages
            .iter()
            .find(|p| p.id == "registry+https://wa.dev/docs:regex")
            .unwrap();
        assert_eq!(
            regex.world.get("wasi:cli/command").map(String::as_str),
            Some("src/main.wado")
        );
    }

    #[test]
    fn a_version_header_is_migrated_away() {
        let (lock, migrated) = LockFile::parse_migrating("version = 99\n").unwrap();
        assert!(migrated);
        assert!(!lock.to_toml().contains("version"));
    }

    #[test]
    fn a_deps_hash_header_is_migrated_away() {
        let (lock, migrated) = LockFile::parse_migrating("deps-hash = \"sha256:abc\"\n").unwrap();
        assert!(migrated);
        assert!(!lock.to_toml().contains("deps-hash"));
        let (_, migrated) = LockFile::parse_migrating(&lock.to_toml()).unwrap();
        assert!(!migrated);
    }

    #[test]
    fn a_legacy_git_id_is_migrated_with_what_names_it() {
        let (lock, migrated) = LockFile::parse_migrating(EXAMPLE_LOCK).unwrap();
        assert!(migrated);
        let router = lock
            .packages
            .iter()
            .find(|p| p.id == "git+github.com/user/router")
            .unwrap();
        assert_eq!(
            router.git().map(|git| git.url.as_str()),
            Some("https://github.com/user/router.git")
        );

        let toml = r#"
[[package]]
id = "git+https://github.com/acme/mono.git/lib:a"
version = "1.0.0"
resolved-ref = "abc"
directory = "packages/a"
deps = ["git+git@github.com:acme/mono.git/lib:b@1.0.0"]

[[package]]
id = "git+git@github.com:acme/mono.git/lib:b"
version = "1.0.0"
resolved-ref = "abc"
directory = "packages/b"
dev = true
deps = []

[[package]]
id = "git+ssh://git@github.com/acme/mono/b"
version = "1.0.0"
resolved-ref = "abc"
directory = "packages/b"
deps = []
"#;
        let (lock, migrated) = LockFile::parse_migrating(toml).unwrap();
        assert!(migrated);
        let entries: Vec<_> = lock
            .packages
            .iter()
            .map(|p| (p.id.as_str(), p.deps.clone(), p.dev))
            .collect();
        // One alias reaches `b` only from a test, the other from the build.
        assert_eq!(
            entries,
            [
                (
                    "git+github.com/acme/mono#packages/a",
                    vec!["git+github.com/acme/mono#packages/b@1.0.0".to_string()],
                    false
                ),
                ("git+github.com/acme/mono#packages/b", vec![], false),
            ]
        );
    }

    #[test]
    fn dev_dep_flag() {
        let toml = r#"
[[package]]
id = "git+https://gitlab.com/user/bench.git/bench-tool"
version = "0.1.0"
resolved-ref = "def5678901234567890abcdef12345678abc1234d"
dev = true
world = { "wasi:cli/command" = "src/main.wado" }
deps = []
"#;
        let lock: LockFile = toml.parse().unwrap();
        assert!(lock.packages[0].dev);
        assert_eq!(
            lock.packages[0]
                .world
                .get("wasi:cli/command")
                .map(String::as_str),
            Some("src/main.wado")
        );
    }

    #[test]
    fn absorbing_a_lock_keeps_the_pins_it_already_has() {
        let mut lock: LockFile = "[[package]]\n\
             id = \"registry+https://wa.dev/docs:regex\"\nversion = \"9.9.9\"\n\
             integrity = \"sha256:99\"\ndeps = []\n"
            .parse()
            .unwrap();
        lock.absorb(EXAMPLE_LOCK.parse().unwrap());
        let pinned: Vec<_> = lock
            .packages
            .iter()
            .map(|p| (p.id.as_str(), p.version.as_str()))
            .collect();
        assert_eq!(
            pinned,
            [
                ("registry+https://wa.dev/docs:regex", "9.9.9"),
                ("registry+https://wa.dev/docs:regex-utils", "0.3.0"),
                ("git+github.com/user/router", "1.0.2"),
            ]
        );
    }

    const GENERATOR_AND_LIBRARY: &str = "[[build-dependency]]\n\
         id = \"registry+oci://ghcr.io/w:grog\"\nversion = \"1.0.0\"\n\
         integrity = \"sha256:01\"\ncomponent = \"core:kiln/generator\"\ndeps = []\n\
         [[build-dependency]]\n\
         id = \"registry+oci://ghcr.io/w:grog\"\nversion = \"1.0.0\"\n\
         integrity = \"sha256:02\"\ndeps = []\n";

    #[test]
    fn a_component_and_its_package_are_two_pins_of_one_id() {
        let lock: LockFile = GENERATOR_AND_LIBRARY.parse().unwrap();
        let keys: Vec<_> = lock
            .build_dependencies
            .iter()
            .map(LockedPackage::key)
            .collect();
        assert_eq!(keys.len(), 2);
        assert_ne!(keys[0], keys[1]);
        let mut absorbed = LockFile::default();
        absorbed.absorb(lock.clone());
        assert_eq!(absorbed.build_dependencies.len(), 2, "absorbing keeps both");
        let again: LockFile = lock.to_toml().parse().unwrap();
        let integrity = |l: &LockFile| -> BTreeMap<_, _> {
            l.build_dependencies
                .iter()
                .map(|p| (p.key(), p.integrity().map(str::to_string)))
                .collect()
        };
        assert_eq!(integrity(&again), integrity(&lock));
    }

    #[test]
    fn a_component_an_older_wado_wrote_as_a_world_is_migrated() {
        let (lock, migrated) = LockFile::parse_migrating(
            "[[build-dependency]]\n\
             id = \"registry+oci://ghcr.io/w:grog\"\nversion = \"1.0.0\"\n\
             integrity = \"sha256:01\"\nworld = { \"core:kiln/generator\" = \"\" }\ndeps = []\n",
        )
        .unwrap();
        assert!(migrated);
        let pin = &lock.build_dependencies[0];
        assert_eq!(pin.component(), Some("core:kiln/generator"));
        assert!(pin.world.is_empty());
    }

    #[test]
    fn a_package_absorbed_is_dev_only_where_both_locks_say_so() {
        let lock_with = |dev: bool| -> LockFile {
            format!(
                "[[package]]\n\
                 id = \"registry+https://wa.dev/docs:regex\"\nversion = \"1.0.0\"\n\
                 integrity = \"sha256:10\"\ndev = {dev}\ndeps = []\n"
            )
            .parse()
            .unwrap()
        };
        for (held, other, dev) in [
            (true, false, false),
            (false, true, false),
            (true, true, true),
        ] {
            let mut lock = lock_with(held);
            lock.absorb(lock_with(other));
            assert_eq!(lock.packages[0].dev, dev, "{held} {other}");
        }
    }

    #[test]
    fn deterministic_output() {
        let lock = LockFile {
            packages: vec![
                LockedPackage::registry(
                    "registry+https://wa.dev/z:last".to_string(),
                    "1.0.0".to_string(),
                    "sha256:zzz".to_string(),
                ),
                LockedPackage::registry(
                    "registry+https://wa.dev/a:first".to_string(),
                    "0.1.0".to_string(),
                    "sha256:aaa".to_string(),
                ),
            ],
            build_dependencies: vec![],
            remotes: vec![],
        };
        let output = lock.to_toml();
        let pos_a = output.find("a:first").unwrap();
        let pos_z = output.find("z:last").unwrap();
        assert!(pos_a < pos_z, "packages should be sorted by id");
    }

    const EXAMPLE_KILN_LOCK: &str = r#"
[[package]]
id = "registry+https://wa.dev/docs:regex"
version = "0.1.2"
integrity = "sha256:aaa"
deps = []

[[build-dependency]]
id = "registry+https://wa.dev/tools:protoc-gen"
version = "2.3.0"
integrity = "sha256:bbb"
deps = []

[[build-dependency]]
id = "registry+https://wa.dev/tools:antlr-gen"
version = "1.0.0"
integrity = "sha256:ccc"
deps = []

[[generator-cache]]
invocation = "proto-greeter"
generator = "tools:protoc-gen@2.3.0"
primary = { path = "schemas/greeter.proto", hash = "sha256:schema1" }
options-hash = "sha256:opt1"
inputs = [
    { path = "schemas/common.proto", hash = "sha256:schema2" },
]
reads = [
    { path = "schemas/imported.proto", hash = "sha256:read1" },
    { path = "schemas/shared.proto", hash = "sha256:read2" },
]
outputs = [
    { path = "build/kiln/proto-greeter/greeter.wado", hash = "sha256:out1", entry = true },
    { path = "build/kiln/proto-greeter/types.wado", hash = "sha256:out2", entry = false },
]

[[generator-cache]]
invocation = "antlr-lang"
generator = "tools:antlr-gen@1.0.0"
primary = { path = "grammars/lang.g4", hash = "sha256:schema3" }
options-hash = "sha256:opt2"
inputs = []
outputs = [
    { path = "build/kiln/antlr-lang/parser.wado", hash = "sha256:out3", entry = true },
]
"#;

    #[test]
    fn parse_kiln_sections() {
        // Lockfile retains [[build-dependency]] only. Old [[generator-cache]]
        // sections are accepted for backward compatibility but yield no
        // observable state on `LockFile` (WEP M9).
        let lock: LockFile = EXAMPLE_KILN_LOCK.parse().unwrap();
        assert_eq!(lock.build_dependencies.len(), 2);

        let protoc = lock
            .build_dependencies
            .iter()
            .find(|p| p.id.contains("protoc-gen"))
            .unwrap();
        assert_eq!(protoc.version, "2.3.0");
    }

    #[test]
    fn roundtrip_drops_legacy_generator_cache() {
        let lock: LockFile = EXAMPLE_KILN_LOCK.parse().unwrap();
        let serialized = lock.to_toml();
        // The new serializer never emits [[generator-cache]] rows.
        assert!(
            !serialized.contains("[[generator-cache]]"),
            "to_toml() must not emit legacy [[generator-cache]] sections; got:\n{serialized}"
        );
        let reparsed: LockFile = serialized.parse().unwrap();
        assert_eq!(reparsed.build_dependencies.len(), 2);
    }

    #[test]
    fn deterministic_build_dependency_ordering() {
        let lock = LockFile {
            packages: vec![],
            build_dependencies: vec![
                LockedPackage::registry(
                    "registry+https://wa.dev/tools:z-gen".to_string(),
                    "1.0.0".to_string(),
                    "sha256:zzz".to_string(),
                ),
                LockedPackage::registry(
                    "registry+https://wa.dev/tools:a-gen".to_string(),
                    "0.1.0".to_string(),
                    "sha256:aaa".to_string(),
                ),
            ],
            remotes: vec![],
        };
        let output = lock.to_toml();
        let a_bd = output.find("tools:a-gen").unwrap();
        let z_bd = output.find("tools:z-gen").unwrap();
        assert!(a_bd < z_bd, "build-dependencies should be sorted by id");
    }

    #[test]
    fn remote_pins_round_trip_keyed_by_url_and_extent() {
        let text = r#"
[[remote]]
url = "https://example.com/m.onnx"
extent = 4096
integrity = "sha256:aa"

[[remote]]
url = "https://example.com/m.onnx"
integrity = "sha256:bb"
"#;
        let lock: LockFile = text.parse().unwrap();
        let reparsed: LockFile = lock.to_toml().parse().unwrap();
        let entries: Vec<_> = reparsed
            .remotes
            .iter()
            .map(|r| (r.url.as_str(), r.extent, r.integrity.as_str()))
            .collect();
        let url = "https://example.com/m.onnx";
        assert_eq!(
            entries,
            [(url, None, "sha256:bb"), (url, Some(4096), "sha256:aa")]
        );
    }
}
