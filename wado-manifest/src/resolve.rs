//! Resolve a manifest's dependency graph into locked packages using `PubGrub`.
//!
//! Resolution is two phases. An async *prefetch* crawls the graph through the
//! [`DependencyProvider`] — listing candidate versions and fetching the manifest
//! of every version in range — and records the facts in memory. A sync *solve*
//! then runs `PubGrub` ([`pubgrub::OfflineDependencyProvider`], trying a lock's
//! pin before the newest candidate) over that in-memory
//! graph, which backtracks to find a set of versions satisfying every constraint
//! (or reports a precise derivation when none exists). Because `PubGrub` explores
//! multiple candidate versions, the prefetch fetches metadata for every in-range
//! version, not only the one finally selected.
//!
//! Registry and git deps are locked; path deps are flattened into their declarer
//! (traversed, never locked, per the WEP); `workspace` is not resolved yet.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::convert::Infallible;
use std::fmt;

use indexmap::IndexMap;
use pubgrub::{
    DefaultStringReporter, Dependencies, DependencyProvider as Solver, OfflineDependencyProvider,
    PackageResolutionStatistics, PubGrubError, Ranges, Reporter, resolve as pubgrub_solve,
};

use crate::dependency::{git_lock_id, git_package_version, registry_lock_id};
use crate::lockfile::{LockedGit, LockedPackage, LockedSource};
use crate::manifest::{
    Dependency, DependencySource, DevDependencies, GitPin, Manifest, Package, registry_url,
};
use crate::provider::{DependencyProvider, ProviderError, RegistryPackageInfo};
use crate::version::{Version, VersionSpecifier};
use wado_path_pattern::WadoPath;
use wado_path_pattern::wado_path::PathError;

#[derive(Debug, Clone)]
pub enum ResolveError {
    Provider(ProviderError),
    NoRegistry {
        dep: String,
    },
    InvalidRequirement {
        dep: String,
        requirement: String,
        reason: String,
    },
    UnsupportedSource {
        dep: String,
        kind: &'static str,
    },
    /// No set of versions satisfies every constraint. `report` is `PubGrub`'s
    /// derivation-chain explanation of the conflict.
    NoSolution {
        report: String,
    },
    /// The packages resolved together declare one git package, however its
    /// URL is spelled, at pins that choose different commits: one package
    /// takes one commit.
    GitPinConflict {
        id: String,
        first: GitPin,
        second: GitPin,
    },
    /// Packages that take each other by path, the first again last: a
    /// package graph is acyclic.
    PathCycle {
        chain: Vec<String>,
    },
    /// A path dependency that folds alone but names no path once joined onto
    /// its declarer's directory, such as `../C:x` from `a`.
    InvalidPath {
        dep: String,
        path: String,
        reason: PathError,
    },
    /// Two directories declare one package: one package is one directory.
    PackageClaimedTwice {
        package: String,
        first: String,
        second: String,
    },
    /// The registry tag of a version a lock pins names another manifest than
    /// the lock records: the tag was republished, and only `wado update` takes
    /// what it names now.
    DigestMoved {
        id: String,
        version: String,
        locked: String,
        now: String,
    },
}

impl fmt::Display for ResolveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ResolveError::Provider(e) => write!(f, "{e}"),
            ResolveError::NoRegistry { dep } => write!(
                f,
                "dependency {dep:?}: no registry in scope (set [registries].default or a registry alias)"
            ),
            ResolveError::InvalidRequirement {
                dep,
                requirement,
                reason,
            } => write!(
                f,
                "dependency {dep:?}: invalid version requirement {requirement:?}: {reason}"
            ),
            ResolveError::UnsupportedSource { dep, kind } => {
                write!(
                    f,
                    "dependency {dep:?}: {kind} resolution is not yet supported"
                )
            }
            ResolveError::NoSolution { report } => {
                write!(f, "dependency resolution failed:\n{report}")
            }
            ResolveError::GitPinConflict { id, first, second } => write!(
                f,
                "{id} is declared at {first} and at {second}; one package takes one pin"
            ),
            ResolveError::PathCycle { chain } => write!(
                f,
                "cyclic dependency detected: {}",
                chain.join(" depends on ")
            ),
            ResolveError::InvalidPath { dep, path, reason } => {
                write!(f, "dependency {dep:?}: `path` {path:?}: {reason}")
            }
            ResolveError::PackageClaimedTwice {
                package,
                first,
                second,
            } => write!(
                f,
                "{package} is declared by {first} and by {second}; one package is one directory"
            ),
            ResolveError::DigestMoved {
                id,
                version,
                locked,
                now,
            } => write!(
                f,
                "{id}@{version} names {now} now, but `wado.lock` pins {locked}: the tag was \
                 republished; run `wado update` to take it"
            ),
        }
    }
}

impl std::error::Error for ResolveError {}

impl ResolveError {
    /// Whether this failure, met reading one candidate, is a fact of that
    /// candidate rather than of the way to it: absent from its source, or
    /// declaring what cannot resolve. A network or disk failure says nothing
    /// of the candidate, so it is never a reason to pass it over.
    fn unusable_candidate(&self) -> bool {
        match self {
            ResolveError::Provider(e) => match e {
                ProviderError::NotFound { .. } | ProviderError::InvalidManifest { .. } => true,
                ProviderError::NetworkError { .. }
                | ProviderError::Offline { .. }
                | ProviderError::IoError { .. } => false,
            },
            ResolveError::NoRegistry { .. }
            | ResolveError::InvalidRequirement { .. }
            | ResolveError::UnsupportedSource { .. }
            | ResolveError::PathCycle { .. }
            | ResolveError::InvalidPath { .. }
            | ResolveError::PackageClaimedTwice { .. } => true,
            ResolveError::DigestMoved { .. } => false,
            ResolveError::NoSolution { .. } | ResolveError::GitPinConflict { .. } => {
                unreachable!("reading a candidate solves nothing")
            }
        }
    }
}

/// `PubGrub` package identity: our lock id string (`registry+…` / `git+…`), plus a
/// synthetic root.
const ROOT: &str = "@root";
fn root_version() -> Candidate {
    Candidate::Release(Version::new(0, 0, 0))
}

/// What the solver picks of a package.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Candidate {
    /// A registry version, or a git tag.
    Release(Version),
    /// The package version at the commit `git_ref` names. Each ref is a
    /// candidate of its own, as [`GitPin::agrees_with`] judges two
    /// declarations, so two refs conflict even where they name one commit.
    Ref { version: Version, git_ref: String },
}

impl Candidate {
    fn version(&self) -> &Version {
        match self {
            Candidate::Release(version) | Candidate::Ref { version, .. } => version,
        }
    }
}

impl fmt::Display for Candidate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Candidate::Release(version) => write!(f, "{version}"),
            Candidate::Ref { version, git_ref } => write!(f, "{version} at ref {git_ref}"),
        }
    }
}

/// What a dependency edge asks of the package it names.
#[derive(Clone)]
enum Want {
    /// A version: of a registry package, or among a git package's tags.
    Version(VersionSpecifier),
    /// The commit a git ref names, as [`Candidate::Ref`].
    Ref(String),
}

impl Want {
    fn pin(&self) -> GitPin {
        match self {
            Want::Version(spec) => GitPin::Version(spec.to_string()),
            Want::Ref(git_ref) => GitPin::Ref(git_ref.clone()),
        }
    }
}

/// A dependency edge: the child's lock id and what is asked of it.
type Edge = (String, Want);

/// How to fetch a package's versions and manifests.
#[derive(Clone)]
enum Fetch {
    Registry {
        url: String,
        package: String,
    },
    Git {
        url: String,
        directory: Option<String>,
    },
}

/// The version an existing lock pins a package at, and where it reads it.
struct Pin {
    version: Version,
    source: LockedSource,
}

impl Pin {
    fn commit(&self) -> Option<&str> {
        self.source.git().map(|git| git.commit.as_str())
    }
}

/// Where a manifest was read from, which is what its `path` dependencies are
/// relative to.
#[derive(Clone)]
enum Base {
    /// A directory on disk, relative to the root manifest's; `""` is that one.
    Local(String),
    /// A directory of a repository at a commit, the package version it holds;
    /// `""` is the repository root.
    Git {
        url: String,
        version: Version,
        sha: String,
        directory: String,
    },
    /// A registry package: its component already holds the code of every
    /// library it reaches by `path`, so those name nothing to resolve.
    Registry,
}

/// A resolved `(id, version)`'s facts, used to emit its [`LockedPackage`] and its
/// outgoing edges once `PubGrub` selects it.
struct VerData {
    edges: Vec<Edge>,
    world: IndexMap<String, String>,
    /// Where it is read from; a git package's `ref` is the candidate's.
    source: LockedSource,
}

/// Resolve `roots` as one graph, so every package they reach takes one
/// version: the members of a workspace, which one lock pins. Each root is a
/// manifest and its directory, relative to the one the provider reads paths
/// from.
///
/// Each package `pinned` keeps the version, and for a git package the commit,
/// it pins wherever a solution can: what a lock pins already, which a build
/// adds to rather than moves. A pin no solution holds, or whose version is
/// not one, pins nothing. Each package `taken` is held at the version, and
/// for a git package the commit or ref, it holds: what one build took
/// already, which a later resolution of that build keeps or fails.
pub async fn resolve(
    roots: &[(&Manifest, &str)],
    pinned: &[LockedPackage],
    taken: &[LockedPackage],
    provider: &impl DependencyProvider,
) -> Result<Vec<LockedPackage>, ResolveError> {
    Ok(resolve_with_beyond(roots, None, pinned, taken, provider)
        .await?
        .packages)
}

/// What [`resolve_with_beyond`] selected, and what each root reaches at run
/// time.
pub struct Solution {
    pub packages: Vec<LockedPackage>,
    /// Per root, then `beyond`: the ids its `[dependencies]` reach.
    reached: Vec<BTreeSet<String>>,
    /// Per root: the ids its `[dev-dependencies]` reach.
    dev_reached: Vec<BTreeSet<String>>,
}

impl Solution {
    /// The packages a build of root `root` imports, as `dev` says, reach,
    /// `beyond` being the one after the last root, which imports no
    /// dev-dependency.
    pub fn reached_by(
        &self,
        root: usize,
        dev: DevDependencies,
    ) -> impl Iterator<Item = &LockedPackage> {
        let reached = &self.reached[root];
        let dev_reached = match dev {
            DevDependencies::Imported => self.dev_reached.get(root),
            DevDependencies::Excluded => None,
        };
        self.packages.iter().filter(move |p| {
            reached.contains(&p.id) || dev_reached.is_some_and(|d| d.contains(&p.id))
        })
    }
}

/// [`resolve`] `roots` with `beyond`, a package outside them that a build of
/// it resolves along, its `[dependencies]` alone. What only `beyond` reaches
/// is marked [`LockedPackage::undeclared`].
pub async fn resolve_with_beyond(
    roots: &[(&Manifest, &str)],
    beyond: Option<(&Manifest, &str)>,
    pinned: &[LockedPackage],
    taken: &[LockedPackage],
    provider: &impl DependencyProvider,
) -> Result<Solution, ResolveError> {
    let mut crawl = Crawl::new(provider, pinned, taken);

    // Root edges: `[dependencies]` are runtime, `[dev-dependencies]` dev-only.
    let mut runtime_edges: Vec<Vec<Edge>> = Vec::new();
    let mut dev_edges_by_root: Vec<Vec<Edge>> = Vec::new();
    for (manifest, dir) in roots {
        let base = Base::Local((*dir).to_string());
        runtime_edges.push(
            crawl
                .expand(&manifest.dependencies, &manifest.registries, base.clone())
                .await?,
        );
        dev_edges_by_root.push(
            crawl
                .expand(&manifest.dev_dependencies, &manifest.registries, base)
                .await?,
        );
    }
    let dev_edges: Vec<Edge> = dev_edges_by_root.iter().flatten().cloned().collect();
    let declared_roots: BTreeSet<String> = runtime_edges
        .iter()
        .flatten()
        .chain(&dev_edges)
        .map(|(id, _)| id.clone())
        .collect();
    if let Some((manifest, dir)) = beyond {
        let base = Base::Local(dir.to_string());
        runtime_edges.push(
            crawl
                .expand(&manifest.dependencies, &manifest.registries, base)
                .await?,
        );
    }
    let ids =
        |edges: &[Edge]| -> BTreeSet<String> { edges.iter().map(|(id, _)| id.clone()).collect() };
    let root_edges: Vec<Edge> = runtime_edges.iter().flatten().cloned().collect();
    let nondev_roots = ids(&root_edges);

    crawl.enqueue(&root_edges, Reach::Root);
    crawl.enqueue(&dev_edges, Reach::Root);
    crawl.run().await?;

    let mut all_root_edges = root_edges;
    all_root_edges.extend(dev_edges);
    if let Some(conflict) = crawl.git_pin_conflict(&all_root_edges) {
        return Err(conflict);
    }
    let mut dp = PinsFirst {
        graph: OfflineDependencyProvider::new(),
        pins: crawl.preferred(),
    };
    dp.graph.add_dependencies(
        ROOT.to_string(),
        root_version(),
        crawl.ranges(&all_root_edges),
    );
    for (id, versions) in &crawl.data {
        for (version, data) in versions {
            dp.graph
                .add_dependencies(id.clone(), version.clone(), crawl.ranges(&data.edges));
        }
    }

    let solution = pubgrub_solve(&dp, ROOT.to_string(), root_version())
        .map_err(|err| solve_error(err, &crawl.unusable))?;
    let selected: BTreeMap<String, Candidate> =
        solution.into_iter().filter(|(id, _)| id != ROOT).collect();
    if let Some(moved) = crawl.digest_moved(&selected) {
        return Err(moved);
    }
    Ok(Solution {
        packages: crawl.to_locked(&selected, &nondev_roots, &declared_roots),
        reached: runtime_edges
            .iter()
            .map(|edges| crawl.closure(&selected, &ids(edges)))
            .collect(),
        dev_reached: dev_edges_by_root
            .iter()
            .map(|edges| crawl.closure(&selected, &ids(edges)))
            .collect(),
    })
}

struct Crawl<'p, P> {
    provider: &'p P,
    /// Fetch descriptor per id (first declaration wins).
    sources: BTreeMap<String, Fetch>,
    /// What an existing lock pins, per id.
    pins: BTreeMap<String, Pin>,
    /// Listed candidate versions per id: a registry package's, or a git
    /// package's tags.
    versions: BTreeMap<String, Vec<Version>>,
    /// The candidate each `(id, ref)` names.
    refs: BTreeMap<(String, String), Candidate>,
    /// Git candidate → commit SHA per id.
    shas: BTreeMap<String, BTreeMap<Candidate, String>>,
    /// Fetched facts: id → candidate → data.
    data: BTreeMap<String, BTreeMap<Candidate, VerData>>,
    /// `(id, candidate)` already fetched, so a broader requirement only fetches the delta.
    fetched: BTreeSet<(String, Candidate)>,
    /// Why each candidate left out of `data` cannot be used, reported when no
    /// solution remains without it.
    unusable: Vec<ResolveError>,
    /// Pending `(id, requirement)` fetch requests, and who asks for each.
    queue: VecDeque<(Edge, Reach)>,
    /// The candidate per id the build took already, which every solution
    /// holds.
    held: BTreeMap<String, Candidate>,
}

/// Who asks for an edge: what every solution takes, or a candidate the
/// solver may leave out.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Reach {
    Root,
    Candidate,
}

impl<'p, P: DependencyProvider> Crawl<'p, P> {
    fn new(provider: &'p P, pinned: &[LockedPackage], taken: &[LockedPackage]) -> Self {
        assert!(
            pinned.iter().chain(taken).all(|p| p.component().is_none()),
            "the solver selects packages, never the component a package publishes"
        );
        let held = taken
            .iter()
            .map(|package| {
                let version =
                    Version::parse(&package.version).expect("a package a build took has a version");
                let candidate = match package.git().and_then(|git| git.git_ref.as_ref()) {
                    Some(git_ref) => Candidate::Ref {
                        version,
                        git_ref: git_ref.clone(),
                    },
                    None => Candidate::Release(version),
                };
                (package.id.clone(), candidate)
            })
            .collect();
        let mut pins = BTreeMap::new();
        for package in pinned {
            if let Ok(version) = Version::parse(&package.version) {
                pins.entry(package.id.clone()).or_insert(Pin {
                    version,
                    source: package.source.clone(),
                });
            }
        }
        Self {
            provider,
            sources: BTreeMap::new(),
            pins,
            versions: BTreeMap::new(),
            refs: BTreeMap::new(),
            shas: BTreeMap::new(),
            data: BTreeMap::new(),
            fetched: BTreeSet::new(),
            unusable: Vec::new(),
            queue: VecDeque::new(),
            held,
        }
    }

    /// Expand a manifest's dependency table into edges, flattening path deps
    /// into their declarer, and register where each package it names is
    /// fetched from, first come first kept. A table that fails registers
    /// nothing: the candidate declaring it is passed over, and a source only
    /// it named must not stand in for another candidate's.
    async fn expand(
        &mut self,
        deps: &IndexMap<String, Dependency>,
        registries: &IndexMap<String, String>,
        base: Base,
    ) -> Result<Vec<Edge>, ResolveError> {
        let mut sources = BTreeMap::new();
        let edges = self
            .expand_staged(deps, registries, base, &mut sources)
            .await?;
        for (id, source) in sources {
            self.sources.entry(id).or_insert(source);
        }
        Ok(edges)
    }

    async fn expand_staged(
        &self,
        deps: &IndexMap<String, Dependency>,
        registries: &IndexMap<String, String>,
        base: Base,
        sources: &mut BTreeMap<String, Fetch>,
    ) -> Result<Vec<Edge>, ResolveError> {
        let mut edges = Vec::new();
        // Path deps flatten in; a stack avoids async recursion. A package
        // reached twice is flattened once, and the packages each one takes by
        // path are kept to find a cycle once the walk ends.
        let mut flattened = BTreeSet::new();
        let mut directory_of: BTreeMap<String, String> = BTreeMap::new();
        let mut takes: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let mut stack = vec![(deps.clone(), registries.clone(), base, None::<String>)];
        while let Some((deps, registries, base, declarer)) = stack.pop() {
            for (key, dep) in &deps {
                match &dep.source {
                    DependencySource::Registry {
                        registry,
                        package,
                        version,
                    } => {
                        let url = registry_url(&registries, registry.as_deref())
                            .cloned()
                            .ok_or_else(|| ResolveError::NoRegistry { dep: key.clone() })?;
                        let spec = parse_req(key, version)?;
                        let id = registry_lock_id(&url, package);
                        sources.entry(id.clone()).or_insert(Fetch::Registry {
                            url,
                            package: package.clone(),
                        });
                        edges.push((id, Want::Version(spec)));
                    }
                    DependencySource::Git {
                        url,
                        pin,
                        directory,
                    } => {
                        let id = git_lock_id(url, directory.as_deref());
                        let want = match pin {
                            GitPin::Version(v) => Want::Version(parse_req(key, v)?),
                            GitPin::Ref(git_ref) => Want::Ref(git_ref.clone()),
                        };
                        sources.entry(id.clone()).or_insert(Fetch::Git {
                            url: url.clone(),
                            directory: directory.clone(),
                        });
                        edges.push((id, want));
                    }
                    DependencySource::Path { path, .. } => {
                        let Some((m, dep_base, directory)) =
                            self.path_manifest(&base, key, path).await?
                        else {
                            continue;
                        };
                        let taken = m
                            .package
                            .as_ref()
                            .map_or_else(|| directory.clone(), Package::coordinate);
                        let first = directory_of
                            .entry(taken.clone())
                            .or_insert_with(|| directory.clone());
                        if *first != directory {
                            return Err(ResolveError::PackageClaimedTwice {
                                package: taken,
                                first: first.clone(),
                                second: directory,
                            });
                        }
                        if let Some(declarer) = &declarer {
                            takes
                                .entry(declarer.clone())
                                .or_default()
                                .insert(taken.clone());
                        }
                        if flattened.insert(taken.clone()) {
                            stack.push((m.dependencies, m.registries, dep_base, Some(taken)));
                        }
                    }
                    DependencySource::Workspace => {
                        return Err(ResolveError::UnsupportedSource {
                            dep: key.clone(),
                            kind: "workspace",
                        });
                    }
                }
            }
        }
        match path_cycle(&takes) {
            Some(chain) => Err(ResolveError::PathCycle { chain }),
            None => Ok(edges),
        }
    }

    /// The manifest the path dependency `key` on `path` names from `base`,
    /// the base its own path dependencies are relative to, and the directory
    /// it is read from, however the path spells it. `None` where it has no
    /// dependencies to resolve.
    async fn path_manifest(
        &self,
        base: &Base,
        key: &str,
        path: &str,
    ) -> Result<Option<(Manifest, Base, String)>, ResolveError> {
        match base {
            Base::Local(dir) => {
                let dep_path = WadoPath::parse(dir)
                    .and_then(|dir| dir.join(path))
                    .map_err(|reason| ResolveError::InvalidPath {
                        dep: key.to_string(),
                        path: path.to_string(),
                        reason,
                    })?
                    .into_string();
                let (directory, m) = self
                    .provider
                    .load_path_manifest(&dep_path)
                    .await
                    .map_err(ResolveError::Provider)?;
                Ok(Some((m, Base::Local(dep_path), directory)))
            }
            Base::Git {
                url,
                version,
                sha,
                directory,
            } => {
                let reached = self
                    .provider
                    .fetch_git_path_manifest(url, version, sha, directory, path)
                    .await
                    .map_err(ResolveError::Provider)?;
                Ok(reached.map(|(directory, m)| {
                    let reached_at = format!("{url}@{sha}#{directory}");
                    let dep_base = Base::Git {
                        url: url.clone(),
                        version: version.clone(),
                        sha: sha.clone(),
                        directory,
                    };
                    (m, dep_base, reached_at)
                }))
            }
            Base::Registry => Ok(None),
        }
    }

    fn enqueue(&mut self, edges: &[Edge], reach: Reach) {
        self.queue
            .extend(edges.iter().map(|edge| (edge.clone(), reach)));
    }

    /// Drain the queue: fetch the manifest of every candidate an edge asks
    /// for, listing an id's versions first where it asks for one. What cannot
    /// be used is left out, for the solver to take another, unless a root
    /// asks for it and nothing else can stand in: a ref names one candidate.
    /// A candidate's edges are queued only once it is fetched whole.
    async fn run(&mut self) -> Result<(), ResolveError> {
        while let Some(((id, want), reach)) = self.queue.pop_front() {
            let in_range = match self.candidates(&id, &want).await {
                Ok(in_range) => in_range,
                Err(e) if reach == Reach::Candidate && e.unusable_candidate() => {
                    self.unusable.push(e);
                    continue;
                }
                Err(e) => return Err(e),
            };
            for candidate in in_range {
                if !self.fetched.insert((id.clone(), candidate.clone())) {
                    continue;
                }
                match self.fetch_verdata(&id, &candidate).await {
                    Ok(data) => {
                        self.enqueue(&data.edges, Reach::Candidate);
                        self.data
                            .entry(id.clone())
                            .or_default()
                            .insert(candidate, data);
                    }
                    Err(e)
                        if (reach == Reach::Candidate
                            || matches!(candidate, Candidate::Release(_)))
                            && e.unusable_candidate() =>
                    {
                        self.unusable.push(e);
                    }
                    Err(e) => return Err(e),
                }
            }
        }
        Ok(())
    }

    /// The candidates `want` admits of `id`.
    async fn candidates(&mut self, id: &str, want: &Want) -> Result<Vec<Candidate>, ResolveError> {
        Ok(match want {
            Want::Version(spec) => {
                self.ensure_versions(id).await?;
                self.versions[id]
                    .iter()
                    .filter(|v| spec.matches(v))
                    .cloned()
                    .map(Candidate::Release)
                    .collect()
            }
            Want::Ref(git_ref) => vec![self.ensure_ref(id, git_ref).await?],
        })
    }

    /// List a package's candidate versions once, recording git SHAs. A pin is
    /// a candidate at the commit it holds, listed or not.
    async fn ensure_versions(&mut self, id: &str) -> Result<(), ResolveError> {
        if self.versions.contains_key(id) {
            return Ok(());
        }
        let source = self.sources[id].clone();
        let pinned = self
            .holdable_pin(id, &source)
            .map(|pin| (pin.version.clone(), pin.commit().map(str::to_string)));
        let listed = match source {
            Fetch::Registry { url, package } => self
                .provider
                .list_registry_versions(&url, &package)
                .await
                .map(|versions| {
                    versions
                        .into_iter()
                        .map(|version| (version, None))
                        .collect()
                }),
            Fetch::Git { url, .. } => self.provider.list_git_tags(&url).await.map(|tags| {
                tags.into_iter()
                    .map(|tag| (tag.version, Some(tag.sha)))
                    .collect::<Vec<_>>()
            }),
        };
        // Offline, what the lock pins is the one version there is.
        let mut candidates = match listed {
            Ok(listed) => listed,
            Err(ProviderError::Offline { .. }) if pinned.is_some() => Vec::new(),
            Err(e) => return Err(ResolveError::Provider(e)),
        };
        if let Some((version, sha)) = pinned {
            candidates.retain(|(listed, _)| *listed != version);
            candidates.push((version, sha));
        }
        let mut versions = Vec::new();
        for (version, sha) in candidates {
            if let Some(sha) = sha {
                self.shas
                    .entry(id.to_string())
                    .or_default()
                    .insert(Candidate::Release(version.clone()), sha);
            }
            versions.push(version);
        }
        self.versions.insert(id.to_string(), versions);
        Ok(())
    }

    /// What the lock pins `id`, from `source`, at: a registry version, or a git
    /// release at the commit the lock names. A ref's pin names no release: the
    /// commit a ref named need not be the one its version's tag names.
    fn holdable_pin(&self, id: &str, source: &Fetch) -> Option<&Pin> {
        let pin = self.pins.get(id)?;
        match (source, &pin.source) {
            (Fetch::Registry { .. }, LockedSource::Registry { .. }) => Some(pin),
            (Fetch::Git { .. }, LockedSource::Git(git)) => git.git_ref.is_none().then_some(pin),
            (Fetch::Registry { .. }, LockedSource::Git(_))
            | (Fetch::Git { .. }, LockedSource::Registry { .. }) => None,
        }
    }

    /// The candidate the solver tries first per package: the one the lock
    /// pins, so a solution keeps every pin it can.
    fn preferred(&self) -> BTreeMap<String, Candidate> {
        self.sources
            .iter()
            .filter_map(|(id, source)| {
                let pin = self.holdable_pin(id, source)?;
                Some((id.clone(), Candidate::Release(pin.version.clone())))
            })
            .collect()
    }

    /// The candidate `git_ref` of the git package `id` names, recording its
    /// SHA. The ref names the commit a pin holds where that ref made the pin.
    async fn ensure_ref(&mut self, id: &str, git_ref: &str) -> Result<Candidate, ResolveError> {
        let key = (id.to_string(), git_ref.to_string());
        if let Some(candidate) = self.refs.get(&key) {
            return Ok(candidate.clone());
        }
        let Fetch::Git { url, directory } = self.sources[id].clone() else {
            unreachable!("a ref names a git package");
        };
        let (version, sha) = if let Some(Pin {
            version,
            source: LockedSource::Git(pinned),
        }) = self.pins.get(id)
            && pinned.git_ref.as_deref() == Some(git_ref)
        {
            (version.clone(), pinned.commit.clone())
        } else {
            let sha = self
                .provider
                .resolve_git_ref(&url, git_ref)
                .await
                .map_err(ResolveError::Provider)?;
            let manifest = self
                .provider
                .fetch_git_manifest(&url, &sha, directory.as_deref())
                .await
                .map_err(ResolveError::Provider)?;
            let version =
                git_package_version(&manifest, &url, &sha).map_err(ResolveError::Provider)?;
            (version, sha)
        };
        let candidate = Candidate::Ref {
            version,
            git_ref: git_ref.to_string(),
        };
        self.shas
            .entry(id.to_string())
            .or_default()
            .insert(candidate.clone(), sha);
        self.refs.insert(key, candidate.clone());
        Ok(candidate)
    }

    /// Two of `edges`, the roots' and so built together, that declare one git
    /// package by pins that disagree ([`GitPin::agrees_with`]).
    fn git_pin_conflict(&self, edges: &[Edge]) -> Option<ResolveError> {
        for (i, (id, first)) in edges.iter().enumerate() {
            for (other, second) in &edges[i + 1..] {
                let (first, second) = (first.pin(), second.pin());
                if other == id
                    && matches!(self.sources[id], Fetch::Git { .. })
                    && !first.agrees_with(&second)
                {
                    return Some(ResolveError::GitPinConflict {
                        id: id.clone(),
                        first,
                        second,
                    });
                }
            }
        }
        None
    }

    /// A registry package `selected` at its locked version, whose tag now names
    /// another digest than the lock records.
    fn digest_moved(&self, selected: &BTreeMap<String, Candidate>) -> Option<ResolveError> {
        selected.iter().find_map(|(id, candidate)| {
            let Pin {
                version,
                source:
                    LockedSource::Registry {
                        integrity: locked, ..
                    },
            } = self.pins.get(id)?
            else {
                return None;
            };
            let LockedSource::Registry { integrity: now, .. } = &self.data[id][candidate].source
            else {
                return None;
            };
            (version == candidate.version() && locked != now).then(|| ResolveError::DigestMoved {
                id: id.clone(),
                version: version.to_string(),
                locked: locked.clone(),
                now: now.clone(),
            })
        })
    }

    /// Fetch one `(id, candidate)`'s manifest and record its edges + lock facts.
    async fn fetch_verdata(
        &mut self,
        id: &str,
        candidate: &Candidate,
    ) -> Result<VerData, ResolveError> {
        let source = self.sources[id].clone();
        match source {
            Fetch::Registry { url, package } => {
                let fetched = self
                    .provider
                    .fetch_registry_package(&url, &package, candidate.version())
                    .await;
                let info = match fetched {
                    Ok(info) => info,
                    // Offline, the lock's pin says the digest: a published
                    // package is a component, which depends on nothing.
                    Err(ProviderError::Offline { .. })
                        if let Some(Pin {
                            version,
                            source: LockedSource::Registry { integrity, .. },
                        }) = self.pins.get(id)
                            && version == candidate.version() =>
                    {
                        RegistryPackageInfo {
                            manifest: Manifest::default(),
                            integrity: integrity.clone(),
                        }
                    }
                    Err(e) => return Err(ResolveError::Provider(e)),
                };
                let edges = self
                    .expand(
                        &info.manifest.dependencies,
                        &info.manifest.registries,
                        Base::Registry,
                    )
                    .await?;
                Ok(VerData {
                    edges,
                    world: world_of(&info.manifest),
                    source: LockedSource::Registry {
                        integrity: info.integrity,
                        component: None,
                    },
                })
            }
            Fetch::Git { url, directory, .. } => {
                let sha = self.shas[id][candidate].clone();
                let manifest = self
                    .provider
                    .fetch_git_manifest(&url, &sha, directory.as_deref())
                    .await
                    .map_err(ResolveError::Provider)?;
                let base = Base::Git {
                    url: url.clone(),
                    version: candidate.version().clone(),
                    sha: sha.clone(),
                    directory: directory.clone().unwrap_or_default(),
                };
                let edges = self
                    .expand(&manifest.dependencies, &manifest.registries, base)
                    .await?;
                Ok(VerData {
                    edges,
                    world: world_of(&manifest),
                    source: LockedSource::Git(LockedGit {
                        url,
                        commit: sha,
                        git_ref: None,
                        directory,
                    }),
                })
            }
        }
    }

    /// Convert edges into `PubGrub` `(id, Ranges)` constraints, intersecting
    /// duplicate edges to the same id.
    fn ranges(&self, edges: &[Edge]) -> Vec<(String, Ranges<Candidate>)> {
        let mut merged: IndexMap<String, Ranges<Candidate>> = IndexMap::new();
        for (id, want) in edges {
            let range = self.range(id, want);
            merged
                .entry(id.clone())
                .and_modify(|existing| *existing = existing.intersection(&range))
                .or_insert(range);
        }
        merged.into_iter().collect()
    }

    /// The candidates of `id` that `want` admits, as a `PubGrub` range: exact
    /// against the versions actually available, and only the one the build
    /// holds where it holds one.
    fn range(&self, id: &str, want: &Want) -> Ranges<Candidate> {
        let admitted = self.admitted(id, want);
        match self.held.get(id) {
            Some(held) => admitted.intersection(&Ranges::singleton(held.clone())),
            None => admitted,
        }
    }

    fn admitted(&self, id: &str, want: &Want) -> Ranges<Candidate> {
        match want {
            Want::Version(spec) => self
                .versions
                .get(id)
                .into_iter()
                .flatten()
                .filter(|v| spec.matches(v))
                .map(|v| Ranges::singleton(Candidate::Release(v.clone())))
                .fold(Ranges::empty(), |acc, r| acc.union(&r)),
            Want::Ref(git_ref) => self
                .refs
                .get(&(id.to_string(), git_ref.clone()))
                .map_or_else(Ranges::empty, |candidate| {
                    Ranges::singleton(candidate.clone())
                }),
        }
    }

    /// Emit the selected packages as locked entries. `nondev_roots` are the ids
    /// directly required at runtime; a package reachable from one is not dev.
    /// `declared_roots` are the ids the roots' manifests require; a package
    /// reachable from none is undeclared.
    fn to_locked(
        &self,
        selected: &BTreeMap<String, Candidate>,
        nondev_roots: &BTreeSet<String>,
        declared_roots: &BTreeSet<String>,
    ) -> Vec<LockedPackage> {
        let nondev = self.closure(selected, nondev_roots);
        let declared = self.closure(selected, declared_roots);
        let mut out: Vec<LockedPackage> = selected
            .iter()
            .map(|(id, candidate)| {
                let data = &self.data[id][candidate];
                let mut deps: Vec<String> = data
                    .edges
                    .iter()
                    .filter_map(|(cid, _)| {
                        selected
                            .get(cid)
                            .map(|cv| format!("{cid}@{}", cv.version()))
                    })
                    .collect();
                deps.sort();
                deps.dedup();
                let mut source = data.source.clone();
                if let LockedSource::Git(git) = &mut source {
                    git.git_ref = match candidate {
                        Candidate::Release(_) => None,
                        Candidate::Ref { git_ref, .. } => Some(git_ref.clone()),
                    };
                }
                LockedPackage {
                    id: id.clone(),
                    version: candidate.version().to_string(),
                    source,
                    dev: !nondev.contains(id),
                    undeclared: !declared.contains(id),
                    world: data.world.clone(),
                    deps,
                }
            })
            .collect();
        out.sort_by(|a, b| {
            a.id.cmp(&b.id)
                .then_with(|| version_order(&a.version, &b.version))
        });
        out
    }

    /// Ids reachable from `roots` through the selected graph.
    fn closure(
        &self,
        selected: &BTreeMap<String, Candidate>,
        roots: &BTreeSet<String>,
    ) -> BTreeSet<String> {
        let mut reached = BTreeSet::new();
        let mut stack: Vec<String> = roots
            .iter()
            .filter(|id| selected.contains_key(*id))
            .cloned()
            .collect();
        while let Some(id) = stack.pop() {
            if !reached.insert(id.clone()) {
                continue;
            }
            if let Some(version) = selected.get(&id) {
                for (cid, _) in &self.data[&id][version].edges {
                    if selected.contains_key(cid) && !reached.contains(cid) {
                        stack.push(cid.clone());
                    }
                }
            }
        }
        reached
    }
}

/// The crawled graph, choosing a package's pinned candidate where the range
/// holds it, and the newest otherwise.
struct PinsFirst {
    graph: OfflineDependencyProvider<String, Ranges<Candidate>>,
    pins: BTreeMap<String, Candidate>,
}

impl Solver for PinsFirst {
    type P = String;
    type V = Candidate;
    type VS = Ranges<Candidate>;
    type M = String;
    type Err = Infallible;
    type Priority = <OfflineDependencyProvider<String, Ranges<Candidate>> as Solver>::Priority;

    fn prioritize(
        &self,
        package: &String,
        range: &Ranges<Candidate>,
        statistics: &PackageResolutionStatistics,
    ) -> Self::Priority {
        self.graph.prioritize(package, range, statistics)
    }

    fn choose_version(
        &self,
        package: &String,
        range: &Ranges<Candidate>,
    ) -> Result<Option<Candidate>, Infallible> {
        match self.pins.get(package) {
            Some(pin) if range.contains(pin) => Ok(Some(pin.clone())),
            Some(_) | None => self.graph.choose_version(package, range),
        }
    }

    fn get_dependencies(
        &self,
        package: &String,
        candidate: &Candidate,
    ) -> Result<Dependencies<String, Ranges<Candidate>, String>, Infallible> {
        self.graph.get_dependencies(package, candidate)
    }
}

/// The solver's derivation, then why each candidate it was not offered
/// cannot be used.
fn solve_error(err: PubGrubError<PinsFirst>, unusable: &[ResolveError]) -> ResolveError {
    let PubGrubError::NoSolution(tree) = err;
    let mut report = DefaultStringReporter::report(&tree);
    for e in unusable {
        report.push_str(&format!("\nunusable: {e}"));
    }
    ResolveError::NoSolution { report }
}

fn parse_req(dep: &str, requirement: &str) -> Result<VersionSpecifier, ResolveError> {
    VersionSpecifier::parse(requirement).map_err(|e| ResolveError::InvalidRequirement {
        dep: dep.to_string(),
        requirement: requirement.to_string(),
        reason: e.to_string(),
    })
}

fn world_of(manifest: &Manifest) -> IndexMap<String, String> {
    manifest
        .world
        .iter()
        .map(|(fq, w)| (fq.clone(), w.entry.clone()))
        .collect()
}

// Order versions by semver, not lexically (so `1.9.0` precedes `1.10.0`).
fn version_order(a: &str, b: &str) -> std::cmp::Ordering {
    match (Version::parse(a), Version::parse(b)) {
        (Ok(av), Ok(bv)) => av.cmp(&bv),
        _ => a.cmp(b),
    }
}

/// A chain of packages that take each other by path, back to the first, in
/// the graph `takes` maps each package to those it takes by path in.
fn path_cycle(takes: &BTreeMap<String, BTreeSet<String>>) -> Option<Vec<String>> {
    fn walk<'a>(
        package: &'a str,
        takes: &'a BTreeMap<String, BTreeSet<String>>,
        chain: &mut Vec<&'a str>,
        done: &mut BTreeSet<&'a str>,
    ) -> Option<Vec<String>> {
        if let Some(start) = chain.iter().position(|p| *p == package) {
            let mut cycle: Vec<String> = chain[start..].iter().map(ToString::to_string).collect();
            cycle.push(package.to_string());
            return Some(cycle);
        }
        if !done.insert(package) {
            return None;
        }
        chain.push(package);
        let found = takes
            .get(package)
            .into_iter()
            .flatten()
            .find_map(|taken| walk(taken, takes, chain, done));
        chain.pop();
        found
    }
    let mut done = BTreeSet::new();
    takes
        .keys()
        .find_map(|package| walk(package, takes, &mut Vec::new(), &mut done))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::{GitTagInfo, InMemoryDependencyProvider, RegistryPackageInfo};
    use crate::version::Version;
    use std::assert_matches;
    use std::future::Future;

    use super::resolve as resolve_roots;

    // The shapes the tests resolve in: one root, held to a lock's pins, or
    // to what a build took too, and several roots.
    async fn resolve(
        manifest: &Manifest,
        provider: &impl DependencyProvider,
    ) -> Result<Vec<LockedPackage>, ResolveError> {
        resolve_roots(&[(manifest, "")], &[], &[], provider).await
    }

    async fn resolve_pinned(
        manifest: &Manifest,
        pinned: &[LockedPackage],
        provider: &impl DependencyProvider,
    ) -> Result<Vec<LockedPackage>, ResolveError> {
        resolve_roots(&[(manifest, "")], pinned, &[], provider).await
    }

    async fn resolve_keeping(
        manifest: &Manifest,
        pinned: &[LockedPackage],
        taken: &[LockedPackage],
        provider: &impl DependencyProvider,
    ) -> Result<Vec<LockedPackage>, ResolveError> {
        resolve_roots(&[(manifest, "")], pinned, taken, provider).await
    }

    async fn resolve_together(
        roots: &[(&Manifest, &str)],
        pinned: &[LockedPackage],
        provider: &impl DependencyProvider,
    ) -> Result<Vec<LockedPackage>, ResolveError> {
        resolve_roots(roots, pinned, &[], provider).await
    }

    fn block_on<F: Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(future)
    }

    fn root(deps_toml: &str) -> Manifest {
        format!(
            r#"
[package]
namespace = "acme"
name = "app"
version = "0.1.0"

[registries]
default = "https://wa.dev"

[dependencies]
{deps_toml}
"#
        )
        .parse()
        .unwrap()
    }

    fn leaf_info(name: &str, version: &str, integrity: &str) -> RegistryPackageInfo {
        RegistryPackageInfo {
            manifest: format!(
                "[package]\nnamespace = \"acme\"\nname = \"{name}\"\nversion = \"{version}\"\n"
            )
            .parse()
            .unwrap(),
            integrity: integrity.to_string(),
        }
    }

    fn leaf_manifest(name: &str, version: &str) -> Manifest {
        format!("[package]\nnamespace = \"acme\"\nname = \"{name}\"\nversion = \"{version}\"\n")
            .parse()
            .unwrap()
    }

    #[test]
    fn resolves_single_registry_dep() {
        block_on(async {
            let manifest = root(r#""mizchi:brotli" = { version = "^0.2.0" }"#);
            let mut provider = InMemoryDependencyProvider::new();
            provider.add_registry_package(
                "https://wa.dev",
                "mizchi:brotli",
                Version::parse("0.2.0").unwrap(),
                leaf_info("brotli", "0.2.0", "sha256:beef"),
            );

            let locked = resolve(&manifest, &provider).await.unwrap();
            assert_eq!(locked.len(), 1);
            let p = &locked[0];
            assert_eq!(p.id, "registry+https://wa.dev/mizchi:brotli");
            assert_eq!(p.version, "0.2.0");
            assert_eq!(p.integrity(), Some("sha256:beef"));
            assert!(!p.dev);
            assert!(p.deps.is_empty(), "{:?}", p.deps);
        });
    }

    #[test]
    fn a_resolution_keeps_what_the_build_took() {
        block_on(async {
            let release = |name: &str, version: &str, deps: &str| RegistryPackageInfo {
                manifest: format!(
                    "[package]\nnamespace = \"ns\"\nname = \"{name}\"\nversion = \"{version}\"\n\n\
                     [registries]\ndefault = \"https://wa.dev\"\n\n[dependencies]\n{deps}"
                )
                .parse()
                .unwrap(),
                integrity: format!("sha256:{}", version.replace('.', "")),
            };
            let mut provider = InMemoryDependencyProvider::new();
            for (name, version, deps) in [
                ("a", "1.0.0", "\"ns:x\" = { version = \"=1.0.0\" }\n"),
                ("a", "2.0.0", "\"ns:x\" = { version = \"=2.0.0\" }\n"),
                ("x", "1.0.0", ""),
                ("x", "2.0.0", ""),
            ] {
                provider.add_registry_package(
                    "https://wa.dev",
                    format!("ns:{name}"),
                    Version::parse(version).unwrap(),
                    release(name, version, deps),
                );
            }
            let x = "registry+https://wa.dev/ns:x".to_string();
            let taken = [LockedPackage::registry(
                x.clone(),
                "1.0.0".to_string(),
                "sha256:100".to_string(),
            )];
            let manifest = root(r#""ns:a" = { version = "latest" }"#);
            let locked = resolve_keeping(&manifest, &taken, &taken, &provider)
                .await
                .unwrap();
            let versions: Vec<_> = locked
                .iter()
                .map(|p| (p.id.as_str(), p.version.as_str()))
                .collect();
            assert_eq!(
                versions,
                [
                    ("registry+https://wa.dev/ns:a", "1.0.0"),
                    (x.as_str(), "1.0.0")
                ]
            );
        });
    }

    #[test]
    fn a_rejected_release_registers_no_source() {
        block_on(async {
            let ssh = "git@github.com:acme/x";
            let release = |version: &str, deps: &str| RegistryPackageInfo {
                manifest: format!(
                    "[package]\nnamespace = \"ns\"\nname = \"a\"\nversion = \"{version}\"\n\n\
                     [dependencies]\n{deps}"
                )
                .parse()
                .unwrap(),
                integrity: format!("sha256:{}", version.replace('.', "")),
            };
            let mut provider = InMemoryDependencyProvider::new();
            // The newest release names `x` by an https URL nothing serves, and
            // a workspace dependency no release may declare: it is passed over.
            provider.add_registry_package(
                "https://wa.dev",
                "ns:a",
                Version::parse("2.0.0").unwrap(),
                release(
                    "2.0.0",
                    "\"lib:x\" = { git = \"https://github.com/acme/x\", ref = \"main\" }\n\
                     \"ns:w\" = { workspace = true }\n",
                ),
            );
            provider.add_registry_package(
                "https://wa.dev",
                "ns:a",
                Version::parse("1.0.0").unwrap(),
                release(
                    "1.0.0",
                    &format!("\"lib:x\" = {{ git = \"{ssh}\", ref = \"main\" }}\n"),
                ),
            );
            provider.add_git_ref(ssh, "main", "c1");
            provider.add_git_manifest(ssh, "c1", leaf_manifest("x", "0.1.0"));
            let locked = resolve(&root(r#""ns:a" = { version = "latest" }"#), &provider)
                .await
                .unwrap();
            let x = locked.iter().find(|p| p.id.ends_with("acme/x")).unwrap();
            assert_eq!(x.git().map(|git| git.url.as_str()), Some(ssh));
        });
    }

    #[test]
    fn a_pinned_version_whose_tag_names_another_digest_fails() {
        block_on(async {
            let manifest = root(r#""mizchi:brotli" = { version = "^0.2.0" }"#);
            let mut provider = InMemoryDependencyProvider::new();
            provider.add_registry_package(
                "https://wa.dev",
                "mizchi:brotli",
                Version::parse("0.2.0").unwrap(),
                leaf_info("brotli", "0.2.0", "sha256:beef"),
            );
            let id = "registry+https://wa.dev/mizchi:brotli".to_string();
            let held =
                LockedPackage::registry(id.clone(), "0.2.0".to_string(), "sha256:beef".to_string());
            let locked = resolve_pinned(&manifest, &[held], &provider).await.unwrap();
            assert_eq!(locked[0].integrity(), Some("sha256:beef"));

            let moved = LockedPackage::registry(id, "0.2.0".to_string(), "sha256:dead".to_string());
            let err = resolve_pinned(&manifest, &[moved], &provider)
                .await
                .unwrap_err();
            assert_matches!(err, ResolveError::DigestMoved { .. });
        });
    }

    #[test]
    fn a_moved_digest_of_a_version_no_solution_keeps_does_not_fail() {
        block_on(async {
            let manifest =
                root("\"ns:a\" = { version = \"latest\" }\n\"ns:b\" = { version = \"latest\" }\n");
            let mut provider = InMemoryDependencyProvider::new();
            for v in ["1.0.0", "2.0.0"] {
                provider.add_registry_package(
                    "https://wa.dev",
                    "ns:a",
                    Version::parse(v).unwrap(),
                    leaf_info("a", v, &format!("sha256:a{}", &v[..1])),
                );
            }
            provider.add_registry_package(
                "https://wa.dev",
                "ns:b",
                Version::parse("1.0.0").unwrap(),
                RegistryPackageInfo {
                    manifest:
                        "[package]\nnamespace = \"acme\"\nname = \"b\"\nversion = \"1.0.0\"\n\n\
                               [registries]\ndefault = \"https://wa.dev\"\n\n\
                               [dependencies]\n\"ns:a\" = { version = \"^2.0.0\" }\n"
                            .parse()
                            .unwrap(),
                    integrity: "sha256:b1".to_string(),
                },
            );
            let moved = LockedPackage::registry(
                "registry+https://wa.dev/ns:a".to_string(),
                "1.0.0".to_string(),
                "sha256:before".to_string(),
            );
            let locked = resolve_pinned(&manifest, &[moved], &provider)
                .await
                .unwrap();
            let a = locked.iter().find(|p| p.id.ends_with("ns:a")).unwrap();
            assert_eq!(a.version, "2.0.0");
        });
    }

    #[test]
    fn selects_highest_compatible_version() {
        block_on(async {
            let manifest = root(r#""ns:pkg" = { version = "^1.0.0" }"#);
            let mut provider = InMemoryDependencyProvider::new();
            for v in ["1.0.0", "1.2.0", "2.0.0"] {
                provider.add_registry_package(
                    "https://wa.dev",
                    "ns:pkg",
                    Version::parse(v).unwrap(),
                    leaf_info("pkg", v, &format!("sha256:{v}")),
                );
            }
            let locked = resolve(&manifest, &provider).await.unwrap();
            assert_eq!(locked.len(), 1);
            assert_eq!(locked[0].version, "1.2.0");
        });
    }

    #[test]
    fn backtracks_past_the_highest_version_to_satisfy_a_second_constraint() {
        block_on(async {
            // app -> a (-> c ">=1.0"), app -> b (-> c "=1.2"). Greedy would pick
            // the highest c (1.5) for a, then fail on b; `PubGrub` backtracks to 1.2.
            let manifest = root(
                r#""ns:a" = { version = "^1.0.0" }
"ns:b" = { version = "^1.0.0" }"#,
            );
            let dep_manifest = |name: &str, dep: &str| -> Manifest {
                format!(
                    "[package]\nnamespace = \"acme\"\nname = \"{name}\"\nversion = \"1.0.0\"\n\n[registries]\ndefault = \"https://wa.dev\"\n\n[dependencies]\n{dep}\n"
                )
                .parse()
                .unwrap()
            };
            let mut provider = InMemoryDependencyProvider::new();
            provider.add_registry_package(
                "https://wa.dev",
                "ns:a",
                Version::parse("1.0.0").unwrap(),
                RegistryPackageInfo {
                    manifest: dep_manifest("a", r#""ns:c" = { version = "^1.0.0" }"#),
                    integrity: "sha256:a".to_string(),
                },
            );
            provider.add_registry_package(
                "https://wa.dev",
                "ns:b",
                Version::parse("1.0.0").unwrap(),
                RegistryPackageInfo {
                    manifest: dep_manifest("b", r#""ns:c" = { version = "~1.2.0" }"#),
                    integrity: "sha256:b".to_string(),
                },
            );
            for v in ["1.2.0", "1.5.0"] {
                provider.add_registry_package(
                    "https://wa.dev",
                    "ns:c",
                    Version::parse(v).unwrap(),
                    leaf_info("c", v, "sha256:c"),
                );
            }
            let locked = resolve(&manifest, &provider).await.unwrap();
            let c = locked
                .iter()
                .find(|p| p.id.ends_with("ns:c"))
                .expect("c present");
            assert_eq!(c.version, "1.2.0", "`PubGrub` should backtrack to 1.2.0");
        });
    }

    #[test]
    fn resolves_transitive_registry_deps() {
        block_on(async {
            let manifest = root(r#""ns:a" = { version = "^1.0.0" }"#);
            let mut provider = InMemoryDependencyProvider::new();
            let a_manifest: Manifest = r#"
[package]
namespace = "acme"
name = "a"
version = "1.0.0"

[registries]
default = "https://wa.dev"

[dependencies]
"ns:b" = { version = "^1.0.0" }
"#
            .parse()
            .unwrap();
            provider.add_registry_package(
                "https://wa.dev",
                "ns:a",
                Version::parse("1.0.0").unwrap(),
                RegistryPackageInfo {
                    manifest: a_manifest,
                    integrity: "sha256:a".to_string(),
                },
            );
            provider.add_registry_package(
                "https://wa.dev",
                "ns:b",
                Version::parse("1.3.0").unwrap(),
                leaf_info("b", "1.3.0", "sha256:b"),
            );

            let locked = resolve(&manifest, &provider).await.unwrap();
            assert_eq!(locked.len(), 2, "{locked:?}");
            let a = locked
                .iter()
                .find(|p| p.id.ends_with("ns:a"))
                .expect("a present");
            assert_eq!(a.deps, vec!["registry+https://wa.dev/ns:b@1.3.0"]);
        });
    }

    #[test]
    fn incompatible_requirements_have_no_solution() {
        block_on(async {
            let manifest = root(
                r#""ns:a" = { version = "^1.0.0" }
"ns:b" = { version = "^1.0.0" }"#,
            );
            let dep_manifest = |name: &str, dep: &str| -> Manifest {
                format!(
                    "[package]\nnamespace = \"acme\"\nname = \"{name}\"\nversion = \"1.0.0\"\n\n[registries]\ndefault = \"https://wa.dev\"\n\n[dependencies]\n{dep}\n"
                )
                .parse()
                .unwrap()
            };
            let mut provider = InMemoryDependencyProvider::new();
            provider.add_registry_package(
                "https://wa.dev",
                "ns:a",
                Version::parse("1.0.0").unwrap(),
                RegistryPackageInfo {
                    manifest: dep_manifest("a", r#""ns:c" = { version = "^1.0.0" }"#),
                    integrity: "sha256:a".to_string(),
                },
            );
            provider.add_registry_package(
                "https://wa.dev",
                "ns:b",
                Version::parse("1.0.0").unwrap(),
                RegistryPackageInfo {
                    manifest: dep_manifest("b", r#""ns:c" = { version = "=2.0.0" }"#),
                    integrity: "sha256:b".to_string(),
                },
            );
            for v in ["1.0.0", "2.0.0"] {
                provider.add_registry_package(
                    "https://wa.dev",
                    "ns:c",
                    Version::parse(v).unwrap(),
                    leaf_info("c", v, "sha256:c"),
                );
            }
            let err = resolve(&manifest, &provider).await.unwrap_err();
            assert_matches!(err, ResolveError::NoSolution { .. });
        });
    }

    #[test]
    fn what_only_a_package_beyond_the_roots_reaches_is_undeclared() {
        block_on(async {
            let mut provider = InMemoryDependencyProvider::new();
            for name in ["shared", "own"] {
                provider.add_registry_package(
                    "https://wa.dev",
                    format!("acme:{name}"),
                    Version::parse("1.0.0").unwrap(),
                    leaf_info(name, "1.0.0", "sha256:00"),
                );
            }
            let member = root(r#""acme:shared" = { version = "^1" }"#);
            let beyond = root(
                r#""acme:shared" = { version = "^1" }
"acme:own" = { version = "^1" }"#,
            );
            let locked = resolve_with_beyond(
                &[(&member, "")],
                Some((&beyond, "../tool")),
                &[],
                &[],
                &provider,
            )
            .await
            .unwrap();
            let undeclared: Vec<(&str, bool, bool)> = locked
                .packages
                .iter()
                .map(|p| (p.id.as_str(), p.undeclared, p.dev))
                .collect();
            assert_eq!(
                undeclared,
                [
                    ("registry+https://wa.dev/acme:own", true, false),
                    ("registry+https://wa.dev/acme:shared", false, false),
                ]
            );
        });
    }

    #[test]
    fn each_root_reaches_its_own_runtime_dependencies() {
        block_on(async {
            let mut provider = InMemoryDependencyProvider::new();
            provider.add_registry_package(
                "https://wa.dev",
                "acme:mid",
                Version::parse("1.0.0").unwrap(),
                RegistryPackageInfo {
                    manifest: root(r#""acme:leaf" = { version = "^1" }"#),
                    integrity: "sha256:00".to_string(),
                },
            );
            for name in ["leaf", "test", "own"] {
                provider.add_registry_package(
                    "https://wa.dev",
                    format!("acme:{name}"),
                    Version::parse("1.0.0").unwrap(),
                    leaf_info(name, "1.0.0", "sha256:00"),
                );
            }
            let a = root(r#""acme:mid" = { version = "^1" }"#);
            let mut b = root("");
            b.dev_dependencies = root(r#""acme:test" = { version = "^1" }"#).dependencies;
            let beyond = root(r#""acme:own" = { version = "^1" }"#);
            let resolved = resolve_with_beyond(
                &[(&a, "a"), (&b, "b")],
                Some((&beyond, "../tool")),
                &[],
                &[],
                &provider,
            )
            .await
            .unwrap();
            let reached = |root: usize, dev| -> Vec<&str> {
                resolved
                    .reached_by(root, dev)
                    .map(|p| p.id.as_str())
                    .collect()
            };
            assert_eq!(
                reached(0, DevDependencies::Excluded),
                [
                    "registry+https://wa.dev/acme:leaf",
                    "registry+https://wa.dev/acme:mid"
                ]
            );
            assert_eq!(reached(1, DevDependencies::Excluded), [] as [&str; 0]);
            assert_eq!(
                reached(1, DevDependencies::Imported),
                ["registry+https://wa.dev/acme:test"]
            );
            assert_eq!(
                reached(2, DevDependencies::Imported),
                ["registry+https://wa.dev/acme:own"]
            );
        });
    }

    #[test]
    fn non_dev_requirement_downgrades_dev_mark() {
        block_on(async {
            let manifest: Manifest = r#"
[package]
namespace = "acme"
name = "app"
version = "0.1.0"

[registries]
default = "https://wa.dev"

[dependencies]
"ns:x" = { version = "^1.0.0" }

[dev-dependencies]
"ns:x" = { version = "^1.0.0" }
"#
            .parse()
            .unwrap();
            let mut provider = InMemoryDependencyProvider::new();
            provider.add_registry_package(
                "https://wa.dev",
                "ns:x",
                Version::parse("1.0.0").unwrap(),
                leaf_info("x", "1.0.0", "sha256:x"),
            );
            let locked = resolve(&manifest, &provider).await.unwrap();
            assert_eq!(locked.len(), 1);
            assert!(!locked[0].dev, "a runtime dep must not be locked dev=true");
        });
    }

    #[test]
    fn dev_only_dep_is_marked_dev() {
        block_on(async {
            let manifest: Manifest = r#"
[package]
namespace = "acme"
name = "app"
version = "0.1.0"

[registries]
default = "https://wa.dev"

[dev-dependencies]
"ns:x" = { version = "^1.0.0" }
"#
            .parse()
            .unwrap();
            let mut provider = InMemoryDependencyProvider::new();
            provider.add_registry_package(
                "https://wa.dev",
                "ns:x",
                Version::parse("1.0.0").unwrap(),
                leaf_info("x", "1.0.0", "sha256:x"),
            );
            let locked = resolve(&manifest, &provider).await.unwrap();
            assert_eq!(locked.len(), 1);
            assert!(locked[0].dev, "a dev-only dep must be locked dev=true");
        });
    }

    #[test]
    fn nested_path_dep_rebases_onto_declarer() {
        block_on(async {
            let manifest: Manifest = r#"
[package]
namespace = "acme"
name = "app"
version = "0.1.0"

[dependencies]
"lib:a" = { path = "pkgs/a" }
"#
            .parse()
            .unwrap();
            let a: Manifest = r#"
[package]
namespace = "acme"
name = "a"
version = "0.1.0"

[dependencies]
"lib:b" = { path = "../b" }
"#
            .parse()
            .unwrap();
            let b: Manifest = r#"
[package]
namespace = "acme"
name = "b"
version = "0.1.0"

[registries]
default = "https://wa.dev"

[dependencies]
"ns:dep" = { version = "^1.0.0" }
"#
            .parse()
            .unwrap();
            let mut provider = InMemoryDependencyProvider::new();
            // a is at pkgs/a; its `../b` rebases to pkgs/b.
            provider.add_path_manifest("pkgs/a", a);
            provider.add_path_manifest("pkgs/b", b);
            provider.add_registry_package(
                "https://wa.dev",
                "ns:dep",
                Version::parse("1.0.0").unwrap(),
                leaf_info("dep", "1.0.0", "sha256:d"),
            );
            let locked = resolve(&manifest, &provider).await.unwrap();
            assert_eq!(locked.len(), 1, "{locked:?}");
            assert_eq!(locked[0].id, "registry+https://wa.dev/ns:dep");
        });
    }

    #[test]
    fn an_absolute_path_dependency_of_a_member_is_not_rebased() {
        block_on(async {
            let member = root("\"lib:shared\" = { path = \"/opt/shared\" }\n");
            let shared: Manifest = "[package]\nnamespace = \"acme\"\nname = \"shared\"\n\
                                    version = \"0.1.0\"\n\n[registries]\ndefault = \"https://wa.dev\"\n\n\
                                    [dependencies]\n\"ns:dep\" = { version = \"^1.0.0\" }\n"
                .parse()
                .unwrap();
            let mut provider = InMemoryDependencyProvider::new();
            provider.add_path_manifest("/opt/shared", shared);
            provider.add_registry_package(
                "https://wa.dev",
                "ns:dep",
                Version::parse("1.0.0").unwrap(),
                leaf_info("dep", "1.0.0", "sha256:d"),
            );
            let locked = resolve_together(&[(&member, "member")], &[], &provider)
                .await
                .unwrap();
            assert_eq!(locked[0].id, "registry+https://wa.dev/ns:dep");
        });
    }

    #[test]
    fn a_path_the_fold_refuses_once_joined_is_an_error() {
        block_on(async {
            // `../C:x` folds alone, and from `a` joins to the drive-relative `C:x`.
            let a: Manifest =
                "[package]\nnamespace = \"acme\"\nname = \"a\"\nversion = \"0.1.0\"\n\n\
                 [dependencies]\n\"lib:x\" = { path = \"../C:x\" }\n"
                    .parse()
                    .unwrap();
            let mut provider = InMemoryDependencyProvider::new();
            provider.add_path_manifest("a", a);
            match resolve(&root(r#""lib:a" = { path = "a" }"#), &provider).await {
                Err(ResolveError::InvalidPath { dep, path, .. }) => {
                    assert_eq!([dep.as_str(), path.as_str()], ["lib:x", "../C:x"]);
                }
                other => panic!("{other:?}"),
            }
        });
    }

    #[test]
    fn a_path_dependency_cycle_is_an_error() {
        block_on(async {
            let package = |name: &str, path: &str| -> Manifest {
                format!(
                    "[package]\nnamespace = \"acme\"\nname = \"{name}\"\nversion = \"0.1.0\"\n\n\
                     [registries]\ndefault = \"https://wa.dev\"\n\n\
                     [dependencies]\n\"lib:next\" = {{ path = \"{path}\" }}\n\
                     \"ns:dep\" = {{ version = \"^1.0.0\" }}\n"
                )
                .parse()
                .unwrap()
            };
            let mut provider = InMemoryDependencyProvider::new();
            // a and b take each other.
            provider.add_path_manifest("a", package("a", "../b"));
            provider.add_path_manifest("b", package("b", "../a"));
            provider.add_registry_package(
                "https://wa.dev",
                "ns:dep",
                Version::parse("1.0.0").unwrap(),
                leaf_info("dep", "1.0.0", "sha256:d"),
            );
            let cycle = |result: Result<Vec<LockedPackage>, ResolveError>| match result {
                Err(ResolveError::PathCycle { chain }) => chain,
                other => panic!("{other:?}"),
            };
            let chain = cycle(resolve(&root(r#""lib:a" = { path = "a" }"#), &provider).await);
            assert_eq!(chain, ["acme:a@0.1.0", "acme:b@0.1.0", "acme:a@0.1.0"]);

            // The root reaching both before either reaches the other.
            let both = root("\"lib:a\" = { path = \"a\" }\n\"lib:b\" = { path = \"a/../b\" }");
            cycle(resolve(&both, &provider).await);

            // A git package taking its own directory.
            let url = "https://github.com/acme/x";
            let mut provider = InMemoryDependencyProvider::new();
            provider.add_git_ref(url, "main", "c1");
            provider.add_git_manifest(url, "c1", package("x", "."));
            provider.add_registry_package(
                "https://wa.dev",
                "ns:dep",
                Version::parse("1.0.0").unwrap(),
                leaf_info("dep", "1.0.0", "sha256:d"),
            );
            let manifest = root(&format!(r#""lib:x" = {{ git = "{url}", ref = "main" }}"#));
            cycle(resolve(&manifest, &provider).await);
        });
    }

    #[test]
    fn a_package_two_path_dependencies_reach_is_flattened_once() {
        block_on(async {
            let mut provider = InMemoryDependencyProvider::new();
            let taking = |name: &str, deps: &str| -> Manifest {
                format!(
                    "[package]\nnamespace = \"acme\"\nname = \"{name}\"\nversion = \"0.1.0\"\n\n\
                     [registries]\ndefault = \"https://wa.dev\"\n\n[dependencies]\n{deps}"
                )
                .parse()
                .unwrap()
            };
            provider.add_path_manifest("a", taking("a", "\"lib:c\" = { path = \"../c\" }\n"));
            provider.add_path_manifest("b", taking("b", "\"lib:c\" = { path = \"../c\" }\n"));
            provider.add_path_manifest("c", taking("c", "\"ns:dep\" = { version = \"^1.0.0\" }\n"));
            provider.add_registry_package(
                "https://wa.dev",
                "ns:dep",
                Version::parse("1.0.0").unwrap(),
                leaf_info("dep", "1.0.0", "sha256:d"),
            );
            let diamond = root("\"lib:a\" = { path = \"a\" }\n\"lib:b\" = { path = \"b\" }");
            let locked = resolve(&diamond, &provider).await.unwrap();
            assert_eq!(locked.len(), 1, "{locked:?}");
        });
    }

    // One package is one directory: two directories that declare one
    // coordinate claim it twice, and neither is skipped as the other.
    #[test]
    fn a_package_two_directories_declare_is_an_error_naming_both() {
        block_on(async {
            let mut provider = InMemoryDependencyProvider::new();
            for dir in ["vendor/a", "vendor/b"] {
                provider.add_path_manifest(dir, leaf_manifest("c", "0.1.0"));
            }
            let twice =
                root("\"lib:a\" = { path = \"vendor/a\" }\n\"lib:b\" = { path = \"vendor/b\" }");
            match resolve(&twice, &provider).await {
                Err(ResolveError::PackageClaimedTwice {
                    package,
                    first,
                    second,
                }) => {
                    assert_eq!(package, "acme:c@0.1.0");
                    assert_eq!(
                        [first.as_str(), second.as_str()],
                        ["./vendor/a", "./vendor/b"]
                    );
                }
                other => panic!("{other:?}"),
            }
        });
    }

    #[test]
    fn unsatisfiable_requirement_has_no_solution() {
        block_on(async {
            let manifest = root(r#""ns:pkg" = { version = "^2.0.0" }"#);
            let mut provider = InMemoryDependencyProvider::new();
            provider.add_registry_package(
                "https://wa.dev",
                "ns:pkg",
                Version::parse("1.0.0").unwrap(),
                leaf_info("pkg", "1.0.0", "sha256:x"),
            );
            let err = resolve(&manifest, &provider).await.unwrap_err();
            assert_matches!(err, ResolveError::NoSolution { .. });
        });
    }

    #[test]
    fn path_dep_is_traversed_but_not_locked() {
        block_on(async {
            let manifest: Manifest = r#"
[package]
namespace = "acme"
name = "app"
version = "0.1.0"

[dependencies]
"lib:shared" = { path = "../shared" }
"#
            .parse()
            .unwrap();
            let shared: Manifest = r#"
[package]
namespace = "acme"
name = "shared"
version = "0.1.0"

[registries]
default = "https://wa.dev"

[dependencies]
"ns:dep" = { version = "^1.0.0" }
"#
            .parse()
            .unwrap();
            let mut provider = InMemoryDependencyProvider::new();
            provider.add_path_manifest("../shared", shared);
            provider.add_registry_package(
                "https://wa.dev",
                "ns:dep",
                Version::parse("1.0.0").unwrap(),
                leaf_info("dep", "1.0.0", "sha256:d"),
            );

            let locked = resolve(&manifest, &provider).await.unwrap();
            assert_eq!(locked.len(), 1, "{locked:?}");
            assert_eq!(locked[0].id, "registry+https://wa.dev/ns:dep");
        });
    }

    #[test]
    fn leaf_path_dep_locks_nothing() {
        block_on(async {
            let manifest: Manifest = r#"
[package]
namespace = "acme"
name = "app"
version = "0.1.0"

[dependencies]
"lib:shared" = { path = "../shared" }
"#
            .parse()
            .unwrap();
            let mut provider = InMemoryDependencyProvider::new();
            provider.add_path_manifest("../shared", leaf_manifest("shared", "0.1.0"));

            let locked = resolve(&manifest, &provider).await.unwrap();
            assert!(locked.is_empty(), "{locked:?}");
        });
    }

    #[test]
    fn workspace_source_is_not_yet_supported() {
        block_on(async {
            let manifest: Manifest = r#"
[package]
namespace = "acme"
name = "app"
version = "0.1.0"

[dependencies]
"acme:json" = { workspace = true }
"#
            .parse()
            .unwrap();
            let provider = InMemoryDependencyProvider::new();
            let err = resolve(&manifest, &provider).await.unwrap_err();
            assert_matches!(
                err,
                ResolveError::UnsupportedSource {
                    kind: "workspace",
                    ..
                }
            );
        });
    }

    #[test]
    fn two_refs_of_one_git_package_are_a_conflict() {
        block_on(async {
            let manifest = |key: &str, url: &str, git_ref: &str| {
                root(&format!(
                    r#""{key}" = {{ git = "{url}", ref = "{git_ref}" }}"#
                ))
            };
            let a = manifest("acme:x", "https://github.com/acme/x", "main");
            let b = manifest("lib:x", "git@github.com:acme/x.git", "v2");
            let mut provider = InMemoryDependencyProvider::new();
            for url in ["https://github.com/acme/x", "git@github.com:acme/x.git"] {
                provider.add_git_ref(url, "main", "c1");
                provider.add_git_ref(url, "v2", "c2");
                provider.add_git_manifest(url, "c1", leaf_manifest("x", "1.0.0"));
                provider.add_git_manifest(url, "c2", leaf_manifest("x", "2.0.0"));
            }
            let err = resolve_together(&[(&a, "a"), (&b, "b")], &[], &provider)
                .await
                .unwrap_err();
            let message = err.to_string();
            assert!(
                message.contains("git+github.com/acme/x")
                    && message.contains("main")
                    && message.contains("v2"),
                "{message}"
            );

            let c = manifest("lib:x", "git@github.com:acme/x.git", "main");
            let locked = resolve_together(&[(&a, "a"), (&c, "c")], &[], &provider)
                .await
                .unwrap();
            assert_eq!(locked.len(), 1, "one ref is no conflict");
            assert_eq!(locked[0].version, "1.0.0");
            assert_eq!(commit_of(&locked[0]), Some("c1"));
        });
    }

    /// A registry package `ns:a` whose release `version` takes the git
    /// package at `url` by `git_ref`.
    fn add_release_taking_a_ref(
        provider: &mut InMemoryDependencyProvider,
        version: &str,
        url: &str,
        git_ref: &str,
    ) {
        provider.add_registry_package(
            "https://wa.dev",
            "ns:a",
            Version::parse(version).unwrap(),
            RegistryPackageInfo {
                manifest: format!(
                    "[package]\nnamespace = \"ns\"\nname = \"a\"\nversion = \"{version}\"\n\n\
                     [dependencies]\n\"lib:x\" = {{ git = \"{url}\", ref = \"{git_ref}\" }}\n"
                )
                .parse()
                .unwrap(),
                integrity: format!("sha256:{version}"),
            },
        );
    }

    /// The lock id of `two_commits_of_x`'s git package.
    const X: &str = "git+github.com/acme/x";

    fn two_commits_of_x(url: &str) -> InMemoryDependencyProvider {
        let mut provider = InMemoryDependencyProvider::new();
        provider.add_git_ref(url, "old", "c1");
        provider.add_git_ref(url, "new", "c2");
        provider.add_git_manifest(url, "c1", leaf_manifest("x", "0.1.0"));
        provider.add_git_manifest(url, "c2", leaf_manifest("x", "0.2.0"));
        add_release_taking_a_ref(&mut provider, "1.0.0", url, "old");
        add_release_taking_a_ref(&mut provider, "1.1.0", url, "new");
        provider
    }

    /// A lock entry pinning the registry package `id` at `version`.
    fn registry_pin(id: &str, version: &str, integrity: &str) -> LockedPackage {
        LockedPackage::registry(id.to_string(), version.to_string(), integrity.to_string())
    }

    /// A lock entry pinning the git package `id` at `version` and commit `sha`.
    fn git_pin(id: &str, version: &str, sha: &str) -> LockedPackage {
        ref_pin_of(id, version, sha, None)
    }

    /// A lock entry pinning the git package `id` at the commit `sha` that
    /// `git_ref` named.
    fn ref_pin(id: &str, version: &str, sha: &str, git_ref: &str) -> LockedPackage {
        ref_pin_of(id, version, sha, Some(git_ref))
    }

    fn ref_pin_of(id: &str, version: &str, sha: &str, git_ref: Option<&str>) -> LockedPackage {
        LockedPackage::new(
            id.to_string(),
            version.to_string(),
            LockedSource::Git(LockedGit {
                url: "https://github.com/acme/x".to_string(),
                commit: sha.to_string(),
                git_ref: git_ref.map(str::to_string),
                directory: None,
            }),
        )
    }

    fn commit_of(p: &LockedPackage) -> Option<&str> {
        p.git().map(|git| git.commit.as_str())
    }

    fn ref_of(p: &LockedPackage) -> Option<&str> {
        p.git().and_then(|git| git.git_ref.as_deref())
    }

    fn locked_version_of<'a>(locked: &'a [LockedPackage], id: &str) -> (&'a str, Option<&'a str>) {
        let p = locked.iter().find(|p| p.id == id).unwrap();
        (&p.version, commit_of(p))
    }

    #[test]
    fn releases_taking_different_refs_are_alternatives_not_a_conflict() {
        block_on(async {
            let url = "https://github.com/acme/x";
            let provider = two_commits_of_x(url);
            let manifest = root(r#""ns:a" = { version = "^1.0.0" }"#);
            let locked = resolve(&manifest, &provider).await.unwrap();
            assert_eq!(
                locked_version_of(&locked, "registry+https://wa.dev/ns:a").0,
                "1.1.0"
            );
            assert_eq!(locked_version_of(&locked, X), ("0.2.0", Some("c2")));
            let a = locked.iter().find(|p| p.id.ends_with("ns:a")).unwrap();
            assert_eq!(a.deps, [format!("{X}@0.2.0")]);
        });
    }

    #[test]
    fn a_ref_the_root_takes_selects_the_release_that_agrees() {
        block_on(async {
            let url = "https://github.com/acme/x";
            let provider = two_commits_of_x(url);
            let manifest = root(&format!(
                "\"ns:a\" = {{ version = \"^1.0.0\" }}\n\
                 \"lib:x\" = {{ git = \"{url}\", ref = \"old\" }}"
            ));
            let locked = resolve(&manifest, &provider).await.unwrap();
            assert_eq!(
                locked_version_of(&locked, "registry+https://wa.dev/ns:a").0,
                "1.0.0"
            );
            assert_eq!(locked_version_of(&locked, X), ("0.1.0", Some("c1")));

            // A lock pinning the release that takes `new` does not make `new`
            // and `old` agree.
            let pinned = [
                registry_pin("registry+https://wa.dev/ns:a", "1.1.0", "sha256:1.1.0"),
                git_pin(X, "0.1.0", "c1"),
            ];
            let locked = resolve_pinned(&manifest, &pinned, &provider).await.unwrap();
            assert_eq!(
                locked_version_of(&locked, "registry+https://wa.dev/ns:a").0,
                "1.0.0"
            );
            assert_eq!(locked_version_of(&locked, X), ("0.1.0", Some("c1")));
        });
    }

    #[test]
    fn a_pinned_resolution_keeps_every_pin() {
        block_on(async {
            let url = "https://github.com/acme/x";
            let provider = two_commits_of_x(url);
            // The lock took `x` at `new` when it named c1, which moved since.
            let pinned = [
                registry_pin("registry+https://wa.dev/ns:a", "1.1.0", "sha256:1.1.0"),
                ref_pin(X, "0.1.0", "c1", "new"),
            ];
            let manifest = root(r#""ns:a" = { version = "^1.0.0" }"#);
            let locked = resolve_pinned(&manifest, &pinned, &provider).await.unwrap();
            assert_eq!(
                locked_version_of(&locked, "registry+https://wa.dev/ns:a").0,
                "1.1.0"
            );
            assert_eq!(locked_version_of(&locked, X), ("0.1.0", Some("c1")));

            // A pin the manifest moved past is resolved again.
            let moved = root(r#""ns:a" = { version = "=1.0.0" }"#);
            let locked = resolve_pinned(&moved, &pinned, &provider).await.unwrap();
            assert_eq!(
                locked_version_of(&locked, "registry+https://wa.dev/ns:a").0,
                "1.0.0"
            );

            let pinned = [registry_pin(
                "registry+https://wa.dev/ns:a",
                "1.0.0",
                "sha256:1.0.0",
            )];
            let locked = resolve_pinned(&manifest, &pinned, &provider).await.unwrap();
            assert_eq!(
                locked_version_of(&locked, "registry+https://wa.dev/ns:a").0,
                "1.0.0"
            );

            // Two refs the root takes conflict however the lock pins them.
            let both = root(&format!(
                "\"lib:x\" = {{ git = \"{url}\", ref = \"old\" }}\n\
                 \"acme:x\" = {{ git = \"{url}\", ref = \"new\" }}"
            ));
            let pinned = [git_pin(X, "0.1.0", "c1")];
            let err = resolve_pinned(&both, &pinned, &provider).await.unwrap_err();
            assert!(matches!(err, ResolveError::GitPinConflict { .. }), "{err}");
        });
    }

    /// A pin a release the solver leaves out has moved past still holds.
    #[test]
    fn a_pin_only_an_unselected_release_moved_past_is_kept() {
        block_on(async {
            let mut provider = InMemoryDependencyProvider::new();
            for v in ["1.0.0", "1.1.0"] {
                provider.add_registry_package(
                    "https://wa.dev",
                    "ns:a",
                    Version::parse(v).unwrap(),
                    leaf_info("a", v, "sha256:a"),
                );
            }
            // b 1.0.0 takes only a 1.1, which b 1.1.0 does not ask for.
            for (v, a) in [("1.0.0", "^1.1.0"), ("1.1.0", "^1.0.0")] {
                provider.add_registry_package(
                    "https://wa.dev",
                    "ns:b",
                    Version::parse(v).unwrap(),
                    RegistryPackageInfo {
                        manifest: format!(
                            "[package]\nnamespace = \"acme\"\nname = \"b\"\nversion = \"{v}\"\n\n\
                             [registries]\ndefault = \"https://wa.dev\"\n\n\
                             [dependencies]\n\"ns:a\" = {{ version = \"{a}\" }}\n"
                        )
                        .parse()
                        .unwrap(),
                        integrity: "sha256:b".to_string(),
                    },
                );
            }
            let manifest = root(
                r#""ns:a" = { version = "^1.0.0" }
"ns:b" = { version = "^1.0.0" }"#,
            );
            let pinned = [registry_pin(
                "registry+https://wa.dev/ns:a",
                "1.0.0",
                "sha256:a",
            )];
            let locked = resolve_pinned(&manifest, &pinned, &provider).await.unwrap();
            assert_eq!(
                locked_version_of(&locked, "registry+https://wa.dev/ns:a").0,
                "1.0.0"
            );
            assert_eq!(
                locked_version_of(&locked, "registry+https://wa.dev/ns:b").0,
                "1.1.0"
            );
        });
    }

    #[test]
    fn a_pinned_release_the_registry_no_longer_serves_yields_to_one_it_does() {
        block_on(async {
            let mut provider = InMemoryDependencyProvider::new();
            provider.add_registry_package(
                "https://wa.dev",
                "ns:a",
                Version::parse("1.1.0").unwrap(),
                leaf_info("a", "1.1.0", "sha256:a"),
            );
            let manifest = root(r#""ns:a" = { version = "^1.0.0" }"#);
            let pinned = [registry_pin(
                "registry+https://wa.dev/ns:a",
                "1.0.0",
                "sha256:a",
            )];
            let locked = resolve_pinned(&manifest, &pinned, &provider).await.unwrap();
            assert_eq!(
                locked_version_of(&locked, "registry+https://wa.dev/ns:a").0,
                "1.1.0"
            );
        });
    }

    /// A git package at `url` with a tag per `(version, sha, manifest)`.
    fn tagged_repository(url: &str, tags: &[(&str, &str, Manifest)]) -> InMemoryDependencyProvider {
        let mut provider = InMemoryDependencyProvider::new();
        for (version, sha, manifest) in tags {
            provider.add_git_tag(
                url,
                GitTagInfo {
                    version: Version::parse(version).unwrap(),
                    sha: (*sha).to_string(),
                },
            );
            provider.add_git_manifest(url, *sha, manifest.clone());
        }
        provider
    }

    #[test]
    fn a_ref_pin_is_no_release_pin() {
        block_on(async {
            let url = "https://github.com/acme/x";
            let mut provider =
                tagged_repository(url, &[("1.0.0", "tag", leaf_manifest("x", "1.0.0"))]);
            provider.add_git_manifest(url, "branch", leaf_manifest("x", "1.0.0"));
            let manifest = root(&format!(
                r#""lib:x" = {{ git = "{url}", version = "=1.0.0" }}"#
            ));
            let pinned = [ref_pin(X, "1.0.0", "branch", "main")];
            let locked = resolve_pinned(&manifest, &pinned, &provider).await.unwrap();
            let x = locked.iter().find(|p| p.id == X).unwrap();
            assert_eq!((commit_of(x), ref_of(x)), (Some("tag"), None));
        });
    }

    #[test]
    fn an_unusable_release_leaves_the_others_to_the_solver() {
        block_on(async {
            let url = "https://github.com/acme/x";
            let broken = manifest_with_deps("x", r#""lib:gone" = { path = "../gone" }"#);
            let provider = tagged_repository(
                url,
                &[
                    ("1.0.0", "c1", leaf_manifest("x", "1.0.0")),
                    ("1.1.0", "c2", broken),
                ],
            );
            let manifest = root(&format!(
                r#""lib:x" = {{ git = "{url}", version = "^1.0.0" }}"#
            ));
            let locked = resolve(&manifest, &provider).await.unwrap();
            assert_eq!(locked_version_of(&locked, X), ("1.0.0", Some("c1")));

            // With no usable release left, the failure is what is reported.
            let only = root(&format!(
                r#""lib:x" = {{ git = "{url}", version = "^1.1.0" }}"#
            ));
            let err = resolve(&only, &provider).await.unwrap_err().to_string();
            assert!(err.contains("gone"), "{err}");
        });
    }

    // What only a release reaches fails that release, not the resolution: a
    // ref it declares that no longer resolves, whether the release is
    // otherwise usable or not.
    #[test]
    fn a_ref_only_a_release_declares_fails_that_release_alone() {
        block_on(async {
            let url = "https://github.com/acme/x";
            let missing = r#""lib:lost" = { git = "https://github.com/acme/lost", ref = "main" }"#;
            for broken in [
                manifest_with_deps("x", missing),
                manifest_with_deps(
                    "x",
                    &format!("{missing}\n\"lib:gone\" = {{ path = \"../gone\" }}"),
                ),
            ] {
                let provider = tagged_repository(
                    url,
                    &[
                        ("1.0.0", "c1", leaf_manifest("x", "1.0.0")),
                        ("1.1.0", "c2", broken),
                    ],
                );
                let manifest = root(&format!(
                    r#""lib:x" = {{ git = "{url}", version = "^1.0.0" }}"#
                ));
                let locked = resolve(&manifest, &provider).await.unwrap();
                assert_eq!(locked_version_of(&locked, X), ("1.0.0", Some("c1")));
            }
        });
    }

    #[test]
    fn a_tags_build_metadata_is_what_the_lock_records() {
        block_on(async {
            let url = "https://github.com/acme/x";
            let provider = tagged_repository(
                url,
                &[("1.2.3+vendor.1", "c1", leaf_manifest("x", "1.2.3"))],
            );
            let manifest = root(&format!(
                r#""lib:x" = {{ git = "{url}", version = "^1.2.0" }}"#
            ));
            let locked = resolve(&manifest, &provider).await.unwrap();
            assert_eq!(
                locked_version_of(&locked, X),
                ("1.2.3+vendor.1", Some("c1"))
            );
        });
    }

    #[test]
    fn a_ref_never_meets_a_tag_spelled_like_it() {
        block_on(async {
            let url = "https://github.com/acme/x";
            // A tag whose build metadata spells what a ref at `a1` could.
            let mut provider =
                tagged_repository(url, &[("1.2.3+a1.0", "b1", leaf_manifest("x", "1.2.3"))]);
            provider.add_git_ref(url, "main", "a1");
            provider.add_git_manifest(url, "a1", leaf_manifest("x", "1.2.3"));
            provider.add_registry_package(
                "https://wa.dev",
                "ns:a",
                Version::parse("1.0.0").unwrap(),
                RegistryPackageInfo {
                    manifest: format!(
                        "[package]\nnamespace = \"ns\"\nname = \"a\"\nversion = \"1.0.0\"\n\n\
                         [dependencies]\n\"lib:x\" = {{ git = \"{url}\", version = \"^1.2.3\" }}\n"
                    )
                    .parse()
                    .unwrap(),
                    integrity: "sha256:a".to_string(),
                },
            );
            let manifest = root(&format!(
                "\"ns:a\" = {{ version = \"^1.0.0\" }}\n\
                 \"lib:x\" = {{ git = \"{url}\", ref = \"main\" }}"
            ));
            let err = resolve(&manifest, &provider).await.unwrap_err();
            assert!(matches!(err, ResolveError::NoSolution { .. }), "{err}");
        });
    }

    #[test]
    fn a_locked_commit_no_build_identifier_spells_is_an_error() {
        block_on(async {
            let url = "https://github.com/acme/x";
            let mut provider = InMemoryDependencyProvider::new();
            provider.add_git_ref(url, "main", "c1");
            provider.add_git_manifest(url, "c1", leaf_manifest("x", "1.0.0"));
            let manifest = root(&format!(r#""lib:x" = {{ git = "{url}", ref = "main" }}"#));
            let pinned = [ref_pin(X, "1.0.0", "bad sha", "main")];
            let err = resolve_pinned(&manifest, &pinned, &provider)
                .await
                .unwrap_err();
            assert!(err.to_string().contains("bad sha"), "{err}");
        });
    }

    #[test]
    fn resolves_version_pinned_git_dep() {
        block_on(async {
            let manifest: Manifest = r#"
[package]
namespace = "acme"
name = "app"
version = "0.1.0"

[dependencies]
"user:router" = { git = "https://github.com/user/router.git", version = "^1.0.0" }
"#
            .parse()
            .unwrap();
            let mut provider = InMemoryDependencyProvider::new();
            for (v, sha) in [
                ("1.0.0", "aaaa1111"),
                ("1.2.0", "bbbb2222"),
                ("2.0.0", "cccc3333"),
            ] {
                provider.add_git_tag(
                    "https://github.com/user/router.git",
                    GitTagInfo {
                        version: Version::parse(v).unwrap(),
                        sha: sha.to_string(),
                    },
                );
            }
            // `PubGrub` explores in-range versions, so both ^1 tags carry a manifest.
            provider.add_git_manifest(
                "https://github.com/user/router.git",
                "aaaa1111",
                leaf_manifest("router", "1.0.0"),
            );
            provider.add_git_manifest(
                "https://github.com/user/router.git",
                "bbbb2222",
                leaf_manifest("router", "1.2.0"),
            );

            let locked = resolve(&manifest, &provider).await.unwrap();
            assert_eq!(locked.len(), 1, "{locked:?}");
            let p = &locked[0];
            assert_eq!(p.id, "git+github.com/user/router");
            assert_eq!(
                p.git().map(|git| git.url.as_str()),
                Some("https://github.com/user/router.git")
            );
            assert_eq!(p.version, "1.2.0");
            assert_eq!(commit_of(p), Some("bbbb2222"));
        });
    }

    // A lock keeps the commit a ref resolved to only while the manifest
    // declares that ref: a changed ref, a commit spelled out included, takes
    // the commit it names, and a pin that records no ref holds for none.
    #[test]
    fn a_ref_pin_holds_only_for_the_ref_that_made_it() {
        block_on(async {
            let url = "https://github.com/acme/x";
            let mut provider = InMemoryDependencyProvider::new();
            for (git_ref, sha) in [("main", "b1"), ("dev", "c1"), ("d1", "d1")] {
                provider.add_git_ref(url, git_ref, sha);
            }
            for sha in ["a1", "b1", "c1", "d1"] {
                provider.add_git_manifest(url, sha, leaf_manifest("x", "1.0.0"));
            }
            for (declared, pinned, sha) in [
                ("main", ref_pin(X, "1.0.0", "a1", "main"), "a1"),
                ("dev", ref_pin(X, "1.0.0", "a1", "main"), "c1"),
                ("d1", ref_pin(X, "1.0.0", "a1", "main"), "d1"),
                ("main", git_pin(X, "1.0.0", "a1"), "b1"),
            ] {
                let manifest = root(&format!(
                    r#""lib:x" = {{ git = "{url}", ref = "{declared}" }}"#
                ));
                let locked = resolve_pinned(&manifest, std::slice::from_ref(&pinned), &provider)
                    .await
                    .unwrap();
                let x = locked.iter().find(|p| p.id == X).unwrap();
                assert_eq!(
                    (commit_of(x), ref_of(x)),
                    (Some(sha), Some(declared)),
                    "{declared} over a pin made by {:?}",
                    ref_of(&pinned)
                );
            }
        });
    }

    #[test]
    fn resolves_ref_pinned_git_dep_using_package_version() {
        block_on(async {
            let manifest: Manifest = r#"
[package]
namespace = "acme"
name = "app"
version = "0.1.0"

[dependencies]
"user:router" = { git = "https://github.com/user/router.git", ref = "main" }
"#
            .parse()
            .unwrap();
            let mut provider = InMemoryDependencyProvider::new();
            provider.add_git_ref("https://github.com/user/router.git", "main", "deadbeef1234");
            provider.add_git_manifest(
                "https://github.com/user/router.git",
                "deadbeef1234",
                leaf_manifest("router", "0.3.1"),
            );

            let locked = resolve(&manifest, &provider).await.unwrap();
            assert_eq!(locked.len(), 1, "{locked:?}");
            assert_eq!(locked[0].version, "0.3.1");
            assert_eq!(commit_of(&locked[0]), Some("deadbeef1234"));
        });
    }

    // A ref selects a package by the version its commit declares, so a commit
    // declaring no package is no candidate: it has no version to lock.
    #[test]
    fn a_ref_to_a_commit_declaring_no_package_is_an_error() {
        block_on(async {
            let manifest = root(
                r#""user:router" = { git = "https://github.com/user/router.git", ref = "main" }"#,
            );
            let mut provider = InMemoryDependencyProvider::new();
            provider.add_git_ref("https://github.com/user/router.git", "main", "deadbeef1234");
            provider.add_git_manifest(
                "https://github.com/user/router.git",
                "deadbeef1234",
                "".parse().unwrap(),
            );

            let err = resolve(&manifest, &provider).await.unwrap_err();
            assert!(err.to_string().contains("declares no [package]"), "{err}");
        });
    }

    #[test]
    fn git_dep_transitive_registry_dep_is_locked() {
        block_on(async {
            let manifest: Manifest = r#"
[package]
namespace = "acme"
name = "app"
version = "0.1.0"

[dependencies]
"user:router" = { git = "https://github.com/user/router.git", ref = "main" }
"#
            .parse()
            .unwrap();
            let router: Manifest = r#"
[package]
namespace = "acme"
name = "router"
version = "1.0.0"

[registries]
default = "https://wa.dev"

[dependencies]
"ns:dep" = { version = "^1.0.0" }
"#
            .parse()
            .unwrap();
            let mut provider = InMemoryDependencyProvider::new();
            provider.add_git_ref("https://github.com/user/router.git", "main", "abc12345");
            provider.add_git_manifest("https://github.com/user/router.git", "abc12345", router);
            provider.add_registry_package(
                "https://wa.dev",
                "ns:dep",
                Version::parse("1.0.0").unwrap(),
                leaf_info("dep", "1.0.0", "sha256:d"),
            );

            let locked = resolve(&manifest, &provider).await.unwrap();
            assert_eq!(locked.len(), 2, "{locked:?}");
            let git = locked
                .iter()
                .find(|p| p.id.starts_with("git+"))
                .expect("git pkg");
            assert_eq!(git.deps, vec!["registry+https://wa.dev/ns:dep@1.0.0"]);
        });
    }

    fn manifest_with_deps(name: &str, deps_toml: &str) -> Manifest {
        format!(
            "[package]\nnamespace = \"acme\"\nname = \"{name}\"\nversion = \"1.0.0\"\n\n\
             [registries]\ndefault = \"https://wa.dev\"\n\n[dependencies]\n{deps_toml}\n"
        )
        .parse()
        .unwrap()
    }

    const MONOREPO: &str = "https://github.com/acme/monorepo.git";

    /// `acme:router` in `packages/router` of [`MONOREPO`] at `main`, whose
    /// manifest holds `router_deps`.
    fn monorepo_provider(router_deps: &str) -> InMemoryDependencyProvider {
        let mut provider = InMemoryDependencyProvider::new();
        provider.add_git_ref(MONOREPO, "main", "abc12345");
        provider.add_git_manifest_in(
            MONOREPO,
            "abc12345",
            Some("packages/router"),
            manifest_with_deps("router", router_deps),
        );
        provider
    }

    fn monorepo_root() -> Manifest {
        root(&format!(
            r#""acme:router" = {{ git = "{MONOREPO}", ref = "main", directory = "packages/router" }}"#
        ))
    }

    #[test]
    fn git_dep_path_dep_is_read_from_the_same_commit() {
        block_on(async {
            let mut provider = monorepo_provider(r#""acme:shared" = { path = "../shared" }"#);
            provider.add_git_manifest_in(
                MONOREPO,
                "abc12345",
                Some("packages/shared"),
                manifest_with_deps("shared", r#""ns:dep" = { version = "^1.0.0" }"#),
            );
            provider.add_registry_package(
                "https://wa.dev",
                "ns:dep",
                Version::parse("1.0.0").unwrap(),
                leaf_info("dep", "1.0.0", "sha256:d"),
            );

            let locked = resolve(&monorepo_root(), &provider).await.unwrap();
            let git = locked
                .iter()
                .find(|p| p.id.starts_with("git+"))
                .expect("git pkg");
            assert_eq!(git.deps, vec!["registry+https://wa.dev/ns:dep@1.0.0"]);
        });
    }

    #[test]
    fn git_dep_single_file_path_dep_has_no_manifest() {
        block_on(async {
            let provider = monorepo_provider(r#""lib:util" = { path = "../util.wado" }"#);
            let locked = resolve(&monorepo_root(), &provider).await.unwrap();
            assert_eq!(locked.len(), 1, "{locked:?}");
        });
    }

    #[test]
    fn latest_takes_the_newest_release_across_majors() {
        block_on(async {
            let mut provider = InMemoryDependencyProvider::new();
            for version in ["1.4.0", "2.1.0", "3.0.0-rc.1"] {
                provider.add_registry_package(
                    "https://wa.dev",
                    "ns:dep",
                    Version::parse(version).unwrap(),
                    leaf_info("dep", version, "sha256:d"),
                );
            }
            let locked = resolve(&root(r#""ns:dep" = { version = "latest" }"#), &provider)
                .await
                .unwrap();
            assert_eq!(locked[0].version, "2.1.0");
        });
    }

    #[test]
    fn roots_resolved_together_share_one_version() {
        block_on(async {
            let mut provider = InMemoryDependencyProvider::new();
            for version in ["1.0.0", "1.1.0", "1.2.0"] {
                provider.add_registry_package(
                    "https://wa.dev",
                    "ns:dep",
                    Version::parse(version).unwrap(),
                    leaf_info("dep", version, "sha256:d"),
                );
            }
            let a = root(r#""ns:dep" = { version = "^1.0.0" }"#);
            let b = root(r#""ns:dep" = { version = "~1.1.0" }"#);
            let locked = resolve_together(&[(&a, "a"), (&b, "b")], &[], &provider)
                .await
                .unwrap();
            assert_eq!(locked.len(), 1, "{locked:?}");
            assert_eq!(locked[0].version, "1.1.0");
        });
    }

    #[test]
    fn a_root_reads_its_path_deps_from_its_own_directory() {
        block_on(async {
            let mut provider = InMemoryDependencyProvider::new();
            provider.add_path_manifest("shared", leaf_manifest("shared", "0.1.0"));
            let a = root(r#""acme:shared" = { path = "../shared" }"#);
            let locked = resolve_together(&[(&a, "a")], &[], &provider)
                .await
                .unwrap();
            assert!(locked.is_empty(), "{locked:?}");
        });
    }

    #[test]
    fn registry_dep_path_dep_is_inside_its_component() {
        block_on(async {
            let mut provider = InMemoryDependencyProvider::new();
            provider.add_registry_package(
                "https://wa.dev",
                "ns:dep",
                Version::parse("1.0.0").unwrap(),
                RegistryPackageInfo {
                    manifest: manifest_with_deps("dep", r#""lib:util" = { path = "../util" }"#),
                    integrity: "sha256:d".to_string(),
                },
            );
            let locked = resolve(&root(r#""ns:dep" = { version = "^1.0.0" }"#), &provider)
                .await
                .unwrap();
            assert_eq!(locked.len(), 1, "{locked:?}");
        });
    }

    #[test]
    fn unsatisfiable_git_version_has_no_solution() {
        block_on(async {
            let manifest: Manifest = r#"
[package]
namespace = "acme"
name = "app"
version = "0.1.0"

[dependencies]
"user:router" = { git = "https://github.com/user/router.git", version = "^2.0.0" }
"#
            .parse()
            .unwrap();
            let mut provider = InMemoryDependencyProvider::new();
            provider.add_git_tag(
                "https://github.com/user/router.git",
                GitTagInfo {
                    version: Version::parse("1.0.0").unwrap(),
                    sha: "aaaa1111".to_string(),
                },
            );
            let err = resolve(&manifest, &provider).await.unwrap_err();
            assert_matches!(err, ResolveError::NoSolution { .. });
        });
    }
}
