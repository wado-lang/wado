//! Fetch registry dependencies as prebuilt Component Model artifacts and map
//! each specifier to its local `.wasm`, so the compiler resolves
//! `use { X } from "ns:pkg"` across the CM boundary (dependency-management
//! Phase 4). A registry dependency is a standalone component — unlike a path
//! dependency, which compiles into the consumer — so it is imported like a
//! `with { type: "wasm" }` asset, not compiled from source.
//!
//! Two source forms feed the same index:
//!
//! - A `[dependencies]` table entry ([`fetch_component_dependencies`]) —
//!   lock-pinned via [`wado_lsp::host::discovery::registry_component_needs`],
//!   keyed by the manifest specifier.
//! - An inline `use … from "ns:pkg@ver" with { registry }` clause
//!   ([`resolve_inline_component_dependencies`]) — an exact version, its
//!   digest pinned by the clause or the lock, keyed by the verbatim specifier.
//!
//! Components land in the shared `~/wado/` cache (see [`crate::cache`]) at the
//! path their digest names, so a present cache file is reused without a
//! re-pull, and every project shares one copy.

use std::path::{Path, PathBuf};

use indexmap::IndexMap;
use wado_compiler::ast::{ImportAttributes, UseDecl};
use wado_compiler::path::is_cwd_relative;
use wado_compiler::remote::{is_remote, pin_of};
use wado_lsp::host::discovery::{
    Graph, PackageFiles, RootLock, absolute, normalize_path, registry_component_needs,
    relative_path, take_needs,
};
use wado_manifest::cache::digest_component_relative;
use wado_manifest::dependency::{git_lock_id, git_package_version, registry_lock_id};
use wado_manifest::{
    DevDependencies, LockedGit, LockedPackage, LockedSource, Manifest, check_git_directory,
    registry_url, validate_dep_key,
};

use crate::cache::component_dir;
use crate::compiler_host::bind_once;
use crate::fetch::split_registry_id;
use crate::git::{fetch_manifest, materialize_entry, resolve_ref};
use crate::manifest::LockScope;
use crate::oci;
use crate::registry::FilesystemProvider;
use crate::update::resolve_scope_with;
use wado_host::atomic_write::write_atomic;
use wado_host::sync::joined;

/// How far a subcommand may go to acquire a dependency that the cache does not
/// already hold.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Acquisition {
    /// `compile` / `run` / `test` / `check` / `dump` / `wit`: fetch whatever is
    /// missing, resolving versions live where nothing pins them.
    Build,
    /// `query`: acquire as a build does, the lock refreshed with what it
    /// resolves, so a version listing happens once; but degrade a failure to an
    /// `unresolved` diagnostic instead of failing the command.
    Analysis,
}

/// What one group of dependencies resolved to and what it did not, each entry
/// keyed by the import name: a path, or a reason phrased for the `use` site.
#[derive(Debug, Default)]
pub struct Resolution {
    pub resolved: wado_compiler::hashmap::IndexMap<String, String>,
    pub unresolved: Vec<(String, String)>,
}

impl Resolution {
    /// Record what acquiring `name` came to: its path, or on
    /// [`Acquisition::Analysis`] the reason it failed.
    ///
    /// # Errors
    ///
    /// Why acquiring `name` failed, on [`Acquisition::Build`]; or that `name`
    /// already resolved to another path.
    fn add(
        &mut self,
        tier: Acquisition,
        name: String,
        acquired: Result<String, String>,
    ) -> Result<(), String> {
        match acquired {
            Ok(path) => bind_once(&mut self.resolved, name, path),
            Err(e) if tier == Acquisition::Analysis => {
                self.unresolved.push((name, e));
                Ok(())
            }
            Err(e) => Err(e),
        }
    }
}

/// Resolve and fetch every registry `[dependencies]` entry into the component
/// cache, returning `(specifier, absolute local .wasm path)` pairs keyed by the
/// manifest key the loader looks up (`ns:pkg` or a `lib:nick` alias).
///
/// Pin-first: when every registry dep is pinned — by `wado.lock`, or by what the
/// cache already holds — the version and cache path come from the pin and only a
/// cold entry is pulled. A dep nothing pins is resolved afresh, for `lock` to
/// record; on [`Acquisition::Analysis`] a resolution that fails leaves each
/// unpinned dep unresolved, with the reason.
pub async fn fetch_component_dependencies(
    manifest: &Manifest,
    dev: DevDependencies,
    manifest_dir: &std::path::Path,
    tier: Acquisition,
    lock: &RootLock,
    files: &dyn PackageFiles,
) -> Result<Resolution, String> {
    let needs = registry_component_needs(manifest, dev, lock);
    let mut unpinned_reason = None;
    if !needs.iter().all(Result::is_ok) {
        let preferred: Vec<LockedPackage> = needs.iter().flatten().map(|n| n.pin.clone()).collect();
        match resolve_afresh(manifest, dev, manifest_dir, lock, &preferred, files).await {
            Ok(packages) => return pull_resolved(manifest, dev, &packages, tier).await,
            Err(e) if tier == Acquisition::Analysis => unpinned_reason = Some(e),
            Err(e) => return Err(e),
        }
    }
    let mut out = Resolution::default();
    for need in take_needs(lock, needs) {
        let need = match need {
            Ok(need) => need,
            Err((name, reason)) => {
                out.unresolved
                    .push((name, unpinned_reason.clone().unwrap_or(reason)));
                continue;
            }
        };
        let pulled = pull_component(
            &need.registry_url,
            &need.coordinate,
            &need.pin.version,
            need.pin.integrity().expect("a registry need pins a digest"),
        )
        .await;
        out.add(tier, need.name, pulled)?;
    }
    Ok(out)
}

/// Pull the component of each registry package of `packages`, a resolution
/// of `manifest`'s graph for a lock that did not pin it all. Keyed by the
/// manifest specifier so a `lib:` alias resolves under its nickname. On
/// [`Acquisition::Analysis`] a pull that fails leaves its package unresolved,
/// with the reason, and the rest are pulled still.
async fn pull_resolved(
    manifest: &Manifest,
    dev: DevDependencies,
    packages: &[LockedPackage],
    tier: Acquisition,
) -> Result<Resolution, String> {
    let mut pulled = Vec::new();
    for package in packages {
        let Some(integrity) = package.integrity() else {
            continue;
        };
        let (_, component) = pull_locked(package, integrity).await?;
        pulled.push((package.id.as_str(), component));
    }
    bind_pulled(manifest, dev, pulled, tier)
}

/// Bind each package `pulled` names by lock id under the keys `manifest`
/// declares it by, as `dev` says. One it does not declare, reached through
/// another, binds no key, as no module of the package may import it; on
/// [`Acquisition::Build`] its pull must still have succeeded.
fn bind_pulled(
    manifest: &Manifest,
    dev: DevDependencies,
    pulled: Vec<(&str, Result<String, String>)>,
    tier: Acquisition,
) -> Result<Resolution, String> {
    let mut out = Resolution::default();
    for (id, component) in pulled {
        let keys = manifest_keys_of(manifest, dev, id);
        if keys.is_empty() {
            if tier == Acquisition::Build {
                component?;
            }
            continue;
        }
        for key in keys {
            out.add(tier, key.to_string(), component.clone())?;
        }
    }
    Ok(out)
}

/// Resolve the dependencies of the package at `root`, whose manifest is
/// `manifest`, afresh, with every package `lock` pins beside it, as `wado
/// update` resolves them, so one solution meets them all. What the build took
/// already is held, and what `lock` pins, then what is `preferred`, is kept
/// where a solution can. What they resolve goes to `lock` for the lock file
/// to record. A package no lock pins beside it, or one in a generator's graph,
/// resolves alone, its dev-dependencies aside where `dev` excludes them: they
/// are its own development's, which no build of another package reaches.
/// Answers what the dependencies the build imports, as `dev` says, reach, the
/// rest of the scope's resolution being for the lock alone.
///
/// # Errors
///
/// The lock or a manifest beside the package cannot be read, or resolution
/// fails.
pub(crate) async fn resolve_afresh(
    manifest: &Manifest,
    dev: DevDependencies,
    root: &Path,
    lock: &RootLock,
    preferred: &[LockedPackage],
    files: &dyn PackageFiles,
) -> Result<Vec<LockedPackage>, String> {
    let imported = match dev {
        DevDependencies::Imported => manifest.clone(),
        DevDependencies::Excluded => Manifest {
            dev_dependencies: IndexMap::new(),
            ..manifest.clone()
        },
    };
    let mut pinned = lock.pinned();
    pinned.extend_from_slice(preferred);
    let taken = lock.resolved();
    let alone = [(&imported, "")];
    let resolve_alone = async |roots: &[(&Manifest, &str)], beyond| {
        let provider = FilesystemProvider::new(root.to_path_buf());
        wado_manifest::resolve_with_beyond(roots, beyond, &pinned, &taken, &provider)
            .await
            .map_err(|e| format!("resolving dependencies: {e}"))
    };
    let (resolved, at) = match (lock.graph(), lock.dir()) {
        (Graph::Program, Some(dir)) => {
            let scope = LockScope::at(dir.to_path_buf(), files)?;
            let root = absolute(root);
            let member = scope
                .packages
                .iter()
                .position(|(relative, _)| normalize_path(&scope.dir.join(relative)) == root);
            // A non-member is built as a dependency of the scope, which
            // `Solution::reached_by` follows no dev edge of.
            assert!(
                member.is_some() || dev == DevDependencies::Excluded,
                "a package beyond its lock scope is built without its dev-dependencies"
            );
            let beyond = member.is_none().then(|| relative_path(&scope.dir, &root));
            let resolved = resolve_scope_with(
                &scope,
                beyond.as_deref().map(|relative| (&imported, relative)),
                &pinned,
                &taken,
            )
            .await;
            (resolved, member.unwrap_or(scope.packages.len()))
        }
        (Graph::Program, None) => {
            lock.get()?;
            (resolve_alone(&alone, None).await, 0)
        }
        // A generator's graph links no member's program, so no manifest of the
        // scope declares what the package reaches.
        (Graph::Build, _) => (resolve_alone(&[], Some(alone[0])).await, 0),
    };
    let resolved = resolved.map_err(|e| format!("{}: {e}", root.display()))?;
    let reached = resolved.reached_by(at, dev).cloned().collect();
    match lock.graph() {
        Graph::Program => lock.take_scope_resolution(resolved.packages),
        Graph::Build => lock.take(resolved.packages),
    }
    .map_err(|e| format!("{}: {e}", root.display()))?;
    Ok(reached)
}

/// The keys a build importing what `dev` says declares the registry package of
/// lock id `id` under (the bare coordinate, or a `lib:nick` whose `package` it
/// is), on the registry it is pulled from.
fn manifest_keys_of<'a>(manifest: &'a Manifest, dev: DevDependencies, id: &str) -> Vec<&'a str> {
    manifest
        .imported(dev)
        .filter(|(_, dep)| match &dep.source {
            wado_manifest::DependencySource::Registry {
                registry, package, ..
            } => registry_url(&manifest.registries, registry.as_deref())
                .is_some_and(|url| registry_lock_id(url, package) == id),
            wado_manifest::DependencySource::Path { .. }
            | wado_manifest::DependencySource::Git { .. }
            | wado_manifest::DependencySource::Workspace => false,
        })
        .map(|(key, _)| key.as_str())
        .collect()
}

/// Resolve every inline `use … from "ns:pkg@ver" with { registry }` clause
/// among `uses`, the imports of one package's modules (its manifest, when
/// present, supplies a default registry and enforces the inline-vs-
/// `[dependencies]` exclusivity), keyed by the verbatim specifier the loader
/// looks up, so a `@ver` pin round-trips.
///
/// Each clause names an exact version, pinned to a digest by its `integrity`,
/// else by `lock`. The build takes what it pulls, for the lock to record; a
/// file in no package has no lock, so its clause must write the pin.
pub async fn resolve_inline_component_dependencies(
    uses: &[&UseDecl],
    manifest: Option<&Manifest>,
    lock: &RootLock,
    tier: Acquisition,
) -> Result<Resolution, String> {
    let deps = collect_inline_deps(uses, manifest)?;
    let mut out = Resolution::default();
    for dep in deps {
        let pulled = pull_inline(&dep, lock).await;
        out.add(tier, dep.specifier, pulled)?;
    }
    Ok(out)
}

/// Pull the component `dep` names, by the digest its pin records, else by the
/// one its tag names now, and take that pin.
async fn pull_inline(dep: &InlineDep, lock: &RootLock) -> Result<String, String> {
    let id = registry_lock_id(&dep.registry_url, &dep.coordinate);
    let pinned = dep.integrity.clone().or_else(|| {
        lock.pinned()
            .into_iter()
            .find(|p| p.id == id && p.version == dep.version)
            .and_then(|p| p.integrity().map(str::to_string))
    });
    let integrity = if let Some(integrity) = pinned {
        integrity
    } else {
        let reference = oci::reference(&dep.registry_url, &dep.coordinate, &dep.version)?;
        let named = oci::manifest_digest(&reference).await;
        if lock.dir().is_none() {
            let write = match named {
                Ok(digest) => format!("`integrity: \"{digest}\"`"),
                Err(e) => format!("`integrity` (its tag's digest cannot be read: {e})"),
            };
            return Err(format!(
                "{:?} is in no package, whose lock would pin it: write its {write}",
                dep.specifier
            ));
        }
        named.map_err(|e| format!("fetching {}@{}: {e}", dep.coordinate, dep.version))?
    };
    let path = pull_component(&dep.registry_url, &dep.coordinate, &dep.version, &integrity).await?;
    let pin = LockedPackage {
        undeclared: true,
        ..LockedPackage::registry(id, dep.version.clone(), integrity)
    };
    if dep.integrity.is_some() {
        lock.take_given(vec![pin])?;
    } else {
        lock.take(vec![pin])?;
    }
    Ok(path)
}

/// Resolve every inline `use … from "<name>" with { git }` clause among
/// `uses`. Unlike an inline registry component, a git dependency is *source*:
/// its materialized worktree entry compiles into the consumer.
///
/// Each names an exact `ref`. The commit `lock` pins for it is kept while it
/// records that `ref`; otherwise the ref is resolved to a commit afresh. The
/// build takes the pin, for the lock to record. The worktree is
/// materialized under the Wado root; on [`Acquisition::Analysis`] a failure
/// leaves the clause unresolved, with the reason.
pub async fn resolve_inline_git_dependencies(
    uses: &[&UseDecl],
    manifest: Option<&Manifest>,
    lock: &RootLock,
    tier: Acquisition,
) -> Result<Resolution, String> {
    let mut out = Resolution::default();
    for dep in collect_inline_git(uses, manifest)? {
        let entry = take_inline_git(&dep, lock).await;
        out.add(tier, dep.name, entry)?;
    }
    Ok(out)
}

/// Materialize the entry of the package `dep` names, then take its pin: one
/// the entry refuses is never taken.
async fn take_inline_git(dep: &InlineGit, lock: &RootLock) -> Result<String, String> {
    let id = git_lock_id(&dep.url, dep.directory.as_deref());
    let kept = lock.pinned().into_iter().find(|pin| {
        pin.id == id
            && pin
                .git()
                .is_some_and(|git| git.git_ref.as_deref() == Some(dep.git_ref.as_str()))
    });
    let pin = if let Some(pin) = kept {
        pin
    } else {
        let (url, git_ref, directory) =
            (dep.url.clone(), dep.git_ref.clone(), dep.directory.clone());
        joined(
            tokio::task::spawn_blocking(move || inline_git_pin(id, &url, &git_ref, directory))
                .await,
        )?
    };
    let (key, url, materialized) = (dep.name.clone(), dep.url.clone(), pin.clone());
    let entry = joined(
        tokio::task::spawn_blocking(move || {
            let git = materialized
                .git()
                .expect("an inline git source pins a commit");
            materialize_entry(
                &key,
                &url,
                &materialized.version,
                &git.commit,
                git.directory.as_deref(),
            )
            .map_err(|e| e.to_string())
        })
        .await,
    )?;
    lock.take(vec![pin])?;
    Ok(entry)
}

/// The pin of package `id`, at `directory` of the repository at `url`, at the
/// commit `git_ref` names now.
fn inline_git_pin(
    id: String,
    url: &str,
    git_ref: &str,
    directory: Option<String>,
) -> Result<LockedPackage, String> {
    let sha = resolve_ref(url, git_ref).map_err(|e| e.to_string())?;
    let manifest = fetch_manifest(url, &sha, directory.as_deref()).map_err(|e| e.to_string())?;
    let version = git_package_version(&manifest, url, &sha).map_err(|e| e.to_string())?;
    Ok(LockedPackage {
        undeclared: true,
        ..LockedPackage::new(
            id,
            version.to_string(),
            LockedSource::Git(LockedGit {
                url: url.to_string(),
                commit: sha,
                git_ref: Some(git_ref.to_string()),
                directory,
            }),
        )
    })
}

/// One inline `use … from "<name>" with { path }` clause.
pub struct InlinePath {
    pub name: String,
    /// The dependency's directory, relative to the module writing the clause.
    pub path: String,
}

/// The keys naming where a dependency's source is, other than `path`.
const SOURCE_KEYS: [&str; 7] = [
    "git",
    "ref",
    "directory",
    "registry",
    "package",
    "version",
    ImportAttributes::INTEGRITY,
];

/// The inline path source `use_decl` writes, if it writes one, checked against
/// `manifest`, the writing module's package's.
///
/// # Errors
///
/// The clause names another source too, or the manifest declares the same
/// dependency.
pub fn inline_path(
    use_decl: &UseDecl,
    manifest: Option<&Manifest>,
) -> Result<Option<InlinePath>, String> {
    let Some(attrs) = use_decl.attributes.as_ref() else {
        return Ok(None);
    };
    let Some(path) = attrs.path() else {
        return Ok(None);
    };
    let name = use_decl.source.value.clone();
    if let Some(key) = SOURCE_KEYS.iter().find(|key| attrs.get(key).is_some()) {
        return Err(format!(
            "dependency {name:?}: a `path` source takes no `{key}`; it is the source"
        ));
    }
    if name.contains('@') {
        return Err(format!(
            "dependency {name:?}: a `path` source is taken as it is, at no version"
        ));
    }
    undeclared_in(&name, manifest)?;
    Ok(Some(InlinePath { name, path }))
}

/// Checks that `name`, whose source a clause writes inline, is a dependency key
/// `manifest` does not declare.
fn undeclared_in(name: &str, manifest: Option<&Manifest>) -> Result<(), String> {
    validate_dep_key(name).map_err(|e| e.to_string())?;
    if manifest
        .is_some_and(|m| m.dependencies.contains_key(name) || m.dev_dependencies.contains_key(name))
    {
        return Err(format!(
            "dependency {name:?}: an inline `with` and a [dependencies] or \
             [dev-dependencies] entry are mutually exclusive"
        ));
    }
    Ok(())
}

/// One inline `use … from "<name>" with { git, ref }` clause.
struct InlineGit {
    name: String,
    url: String,
    git_ref: String,
    directory: Option<String>,
}

/// Every inline git clause among `uses`, checked.
///
/// # Errors
///
/// A clause with no `ref`, with a `version` range, or with a `directory` that
/// leaves the repository.
fn collect_inline_git(
    uses: &[&UseDecl],
    manifest: Option<&Manifest>,
) -> Result<Vec<InlineGit>, String> {
    let mut out = Vec::new();
    for use_decl in uses {
        let Some(attrs) = use_decl.attributes.as_ref() else {
            continue;
        };
        let Some(url) = attrs.git() else {
            continue;
        };
        let name = use_decl.source.value.clone();
        if name.contains('@') {
            return Err(format!(
                "dependency {name:?}: a `git` source pins its commit by `ref`, at no version"
            ));
        }
        undeclared_in(&name, manifest)?;
        let git_ref = attrs.git_ref().ok_or_else(|| {
            format!("dependency {name:?}: a `git` source needs a `ref` (tag, branch, or SHA)")
        })?;
        if attrs.version().is_some() {
            return Err(format!(
                "dependency {name:?}: a git `version` range needs a manifest + lock; \
                 pin an exact `ref` inline"
            ));
        }
        let directory = attrs.directory();
        if let Some(directory) = &directory {
            check_git_directory(&name, directory).map_err(|e| e.to_string())?;
        }
        out.push(InlineGit {
            name,
            url,
            git_ref,
            directory,
        });
    }
    Ok(out)
}

/// An inline registry component source declared on a `use … from` clause.
#[derive(Debug)]
struct InlineDep {
    /// Verbatim `from "…"` specifier — the components-index key the loader
    /// looks up (carries any `@ver` pin).
    specifier: String,
    coordinate: String,
    registry_url: String,
    version: String,
    /// The digest the clause pins the component to, where it writes one.
    integrity: Option<String>,
}

/// The inline registry component dependencies among `uses`.
fn collect_inline_deps(
    uses: &[&UseDecl],
    manifest: Option<&Manifest>,
) -> Result<Vec<InlineDep>, String> {
    let mut out = Vec::new();
    for use_decl in uses {
        out.extend(parse_inline_dep(use_decl, manifest)?);
    }
    Ok(out)
}

/// The one version an inline source for `head` names, given as the
/// specifier's `@version` or as the inline `version`.
///
/// # Errors
///
/// Both or neither are given, or as [`exact_version`].
pub(crate) fn inline_version_of(
    head: &str,
    spec_version: Option<&str>,
    inline_version: Option<&str>,
) -> Result<String, String> {
    let version = match (spec_version, inline_version) {
        (Some(v), None) | (None, Some(v)) => v,
        (Some(_), Some(_)) => {
            return Err(format!(
                "{head:?}: version given both in the specifier (`@…`) \
                 and inline (`version`) — use one"
            ));
        }
        (None, None) => {
            return Err(format!(
                "{head:?} needs a version \
                 (pin it as `@<version>` or an inline `version: \"<version>\"`)"
            ));
        }
    };
    exact_version(head, version)
}

/// `version`, which a clause names for `head`, as one exact version: neither
/// an inline source nor a clause's `@<version>` has a lock to resolve a range.
///
/// # Errors
///
/// `version` is not exact.
pub(crate) fn exact_version(head: &str, version: &str) -> Result<String, String> {
    if semver::Version::parse(version).is_err() {
        return Err(format!("{head:?}: version {version:?} must be exact"));
    }
    Ok(version.to_string())
}

/// Classify one `use` clause. Returns `None` for a bundled/relative/remote
/// source, or a coordinate with no inline source (manifest-resolved or a
/// resolution-time error); `Some` for an inline registry source; `Err` for a
/// malformed one.
///
/// An open coordinate `ns:pkg` fetches itself; a `lib:nick` alias fetches the
/// coordinate named by `with { package }` while keeping `lib:nick` as the
/// loader's lookup key.
fn parse_inline_dep(
    use_decl: &UseDecl,
    manifest: Option<&Manifest>,
) -> Result<Option<InlineDep>, String> {
    let specifier = use_decl.source.value.clone();
    let Some((namespace, head, spec_version)) = classify_specifier(&specifier) else {
        return Ok(None);
    };
    let is_alias = namespace == "lib";
    let head = head.to_string();
    let spec_version = spec_version.map(str::to_string);
    let attrs = use_decl.attributes.as_ref();
    if attrs.and_then(ImportAttributes::git).is_some()
        || attrs.and_then(ImportAttributes::path).is_some()
    {
        return Ok(None);
    }
    let inline_registry = attrs.and_then(ImportAttributes::registry);
    let inline_version = attrs.and_then(ImportAttributes::version);
    let inline_package = attrs.and_then(ImportAttributes::package);
    let integrity = attrs.and_then(ImportAttributes::integrity);

    // No inline source (`package` is a source marker for an alias) → resolved
    // through the manifest, or a resolution-time error — not our concern.
    if spec_version.is_none()
        && inline_registry.is_none()
        && inline_version.is_none()
        && inline_package.is_none()
        && integrity.is_none()
    {
        return Ok(None);
    }
    let integrity = integrity
        .map(|entry| pin_of(&entry.value))
        .transpose()
        .map_err(|reason| format!("dependency {head:?}: import attribute `integrity` {reason}"))?
        .map(|pin| pin.to_string());

    undeclared_in(&head, manifest)?;

    let coordinate = if is_alias {
        inline_package.ok_or_else(|| {
            format!("dependency {head:?}: a `lib:` alias needs `with {{ package: \"ns:pkg\" }}`")
        })?
    } else if inline_package.is_some() {
        return Err(format!(
            "dependency {head:?}: `package` aliasing is forbidden under an open namespace \
             (use a `lib:` specifier)"
        ));
    } else {
        head.clone()
    };

    let version = inline_version_of(&head, spec_version.as_deref(), inline_version.as_deref())
        .map_err(|e| format!("dependency {e}"))?;

    let registry_url = inline_registry
        .or_else(|| manifest.and_then(|m| m.registries.get("default").cloned()))
        .ok_or_else(|| {
            format!("dependency {head:?} needs a registry (add `with {{ registry: \"oci://…\" }}`)")
        })?;

    Ok(Some(InlineDep {
        specifier,
        coordinate,
        registry_url,
        version,
        integrity,
    }))
}

/// Split a specifier into `(namespace, head, version)`, where `head` is the
/// specifier without any `@ver` pin. Returns `None` for bundled namespaces
/// (`core`/`wasi`), paths, and remote URLs — anything not resolved from a
/// registry. `lib:` is included: it is reserved but registry-resolvable via an
/// alias.
fn classify_specifier(spec: &str) -> Option<(&str, &str, Option<&str>)> {
    if is_cwd_relative(spec) || is_remote(spec) {
        return None;
    }
    let (head, version) = match spec.split_once('@') {
        Some((h, v)) if h.contains(':') => (h, Some(v)),
        _ => (spec, None),
    };
    let (namespace, _rest) = head.split_once(':')?;
    if matches!(namespace, "core" | "wasi") {
        return None;
    }
    Some((namespace, head, version))
}

/// [`pull_component`] for `package`, a registry package a lock pins at
/// `integrity`. Answers its `ns:pkg` coordinate and the path.
///
/// # Errors
///
/// The package's id names no registry package, or the pull fails.
pub(crate) async fn pull_locked(
    package: &LockedPackage,
    integrity: &str,
) -> Result<(String, Result<String, String>), String> {
    let (registry_url, coordinate, _name) = split_registry_id(&package.id)
        .ok_or_else(|| format!("unexpected lock id {:?}", package.id))?;
    let pulled = pull_component(registry_url, coordinate, &package.version, integrity).await;
    Ok((coordinate.to_string(), pulled))
}

/// Pull `coordinate` @ `version` from `registry_url` into the shared `~/wado/`
/// cache by [`pull_pinned`], returning the absolute path.
pub async fn pull_component(
    registry_url: &str,
    coordinate: &str,
    version: &str,
    integrity: &str,
) -> Result<String, String> {
    let version_dir = component_dir(registry_url, coordinate, version)?;
    let reference = || {
        oci::reference(registry_url, coordinate, version)
            .map_err(|e| format!("{coordinate}@{version}: {e}"))
    };
    let path = pull_pinned(&version_dir, reference, integrity)
        .await
        .map_err(|e| format!("fetching {coordinate}@{version}: {e}"))?;
    // The cache path is already absolute (rooted at $WADO_ROOT/$HOME); no
    // canonicalize needed, which also avoids a syscall on the warm-cache path.
    Ok(path.display().to_string())
}

/// Make `version_dir` hold the component of `reference` whose digest is
/// `integrity`, at the path that digest names, pulled unless it is there, and
/// return that path. One path holds one digest's content, so what is there is
/// what the pin names, whoever pulled it. The digest is the caller's, settled
/// before the pull, so the pin it records is what was pulled.
///
/// # Errors
///
/// The reference or the digest is not one, or the registry or the cache fails.
pub async fn pull_pinned(
    version_dir: &Path,
    reference: impl Fn() -> Result<oci::OciReference, String>,
    integrity: &str,
) -> Result<PathBuf, String> {
    let relative = digest_component_relative(integrity)
        .ok_or_else(|| format!("{integrity:?} is no digest"))?;
    let path = version_dir.join(relative);
    if !path.is_file() {
        let bytes = oci::pull_component(&oci::with_digest(&reference()?, integrity))
            .await
            .map_err(|e| e.to_string())?;
        write_atomic(&path, &bytes).map_err(|e| format!("writing {}: {e}", path.display()))?;
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unreachable_reference() -> Result<oci::OciReference, String> {
        Err("the registry is not asked".to_string())
    }

    #[tokio::test]
    async fn a_pin_takes_the_component_its_digest_names_beside_another() {
        let dir = tempfile::tempdir().unwrap();
        for digest in ["sha256-0a", "sha256-0b"] {
            let path = dir.path().join(digest).join("component.wasm");
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, digest).unwrap();
        }
        let pulled = pull_pinned(dir.path(), unreachable_reference, "sha256:0b")
            .await
            .unwrap();
        assert_eq!(std::fs::read_to_string(pulled).unwrap(), "sha256-0b");
        let err = pull_pinned(dir.path(), unreachable_reference, "sha256:0c")
            .await
            .err()
            .unwrap();
        assert_eq!(err, "the registry is not asked");
    }

    #[test]
    fn one_specifier_resolving_to_two_components_is_an_error() {
        let mut out = Resolution::default();
        let name = || "ns:shared".to_string();
        out.add(Acquisition::Build, name(), Ok("a.wasm".to_string()))
            .unwrap();
        out.add(Acquisition::Build, name(), Ok("a.wasm".to_string()))
            .unwrap();
        let err = out
            .add(Acquisition::Analysis, name(), Ok("b.wasm".to_string()))
            .unwrap_err();
        assert!(
            err.contains("names two sources: a.wasm and b.wasm"),
            "{err}"
        );
    }

    fn use_decls(source: &str) -> Vec<UseDecl> {
        wado_compiler::parse(source)
            .into_fail_fast()
            .unwrap()
            .ast
            .items
            .iter()
            .filter_map(|item| {
                let wado_compiler::ast::Item::Use(u) = item else {
                    return None;
                };
                Some(u.clone())
            })
            .collect()
    }

    fn only(source: &str, manifest: Option<&Manifest>) -> Result<Option<InlineDep>, String> {
        let decls = use_decls(source);
        parse_inline_dep(&decls[0], manifest)
    }

    #[test]
    fn skips_bundled_and_relative_specifiers() {
        assert!(classify_specifier("core:cli").is_none());
        assert!(classify_specifier("wasi:filesystem").is_none());
        assert!(classify_specifier("./utils.wado").is_none());
        assert!(classify_specifier("https://example.com/x.wado").is_none());
    }

    #[test]
    fn classifies_coordinate_and_alias() {
        assert_eq!(classify_specifier("ns:pkg"), Some(("ns", "ns:pkg", None)));
        assert_eq!(
            classify_specifier("ns:pkg@1.2.3"),
            Some(("ns", "ns:pkg", Some("1.2.3")))
        );
        assert_eq!(
            classify_specifier("lib:foo"),
            Some(("lib", "lib:foo", None))
        );
    }

    #[test]
    fn bare_coordinate_is_manifest_resolved() {
        let dep = only(r#"use { X } from "ns:pkg";"#, None).unwrap();
        assert!(dep.is_none());
    }

    #[test]
    fn pins_version_from_specifier() {
        let dep = only(
            r#"use { X } from "ns:pkg@1.2.3" with { registry: "oci://ghcr.io" };"#,
            None,
        )
        .unwrap()
        .unwrap();
        assert_eq!(dep.coordinate, "ns:pkg");
        assert_eq!(dep.version, "1.2.3");
        assert_eq!(dep.registry_url, "oci://ghcr.io");
        assert_eq!(dep.specifier, "ns:pkg@1.2.3");
    }

    #[test]
    fn pins_version_from_with_clause() {
        let dep = only(
            r#"use { X } from "ns:pkg" with { registry: "oci://ghcr.io", version: "1.2.3" };"#,
            None,
        )
        .unwrap()
        .unwrap();
        assert_eq!(dep.version, "1.2.3");
        assert_eq!(dep.specifier, "ns:pkg");
    }

    #[test]
    fn rejects_double_version() {
        let err = only(
            r#"use { X } from "ns:pkg@1.2.3" with { registry: "oci://ghcr.io", version: "1.2.3" };"#,
            None,
        )
        .unwrap_err();
        assert!(err.contains("use one"), "{err}");
    }

    #[test]
    fn rejects_range_version() {
        let err = only(
            r#"use { X } from "ns:pkg@^1.0" with { registry: "oci://ghcr.io" };"#,
            None,
        )
        .unwrap_err();
        assert!(err.contains("must be exact"), "{err}");
    }

    #[test]
    fn rejects_an_integrity_that_pins_nothing() {
        let err = only(
            r#"use { X } from "ns:pkg@1.0.0" with { registry: "oci://ghcr.io", integrity: "sha256:0b" };"#,
            None,
        )
        .unwrap_err();
        assert!(err.contains("import attribute `integrity` is"), "{err}");
    }

    #[test]
    fn requires_a_registry() {
        let err = only(r#"use { X } from "ns:pkg@1.2.3";"#, None).unwrap_err();
        assert!(err.contains("needs a registry"), "{err}");
    }

    #[test]
    fn requires_a_version() {
        let err = only(
            r#"use { X } from "ns:pkg" with { registry: "oci://ghcr.io" };"#,
            None,
        )
        .unwrap_err();
        assert!(err.contains("needs a version"), "{err}");
    }

    fn manifest(toml: &str) -> Manifest {
        toml.parse().unwrap()
    }

    #[test]
    fn inline_and_manifest_entry_are_exclusive() {
        let m = manifest(
            "[package]\nnamespace = \"acme\"\nname=\"a\"\nversion=\"0.1.0\"\n\n\
             [registries]\ndefault=\"oci://ghcr.io\"\n\n\
             [dependencies]\n\"ns:pkg\" = { version = \"^1.0\" }\n",
        );
        let err = only(
            r#"use { X } from "ns:pkg@1.2.3" with { registry: "oci://ghcr.io" };"#,
            Some(&m),
        )
        .unwrap_err();
        assert!(err.contains("mutually exclusive"), "{err}");
    }

    /// Every inline source kind excludes a `[dependencies]` entry for its
    /// specifier.
    #[test]
    fn every_inline_kind_excludes_a_manifest_entry() {
        let m = manifest(
            "[package]\nnamespace = \"acme\"\nname=\"a\"\nversion=\"0.1.0\"\n\n\
             [dependencies]\n\"lib:x\" = { path = \"../x\" }\n",
        );
        let decls = use_decls(
            r#"use { X } from "lib:x" with { git: "https://example.com/x.git", ref: "v1" };
               use { Y } from "lib:x" with { path: "../x" };"#,
        );
        let err = collect_inline_git(&[&decls[0]], Some(&m)).err().unwrap();
        assert!(err.contains("mutually exclusive"), "{err}");
        let err = inline_path(&decls[1], Some(&m)).err().unwrap();
        assert!(err.contains("mutually exclusive"), "{err}");
    }

    /// An inline source names its dependency by a key, as `[dependencies]` does.
    #[test]
    fn an_inline_source_under_a_bare_name_is_refused() {
        let decls = use_decls(
            r#"use { X } from "greet" with { git: "https://example.com/x.git", ref: "v1" };
               use { Y } from "greet" with { path: "../x" };"#,
        );
        let refusal = "invalid dependency key \"greet\": must be a coordinate";
        let err = collect_inline_git(&[&decls[0]], None).err().unwrap();
        assert!(err.contains(refusal), "{err}");
        let err = inline_path(&decls[1], None).err().unwrap();
        assert!(err.contains(refusal), "{err}");
    }

    #[test]
    fn an_inline_git_source_takes_no_version_on_its_specifier() {
        let decls = use_decls(
            r#"use { X } from "acme:greet@1.0.0" with { git: "https://example.com/x.git", ref: "v1" };"#,
        );
        let err = collect_inline_git(&[&decls[0]], None).err().unwrap();
        assert!(err.contains("pins its commit by `ref`"), "{err}");
    }

    #[test]
    fn a_path_source_takes_no_other_source() {
        let decls = use_decls(
            r#"use { X } from "lib:x" with { path: "../x" };
               use { X } from "lib:x" with { path: "../x", ref: "main" };
               use { X } from "lib:x@1.0.0" with { path: "../x" };"#,
        );
        let path = inline_path(&decls[0], None).unwrap().unwrap();
        assert_eq!((path.name.as_str(), path.path.as_str()), ("lib:x", "../x"));
        let err = inline_path(&decls[1], None).err().unwrap();
        assert!(err.contains("takes no `ref`"), "{err}");
        let err = inline_path(&decls[2], None).err().unwrap();
        assert!(err.contains("at no version"), "{err}");
        assert!(
            only(r#"use { X } from "lib:x" with { path: "../x" };"#, None)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn registry_falls_back_to_manifest_default() {
        let m = manifest(
            "[package]\nnamespace = \"acme\"\nname=\"a\"\nversion=\"0.1.0\"\n\n\
             [registries]\ndefault=\"oci://ghcr.io/acme\"\n",
        );
        let dep = only(r#"use { X } from "ns:pkg@1.2.3";"#, Some(&m))
            .unwrap()
            .unwrap();
        assert_eq!(dep.registry_url, "oci://ghcr.io/acme");
    }

    #[test]
    fn lib_alias_resolves_to_its_package() {
        let dep = only(
            r#"use { X } from "lib:foo"
               with { package: "ns:pkg", registry: "oci://ghcr.io", version: "1.2.3" };"#,
            None,
        )
        .unwrap()
        .unwrap();
        assert_eq!(dep.specifier, "lib:foo");
        assert_eq!(dep.coordinate, "ns:pkg");
        assert_eq!(dep.version, "1.2.3");
    }

    #[test]
    fn lib_alias_needs_a_package() {
        let err = only(
            r#"use { X } from "lib:foo" with { registry: "oci://ghcr.io", version: "1.2.3" };"#,
            None,
        )
        .unwrap_err();
        assert!(err.contains("needs `with { package"), "{err}");
    }

    /// The specification's inline-source example, quoted from this file.
    const INLINE_SOURCES: &str = include_str!("../tests/fixtures/inline_dependencies.wado");

    #[test]
    fn the_specification_inline_sources_resolve_as_it_says() {
        let decls = use_decls(INLINE_SOURCES);
        let uses: Vec<&UseDecl> = decls.iter().collect();
        let registry: Vec<_> = collect_inline_deps(&uses, None)
            .unwrap()
            .into_iter()
            .map(|d| {
                (
                    d.specifier,
                    d.coordinate,
                    d.registry_url,
                    d.version,
                    d.integrity,
                )
            })
            .collect();
        let acme = "oci://ghcr.io/acme".to_string();
        let pin = Some(
            "sha256:9ceb5c04e3b1d3f0a2a8f4f7e0e6a1c5b2d4f6a8c0e2b4d6f8a0c2e4b6d8f0a2".to_string(),
        );
        assert_eq!(
            registry,
            [
                (
                    "docs:regex@1.0.0".into(),
                    "docs:regex".into(),
                    acme.clone(),
                    "1.0.0".into(),
                    pin.clone()
                ),
                (
                    "lib:rx".into(),
                    "docs:regex".into(),
                    acme,
                    "1.0.0".into(),
                    pin
                ),
            ]
        );

        let git: Vec<_> = collect_inline_git(&uses, None)
            .unwrap()
            .into_iter()
            .map(|d| d.name)
            .collect();
        assert_eq!(git, ["lib:router"]);

        let paths: Vec<_> = uses
            .iter()
            .filter_map(|u| inline_path(u, None).unwrap())
            .map(|d| [d.name, d.path])
            .collect();
        assert_eq!(paths, [["lib:greet", "../greet"]]);
    }

    #[test]
    fn a_package_binds_the_keys_declaring_it_on_its_own_registry() {
        let manifest: Manifest =
            "[package]\nnamespace = \"acme\"\nname = \"app\"\nversion = \"0.1.0\"\n\n\
             [registries]\ndefault = \"oci://ghcr.io\"\nother = \"oci://other.io\"\n\n\
             [dependencies]\n\"lib:a\" = { package = \"ns:pkg\", version = \"^1\" }\n\
             \"lib:b\" = { package = \"ns:pkg\", version = \"^1\", registry = \"other\" }\n\
             \"lib:c\" = { package = \"ns:pkg\", version = \"^1\", registry = \"other\" }\n"
                .parse()
                .unwrap();
        assert_eq!(
            manifest_keys_of(
                &manifest,
                DevDependencies::Excluded,
                "registry+oci://ghcr.io/ns:pkg"
            ),
            ["lib:a"]
        );
        assert_eq!(
            manifest_keys_of(
                &manifest,
                DevDependencies::Excluded,
                "registry+oci://other.io/ns:pkg"
            ),
            ["lib:b", "lib:c"]
        );
    }

    /// Two registries' `ns:shared`, which the manifest reaches only through its
    /// dependencies, bind nothing: only a declared key is importable.
    #[test]
    fn a_package_reached_through_another_binds_no_key() {
        let manifest: Manifest =
            "[package]\nnamespace = \"acme\"\nname = \"app\"\nversion = \"0.1.0\"\n\n\
             [registries]\ndefault = \"oci://ghcr.io\"\n\n\
             [dependencies]\n\"acme:left\" = { version = \"^1\" }\n"
                .parse()
                .unwrap();
        let pulled = vec![
            (
                "registry+oci://ghcr.io/acme:left",
                Ok("left.wasm".to_string()),
            ),
            ("registry+oci://ghcr.io/ns:shared", Ok("a.wasm".to_string())),
            (
                "registry+oci://other.io/ns:shared",
                Ok("b.wasm".to_string()),
            ),
        ];
        let out = bind_pulled(
            &manifest,
            DevDependencies::Excluded,
            pulled,
            Acquisition::Build,
        )
        .unwrap();
        assert_eq!(
            out.resolved.into_iter().collect::<Vec<_>>(),
            [("acme:left".to_string(), "left.wasm".to_string())]
        );
    }

    #[test]
    fn open_coordinate_rejects_package_aliasing() {
        let err = only(
            r#"use { X } from "ns:pkg@1.2.3" with { package: "other:pkg", registry: "oci://ghcr.io" };"#,
            None,
        )
        .unwrap_err();
        assert!(err.contains("forbidden under an open namespace"), "{err}");
    }
}
