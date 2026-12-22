//! Reading the workspace off disk: the governing `wado.toml`, `wado.lock`, and
//! what the warm `~/wado` cache holds.
//!
//! [`wado_manifest`] says where a dependency *belongs*; opening a file to find
//! out what is there happens here, inside the host a browser never runs.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
use wado_path_pattern::WadoPath;
use wado_path_pattern::wado_path;

use wado_manifest::dependency::{
    RegistryComponentNeed, admits, git_lock_id, git_pins, registry_component_needs_locked,
    registry_lock_id,
};
use wado_manifest::workspace::{MANIFEST_FILENAME, WORKSPACE_FILENAME, workspace_governs};
use wado_manifest::{
    DependencySource, DevDependencies, GitPin, LOCK_FILENAME, LockFile, LockedPackage, Manifest,
    ManifestError, PinKey, read_workspace_members, registry_url,
};

use crate::host::{is_absent, prefetch};

/// What a resolution reads a package's own files through: its `wado.toml`, its
/// `wado.lock`, and the `wado-workspace.toml` governing it. A caller keying an
/// outcome on what it read records each file here, as the bytes the
/// resolution then parses, and each one looked for and not found.
pub trait PackageFiles: Sync {
    /// The text of the file at `path`, folded as text.
    ///
    /// # Errors
    ///
    /// Whatever reading the file fails with.
    fn read(&self, path: &Path) -> io::Result<String>;

    /// The text of the file at `path`, `None` where no file is. Presence is
    /// what the read found, so it is recorded with the bytes.
    fn find(&self, path: &Path) -> Option<io::Result<String>> {
        match self.read(path) {
            Err(e) if is_absent(&e) => None,
            read => Some(read),
        }
    }
}

/// The files as the disk holds them, recorded nowhere.
pub struct Disk;

impl PackageFiles for Disk {
    fn read(&self, path: &Path) -> io::Result<String> {
        std::fs::read_to_string(absolute(path))
    }
}

/// The nearest ancestor of `start` (inclusive) that contains a `wado.toml`,
/// short of a `wado-workspace.toml`: a workspace is not a package, and a file
/// under one that no package holds belongs to none. `start` may name a file or
/// a directory.
///
/// Absolutized first, so **the result is always absolute** — a caller
/// re-anchoring other paths against it must express those in the same frame.
#[must_use]
pub fn nearest_manifest_dir(start: &Path, files: &dyn PackageFiles) -> Option<PathBuf> {
    let mut dir = absolutize(start);
    loop {
        if files.find(&dir.join(MANIFEST_FILENAME)).is_some() {
            return Some(dir);
        }
        if files.find(&dir.join(WORKSPACE_FILENAME)).is_some() || !dir.pop() {
            return None;
        }
    }
}

#[must_use]
pub fn absolutize(p: &Path) -> PathBuf {
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(p))
            .unwrap_or_else(|_| p.to_path_buf())
    }
}

/// `path` absolute, with `.` and `..` folded out as [`normalize_path`] does,
/// so two paths spelled independently can be expressed against each other.
/// The empty path is the working directory, as `Path::parent` leaves it.
#[must_use]
pub fn absolute(path: &Path) -> PathBuf {
    let path = if path.as_os_str().is_empty() {
        Path::new(".")
    } else {
        path
    };
    normalize_path(&std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf()))
}

/// [`absolute`] of `path`, where something is there to read.
///
/// # Errors
///
/// Nothing is at the folded path, or it cannot be read.
pub fn absolute_existing(path: &Path) -> io::Result<PathBuf> {
    let folded = absolute(path);
    std::fs::metadata(&folded)?;
    Ok(folded)
}

/// Whether the file `path` names, once every symlink is followed, lies under
/// `root`'s. A write follows symlinks, so this alone says whether an edit of
/// `path` stays in the package at `root`: folding the text, as [`absolute`]
/// does, cannot. A file not yet on disk, an unsaved buffer's, is created in its
/// directory, so that is what is resolved; a symlink to nothing creates the
/// file it names, so that file is.
///
/// # Errors
///
/// `root`, or the file's directory, cannot be resolved: nothing is there, a
/// chain of links runs in a cycle, or the host has no filesystem.
#[expect(
    clippy::disallowed_methods,
    reason = "a write follows symlinks, so its bound must too"
)]
pub fn resolves_within(root: &Path, path: &Path) -> io::Result<bool> {
    Ok(write_target(path)?.starts_with(std::fs::canonicalize(root)?))
}

/// The file a write to `path` lands in, every symlink followed, as
/// [`resolves_within`] resolves it.
///
/// # Errors
///
/// As [`resolves_within`]'s.
#[expect(
    clippy::disallowed_methods,
    reason = "a write follows symlinks, so its target must be found the same way"
)]
pub fn write_target(path: &Path) -> io::Result<PathBuf> {
    let dir = path.parent().unwrap_or(Path::new("."));
    match std::fs::canonicalize(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => match std::fs::read_link(path) {
            Ok(target) => write_target(&dir.join(target)),
            Err(_) => Ok(std::fs::canonicalize(dir)?.join(path.file_name().unwrap_or_default())),
        },
        resolved => resolved,
    }
}

/// Fold `.` and `..` out of `path` without touching the filesystem. A `..` at
/// the root, or leading a relative path, has nothing to pop and is kept.
#[must_use]
pub fn normalize_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                // `PathBuf::pop` would remove a `..` this loop just pushed,
                // turning `../../pkg` into `pkg`. Above the root, `/..` is `/`.
                match out.components().next_back() {
                    Some(Component::Normal(_)) => {
                        out.pop();
                    }
                    Some(Component::RootDir | Component::Prefix(_)) => {}
                    Some(Component::CurDir | Component::ParentDir) | None => {
                        out.push(component);
                    }
                }
            }
            Component::Prefix(_) | Component::RootDir | Component::Normal(_) => {
                out.push(component);
            }
        }
    }
    out
}

/// `target` relative to the directory `base`: `..` for each level `target`
/// sits above it, and `.` for `base` itself. Where `target` has a root `base`
/// lacks (another drive, or `base` relative), no relative path exists, and
/// `target` is returned rooted. Both are host paths, read through
/// [`WadoPath::of_host`].
///
/// A relative `target` is read from the working directory alone, so `base`
/// must be relative too and climb no higher than `target`: past that, the
/// relative path would need the names of the directories it climbed out of.
#[must_use]
pub fn relative_path(base: &Path, target: &Path) -> String {
    let folded = |path: &Path| {
        WadoPath::of_host(path).unwrap_or_else(|reason| panic!("{}: {reason}", path.display()))
    };
    let (base_path, target_path) = (folded(base), folded(target));
    target_path
        .relative_to(&base_path)
        .unwrap_or_else(|| {
            assert!(
                wado_path::is_rooted(target_path.as_str()),
                "a relative target needs a base no higher than itself: {} from {}",
                target.display(),
                base.display()
            );
            target_path
        })
        .into_string()
}

/// A relative `path` with `/` between its segments on every OS, as a module's
/// name spells it.
#[must_use]
pub fn slash_separated(path: &Path) -> String {
    let segments: Vec<_> = path.iter().map(|s| s.to_string_lossy()).collect();
    segments.join("/")
}

/// Parse a member's `wado.toml`, applying `[workspace.package]` inheritance when
/// `member_dir` belongs to a workspace; otherwise parse it standalone.
///
/// # Errors
/// Propagates TOML, inheritance, and validation errors for the merged member,
/// and refuses a `wado.toml` sharing its directory with a `wado-workspace.toml`.
pub fn resolve_member_manifest(
    member_dir: &Path,
    member_content: &str,
    files: &dyn PackageFiles,
) -> Result<Manifest, ManifestError> {
    if files.find(&member_dir.join(WORKSPACE_FILENAME)).is_some() {
        return Err(ManifestError::PackageInWorkspace);
    }
    match governing_workspace(member_dir, files) {
        Some((_, workspace)) => wado_manifest::resolve_member(member_content, &workspace?),
        None => member_content.parse(),
    }
}

/// The workspace governing the package at `member_dir` — its directory and
/// `wado-workspace.toml` contents — if `members` names `member_dir`. Only the
/// nearest workspace file above is asked. One that cannot be read, or whose
/// `members` cannot, governs everything under it, so the member's parse
/// reports what is wrong with it.
#[must_use]
pub fn governing_workspace(
    member_dir: &Path,
    files: &dyn PackageFiles,
) -> Option<(PathBuf, Result<String, ManifestError>)> {
    let member_dir = absolute(member_dir);
    let (dir, content) = nearest_workspace(&member_dir, files)?;
    let governs = content.as_ref().map_or(true, |content| {
        read_workspace_members(content)
            .is_none_or(|members| workspace_governs(&dir, &members, &member_dir))
    });
    governs.then_some((dir, content))
}

/// The nearest `wado-workspace.toml` strictly above `dir`, whether or not its
/// `members` names `dir`: its directory, and its contents or why they cannot
/// be read.
#[must_use]
pub fn nearest_workspace(
    dir: &Path,
    files: &dyn PackageFiles,
) -> Option<(PathBuf, Result<String, ManifestError>)> {
    dir.ancestors().skip(1).find_map(|root| {
        let path = root.join(WORKSPACE_FILENAME);
        let content = files.find(&path)?.map_err(|e| ManifestError::Unreadable {
            path: path.display().to_string(),
            reason: e.to_string(),
        });
        Some((root.to_path_buf(), content))
    })
}

/// The file that satisfies one `[dependencies]` entry.
#[derive(Debug, PartialEq, Eq)]
pub enum DependencyEntry {
    /// A source dependency (`path` / `git`): the absolute path of its entry
    /// `.wado` module, compiled into the consuming component.
    Source(PathBuf),
    /// A registry dependency: the absolute path of the prebuilt component in
    /// the warm cache, imported across the Component Model boundary.
    Component(PathBuf),
}

/// Where one `[dependencies]` entry is on disk, before its entry module is
/// looked up: a package `wado tool` runs need not declare one.
#[derive(Debug)]
pub enum DependencyLocation<'m> {
    /// A source dependency (`path` / `git`), which [`SourceDir::open`] reads.
    Package(SourceDir<'m>),
    /// A registry dependency: the prebuilt component in the warm cache.
    Component(PathBuf),
}

/// Where a source dependency is: its package directory, or the file a path
/// names. Its package is reached only through [`Self::open`], which checks it
/// is the one its key names.
#[derive(Debug)]
pub struct SourceDir<'m> {
    key: String,
    path: PathBuf,
    source: &'m DependencySource,
}

impl SourceDir<'_> {
    /// The package here, which must be the one the key names.
    ///
    /// # Errors
    ///
    /// The package cannot be read, or is not the one the key names.
    pub fn open(&self, files: &dyn PackageFiles) -> Result<SourcePackage, String> {
        keyed_package(&self.key, Some(self.source), &self.path, files)
    }
}

/// A source dependency's package, checked against the key naming it.
#[derive(Debug)]
pub enum SourcePackage {
    /// A path naming a single file, a package of its own with no manifest.
    File(PathBuf),
    /// A package directory and its manifest, inheritance applied.
    Package {
        root: PathBuf,
        manifest: Box<Manifest>,
    },
}

impl SourcePackage {
    /// Its entry module: the file itself, or the package's `[package].lib`.
    ///
    /// # Errors
    ///
    /// The package declares no `[package].lib`.
    pub fn lib_entry(self) -> Result<PathBuf, String> {
        match self {
            Self::File(path) => Ok(path),
            Self::Package { root, manifest } => manifest
                .package
                .as_ref()
                .and_then(|p| p.lib.as_ref())
                .map(|lib| root.join(lib))
                .ok_or_else(|| {
                    format!(
                        "{} declares no [package].lib entry",
                        root.join(MANIFEST_FILENAME).display()
                    )
                }),
        }
    }
}

/// Resolve every dependency of `manifest` a build importing what `dev` says
/// imports against the disk, offline, pinned by `lock`, the lock of the
/// build's root package.
///
/// `Err` carries a reason phrased for the `use` site. `workspace` entries resolve
/// through the workspace itself and are absent.
#[must_use]
pub fn resolve_all(
    manifest: &Manifest,
    dev: DevDependencies,
    manifest_dir: &Path,
    lock: &RootLock,
    files: &dyn PackageFiles,
) -> Vec<(String, Result<DependencyEntry, String>)> {
    locate_all(manifest, dev, manifest_dir, lock)
        .into_iter()
        .map(|(name, location)| {
            let entry = location.and_then(|location| match location {
                DependencyLocation::Package(dir) => dir
                    .open(files)
                    .and_then(SourcePackage::lib_entry)
                    .map(DependencyEntry::Source),
                DependencyLocation::Component(path) => Ok(DependencyEntry::Component(path)),
            });
            (name, entry)
        })
        .collect()
}

/// Where each dependency [`resolve_all`] resolves is on disk, offline, pinned
/// by `lock`.
#[must_use]
pub fn locate_all<'m>(
    manifest: &'m Manifest,
    dev: DevDependencies,
    manifest_dir: &Path,
    lock: &RootLock,
) -> Vec<(String, Result<DependencyLocation<'m>, String>)> {
    let git = lock.git_pins();
    let root = cache_root();

    let mut out: Vec<(String, Result<DependencyLocation<'m>, String>)> = manifest
        .imported(dev)
        .filter_map(|(name, dep)| {
            let path = match &dep.source {
                DependencySource::Path { path, .. } => Ok(manifest_dir.join(path)),
                DependencySource::Git { url, directory, .. } => {
                    git.as_ref().map_err(Clone::clone).and_then(|git| {
                        if let Some(pin) = git.get(&git_lock_id(url, directory.as_deref()))
                            && !admits(&dep.source, pin)
                        {
                            return Err(format!(
                                "the `wado.lock` pin of {name:?}, {}, no longer meets \
                                 its declaration; a build pins it again",
                                pin.version
                            ));
                        }
                        git_dependency_dir(git, name, url, directory.as_deref(), root.as_deref())
                    })
                }
                DependencySource::Registry { .. } => return None,
                DependencySource::Workspace => return None,
            };
            let location = path.map(|path| {
                DependencyLocation::Package(SourceDir {
                    key: name.clone(),
                    path,
                    source: &dep.source,
                })
            });
            Some((name.clone(), location))
        })
        .collect();

    let mut cold = Vec::new();
    out.extend(
        take_needs(lock, registry_component_needs(manifest, dev, lock))
            .into_iter()
            .map(|need| match need {
                Ok(need) if need.cache_path.is_file() => (
                    need.name,
                    Ok(DependencyLocation::Component(need.cache_path)),
                ),
                Ok(need) => {
                    let entry = Err(format!(
                        "{:?} is not cached; run `wado fetch`",
                        need.coordinate
                    ));
                    let name = need.name.clone();
                    cold.push(need);
                    (name, entry)
                }
                Err((name, reason)) => (name, Err(reason)),
            }),
    );
    // Pinned but cold: a host that can reach the network warms these in the
    // background, so the next request resolves them without this one waiting.
    prefetch::request(cold);
    out
}

/// Every registry dependency a build importing what `dev` says imports, with
/// its lock-pinned version and cache path, present or not, pinned by `lock`.
/// Shared so the LSP index and the CLI fetch agree.
#[must_use]
pub fn registry_component_needs(
    manifest: &Manifest,
    dev: DevDependencies,
    lock: &RootLock,
) -> Vec<Result<RegistryComponentNeed, (String, String)>> {
    match pinned_registry_versions(manifest, dev, lock) {
        Ok(pins) => registry_component_needs_locked(manifest, dev, &pins, cache_root().as_deref()),
        Err(reason) => manifest
            .imported(dev)
            .filter(|(_, dep)| matches!(dep.source, DependencySource::Registry { .. }))
            .map(|(name, _)| Err((name.clone(), reason.clone())))
            .collect(),
    }
}

/// `needs`, each pin taken by the build, which uses them as they are: a later
/// resolution keeps that version, and the lock records it. Where another
/// build of the run took another pin of one since they were read, none is
/// taken, and each is unresolved with the reason.
#[must_use]
pub fn take_needs(
    lock: &RootLock,
    needs: Vec<Result<RegistryComponentNeed, (String, String)>>,
) -> Vec<Result<RegistryComponentNeed, (String, String)>> {
    let pins = needs
        .iter()
        .flatten()
        .map(|need| need.pin.clone())
        .collect();
    let Err(conflict) = lock.take(pins) else {
        return needs;
    };
    needs
        .into_iter()
        .map(|need| need.and_then(|need| Err((need.name, conflict.clone()))))
        .collect()
}

/// The pin, by lock id, of each registry dependency of `manifest` a build
/// importing what `dev` says imports: what the build took before or the lock
/// pins. Reading them takes none: a resolution
/// of the whole graph may still select another version.
///
/// # Errors
///
/// The reason the lock cannot be read.
fn pinned_registry_versions(
    manifest: &Manifest,
    dev: DevDependencies,
    lock: &RootLock,
) -> Result<BTreeMap<String, LockedPackage>, String> {
    lock.get()?;
    Ok(admitted_registry_pins(manifest, dev, &lock.pinned()))
}

/// The registry dependencies of `manifest` a build importing what `dev` says
/// imports, by lock id: the declaration of each key naming it. Two aliases of
/// one package take one version, which each one's requirement admits.
fn registry_deps_by_id(
    manifest: &Manifest,
    dev: DevDependencies,
) -> BTreeMap<String, Vec<&DependencySource>> {
    let mut by_id: BTreeMap<String, Vec<&DependencySource>> = BTreeMap::new();
    for (_, dep) in manifest.imported(dev) {
        let DependencySource::Registry {
            registry, package, ..
        } = &dep.source
        else {
            continue;
        };
        let Some(url) = registry_url(&manifest.registries, registry.as_deref()) else {
            continue;
        };
        by_id
            .entry(registry_lock_id(url, package))
            .or_default()
            .push(&dep.source);
    }
    by_id
}

/// The pin among `pinned` of each registry dependency of `manifest` that the
/// manifest still admits, under every key naming it: a pin the manifest has
/// moved past pins nothing.
fn admitted_registry_pins(
    manifest: &Manifest,
    dev: DevDependencies,
    pinned: &[LockedPackage],
) -> BTreeMap<String, LockedPackage> {
    registry_deps_by_id(manifest, dev)
        .into_iter()
        .filter_map(|(id, sources)| {
            let pin = pinned.iter().find(|p| p.id == id)?;
            sources
                .iter()
                .all(|source| admits(source, pin))
                .then(|| (id, pin.clone()))
        })
        .collect()
}

/// The package directory of a git dependency, from `wado.lock` + the warm
/// worktree cache under `cache_root`: `directory` in the worktree, once its
/// submodules are checked out.
fn git_dependency_dir(
    locked: &BTreeMap<String, LockedPackage>,
    name: &str,
    url: &str,
    directory: Option<&str>,
    cache_root: Option<&Path>,
) -> Result<PathBuf, String> {
    let id = git_lock_id(url, directory);
    let pin = locked
        .get(&id)
        .ok_or_else(|| format!("no `wado.lock` entry for {name:?}; run `wado update`"))?;
    let commit = &pin.git().expect("a git id pins a git package").commit;
    let root = cache_root.ok_or_else(|| format!("no cache root for {name:?}; set `WADO_ROOT`"))?;
    let relative = wado_manifest::cache::git_worktree_relative(url, &pin.version, commit)
        .ok_or_else(|| format!("cannot place {name:?} in the cache (bad git url {url:?})"))?;
    let marker = root.join(wado_manifest::cache::git_package_ready_relative(
        &relative, directory,
    ));
    if !marker.is_file() {
        return Err(format!("{name:?} is not cached; run `wado fetch`"));
    }
    let worktree_root = root.join(relative);
    Ok(match directory {
        Some(dir) => worktree_root.join(dir),
        None => worktree_root,
    })
}

/// The directory whose `wado.lock` pins the package at `manifest_dir`: its
/// workspace's for a member, which one workspace resolves as a whole, and its
/// own otherwise.
///
/// # Errors
///
/// A member that holds a `wado.lock` of its own, which would pin it apart from
/// the workspace, until `wado` merges it into the workspace's.
pub fn lock_dir(manifest_dir: &Path, files: &dyn PackageFiles) -> Result<PathBuf, String> {
    let dir = unchecked_lock_dir(manifest_dir, files);
    if let Some(own) = member_lock(manifest_dir, files) {
        return Err(format!(
            "{} pins a member of the workspace at {}, whose `{LOCK_FILENAME}` pins every \
             member; the next `wado` build or query merges it into that one",
            own.display(),
            dir.display()
        ));
    }
    Ok(dir)
}

/// The `wado.lock` a workspace member at `manifest_dir` holds of its own.
#[must_use]
pub fn member_lock(manifest_dir: &Path, files: &dyn PackageFiles) -> Option<PathBuf> {
    let (_, _) = governing_workspace(manifest_dir, files)?;
    let own = manifest_dir.join(LOCK_FILENAME);
    files.find(&own).is_some().then_some(own)
}

/// [`lock_dir`], for the repair that merges a member's own lock away.
#[must_use]
pub fn unchecked_lock_dir(manifest_dir: &Path, files: &dyn PackageFiles) -> PathBuf {
    match governing_workspace(manifest_dir, files) {
        Some((workspace_dir, _)) => workspace_dir,
        None => absolute(manifest_dir),
    }
}

/// The `wado.lock` that pins a build: its root package's, read once. It pins
/// every package the build reaches, a dependency's own lock never. What it
/// does not pin, a package no manifest declares reaching one, say, the build
/// resolves afresh and adds here, for the lock file to record.
///
/// It pins two graphs, each a section of the lock file: the packages a program
/// links ([`Graph::Program`]), and the generators it runs with what they
/// depend on ([`Graph::Build`]). A `RootLock` sees one of them; [`Self::in_graph`]
/// sees the other through the same build, so what one build took stays one.
#[derive(Debug, Clone)]
pub struct RootLock {
    shared: Arc<SharedLock>,
    graph: Graph,
}

/// The two graphs one lock pins.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Graph {
    /// What a program links: the lock's `[[package]]` section.
    Program,
    /// What its generators run, and what they depend on: the lock's
    /// `[[build-dependency]]` section.
    Build,
}

impl Graph {
    /// The section of `lock` this graph is pinned in.
    #[must_use]
    pub fn of(self, lock: &LockFile) -> &[LockedPackage] {
        match self {
            Self::Program => &lock.packages,
            Self::Build => &lock.build_dependencies,
        }
    }

    /// [`Self::of`], to change.
    pub fn of_mut(self, lock: &mut LockFile) -> &mut Vec<LockedPackage> {
        match self {
            Self::Program => &mut lock.packages,
            Self::Build => &mut lock.build_dependencies,
        }
    }
}

#[derive(Debug)]
struct SharedLock {
    /// The directory the lock is in, `None` for a build in no package.
    dir: Option<PathBuf>,
    lock: Result<Option<LockFile>, String>,
    pins: Arc<RunPins>,
    /// The lock ids a resolution of the lock's whole scope reached from its
    /// manifests, where the build ran one.
    reached_by_scope: Mutex<Option<BTreeSet<PinKey>>>,
}

/// What the builds of one run took of one lock. Every build of a run writes
/// the lock it builds under, which pins one version of each package, so the
/// run's builds take one between them.
#[derive(Debug, Default)]
struct RunPins {
    taken: Mutex<Taken>,
    /// Each git package the run declares in each graph: the first pin, and its
    /// declarer.
    declared: Mutex<BTreeMap<(Graph, String), (GitPin, String)>>,
}

/// One run's builds, which take one pin of each package in each lock they
/// build under ([`RootLock::of_in_run`]).
#[derive(Debug, Default, Clone)]
pub struct LockRun(Arc<Mutex<BTreeMap<PathBuf, Arc<RunPins>>>>);

impl LockRun {
    fn pins(&self, dir: &Path) -> Arc<RunPins> {
        let mut locks = self.0.lock().expect("never poisoned");
        Arc::clone(locks.entry(dir.to_path_buf()).or_default())
    }
}

/// What a build took of each graph.
#[derive(Debug, Default)]
struct Taken {
    program: Vec<LockedPackage>,
    build: Vec<LockedPackage>,
    /// What a source wrote the pin of itself, in each graph: the build
    /// resolved none of it.
    given: BTreeSet<(Graph, PinKey)>,
}

impl Taken {
    fn of(&mut self, graph: Graph) -> &mut Vec<LockedPackage> {
        match graph {
            Graph::Program => &mut self.program,
            Graph::Build => &mut self.build,
        }
    }
}

impl RootLock {
    /// A lock no other build takes through.
    fn new(dir: Option<PathBuf>, lock: Result<Option<LockFile>, String>) -> Self {
        Self::with_pins(dir, lock, Arc::default())
    }

    fn with_pins(
        dir: Option<PathBuf>,
        lock: Result<Option<LockFile>, String>,
        pins: Arc<RunPins>,
    ) -> Self {
        Self {
            shared: Arc::new(SharedLock {
                dir,
                lock,
                pins,
                reached_by_scope: Mutex::new(None),
            }),
            graph: Graph::Program,
        }
    }

    /// This build's lock, seen through `graph`.
    #[must_use]
    pub fn in_graph(&self, graph: Graph) -> Self {
        Self {
            shared: Arc::clone(&self.shared),
            graph,
        }
    }

    /// The graph this lock is seen through.
    #[must_use]
    pub fn graph(&self) -> Graph {
        self.graph
    }

    /// This graph's section of the lock file, empty where it pins nothing or
    /// cannot be read.
    fn section(&self) -> &[LockedPackage] {
        match self.get() {
            Ok(Some(lock)) => self.graph.of(lock),
            Ok(None) | Err(_) => &[],
        }
    }

    /// Record the git dependencies `manifest`, the package at `declarer`,
    /// declares among those its build imports, as `dev` says. Every package a
    /// build reaches is built together, so their declarations of each git
    /// package must agree ([`GitPin::agrees_with`]).
    ///
    /// # Errors
    ///
    /// A declaration choosing another commit than an earlier one, named with
    /// both.
    pub fn declare_git(
        &self,
        declarer: &Path,
        manifest: &Manifest,
        dev: DevDependencies,
    ) -> Result<(), String> {
        let mut declared = self.shared.pins.declared.lock().expect("never poisoned");
        for (_, dep) in manifest.imported(dev) {
            let DependencySource::Git {
                url,
                pin,
                directory,
            } = &dep.source
            else {
                continue;
            };
            let id = git_lock_id(url, directory.as_deref());
            let declarer = declarer.display().to_string();
            match declared.get(&(self.graph, id.clone())) {
                None => {
                    declared.insert((self.graph, id), (pin.clone(), declarer));
                }
                Some((first, by)) => {
                    if !first.agrees_with(pin) {
                        return Err(format!(
                            "{id} is declared at {first} by {by} and at {pin} by {declarer}; \
                             one package takes one pin"
                        ));
                    }
                }
            }
        }
        Ok(())
    }

    /// The lock pinning the package at `manifest_dir` and all it reaches, for
    /// a build that is a run of its own. A lock that is absent pins nothing;
    /// one that cannot be read is an error each locked dependency reports.
    #[must_use]
    pub fn of(manifest_dir: &Path, files: &dyn PackageFiles) -> Self {
        Self::of_in_run(manifest_dir, files, &LockRun::default())
    }

    /// [`Self::of`], for a build of `run`: it takes what the run's other
    /// builds took.
    #[must_use]
    pub fn of_in_run(manifest_dir: &Path, files: &dyn PackageFiles, run: &LockRun) -> Self {
        let dir = match lock_dir(manifest_dir, files) {
            Ok(dir) => dir,
            Err(reason) => return Self::new(None, Err(reason)),
        };
        let path = dir.join(LOCK_FILENAME);
        let lock = files.find(&path).map_or(Ok(None), |text| {
            let unreadable =
                |e: &dyn std::fmt::Display| format!("{}: {e}; run `wado update`", path.display());
            let text = text.map_err(|e| unreadable(&e))?;
            text.parse::<LockFile>()
                .map(Some)
                .map_err(|e| unreadable(&e))
        });
        let pins = run.pins(&dir);
        Self::with_pins(Some(dir), lock, pins)
    }

    /// The lock pinning the package that holds `dir`. A directory in no
    /// package pins nothing.
    #[must_use]
    pub fn enclosing(dir: &Path, files: &dyn PackageFiles) -> Self {
        Self::enclosing_in_run(dir, files, &LockRun::default())
    }

    /// [`Self::enclosing`], for a build of `run`.
    #[must_use]
    pub fn enclosing_in_run(dir: &Path, files: &dyn PackageFiles, run: &LockRun) -> Self {
        match nearest_manifest_dir(dir, files) {
            Some(root) => Self::of_in_run(&root, files, run),
            None => Self::new(None, Ok(None)),
        }
    }

    /// The directory the lock is in, `None` for a build in no package.
    #[must_use]
    pub fn dir(&self) -> Option<&Path> {
        self.shared.dir.as_deref()
    }

    /// The lock, absent or not, or why it cannot be read.
    ///
    /// # Errors
    ///
    /// The reason the lock cannot be read.
    pub fn get(&self) -> Result<Option<&LockFile>, String> {
        self.shared
            .lock
            .as_ref()
            .map(Option::as_ref)
            .map_err(Clone::clone)
    }

    /// `lock id -> pin` for every git package this graph of the lock pins or
    /// the build resolved afresh, so the CLI materializes the same worktrees
    /// the offline index resolves against. What the build resolved afresh
    /// wins: it keeps every pin of the lock that still holds, and replaces one
    /// a manifest has moved past.
    ///
    /// # Errors
    ///
    /// The reason the lock cannot be read.
    pub fn git_pins(&self) -> Result<BTreeMap<String, LockedPackage>, String> {
        self.get()?;
        let mut pins = git_pins(self.section());
        pins.extend(git_pins(&self.resolved()));
        Ok(pins)
    }

    /// Take `packages` at the versions they name, each resolved afresh or a
    /// lock pin the build uses, for a later resolution to keep and the lock to
    /// record. The builds of a run take one pin of each [`wado_manifest::PinKey`] in
    /// each graph, so every worktree of it is one commit and every component
    /// one digest.
    ///
    /// # Errors
    ///
    /// A package taken before at another version, commit or digest, named
    /// with both; then none of `packages` is taken.
    pub fn take(&self, packages: Vec<LockedPackage>) -> Result<(), String> {
        let mut taken = self.shared.pins.taken.lock().expect("never poisoned");
        let mut taking = taken.of(self.graph).clone();
        for package in packages {
            match taking.iter().find(|p| p.key() == package.key()) {
                None => taking.push(package),
                Some(first) if pin_of(first) != pin_of(&package) => {
                    return Err(format!(
                        "{} is taken at {} and at {}; one build takes one version",
                        package.key(),
                        pin_of(first),
                        pin_of(&package)
                    ));
                }
                Some(_) => {}
            }
        }
        *taken.of(self.graph) = taking;
        Ok(())
    }

    /// Each package of this graph the build took, and each other the lock
    /// pins: what a later resolution of the build keeps. A lock that cannot be
    /// read pins nothing, and each locked dependency reports why. A
    /// generator's component is no package, so only
    /// [`Self::pinned_with_components`] answers its pin.
    #[must_use]
    pub fn pinned(&self) -> Vec<LockedPackage> {
        packages_only(self.pinned_with_components())
    }

    /// [`Self::pinned`], with the pin of each generator component besides.
    #[must_use]
    pub fn pinned_with_components(&self) -> Vec<LockedPackage> {
        let taken = self.resolved_with_components();
        let mut pinned: Vec<LockedPackage> = self
            .section()
            .iter()
            .filter(|p| !taken.iter().any(|t| t.key() == p.key()))
            .cloned()
            .collect();
        pinned.extend(taken);
        pinned
    }

    /// Each package the build took of this graph.
    #[must_use]
    pub fn resolved(&self) -> Vec<LockedPackage> {
        packages_only(self.resolved_with_components())
    }

    /// [`Self::take`] `packages`, each pinned by the source naming it.
    ///
    /// # Errors
    ///
    /// As [`Self::take`].
    pub fn take_given(&self, packages: Vec<LockedPackage>) -> Result<(), String> {
        let keys: Vec<PinKey> = packages.iter().map(LockedPackage::key).collect();
        self.take(packages)?;
        let mut taken = self.shared.pins.taken.lock().expect("never poisoned");
        taken
            .given
            .extend(keys.into_iter().map(|key| (self.graph, key)));
        Ok(())
    }

    /// What the build took of this graph and resolved itself, rather than
    /// took as a source pinned it.
    #[must_use]
    pub fn resolved_afresh(&self) -> Vec<LockedPackage> {
        let mut taken = self.shared.pins.taken.lock().expect("never poisoned");
        let given: Vec<PinKey> = taken
            .given
            .iter()
            .filter(|(graph, _)| *graph == self.graph)
            .map(|(_, key)| key.clone())
            .collect();
        taken
            .of(self.graph)
            .iter()
            .filter(|pin| !given.contains(&pin.key()))
            .cloned()
            .collect()
    }

    /// What the build took of this graph, generator components included, for
    /// the lock file to record.
    #[must_use]
    pub fn resolved_with_components(&self) -> Vec<LockedPackage> {
        self.shared
            .pins
            .taken
            .lock()
            .expect("never poisoned")
            .of(self.graph)
            .clone()
    }

    /// [`Self::take`] `packages`, a resolution of the lock's whole scope, and
    /// remember what it reached from the scope's manifests.
    ///
    /// # Errors
    ///
    /// As [`Self::take`].
    pub fn take_scope_resolution(&self, packages: Vec<LockedPackage>) -> Result<(), String> {
        assert_eq!(
            self.graph,
            Graph::Program,
            "a scope resolution resolves what its programs link"
        );
        let declared: Vec<PinKey> = packages
            .iter()
            .filter(|p| !p.undeclared)
            .map(LockedPackage::key)
            .collect();
        self.take(packages)?;
        self.shared
            .reached_by_scope
            .lock()
            .expect("never poisoned")
            .get_or_insert_default()
            .extend(declared);
        Ok(())
    }

    /// The pins a resolution of the lock's whole scope reached from its
    /// manifests, where the build ran one.
    #[must_use]
    pub fn reached_by_scope(&self) -> Option<BTreeSet<PinKey>> {
        self.shared
            .reached_by_scope
            .lock()
            .expect("never poisoned")
            .clone()
    }
}

fn packages_only(pins: Vec<LockedPackage>) -> Vec<LockedPackage> {
    pins.into_iter()
        .filter(|pin| pin.component().is_none())
        .collect()
}

/// The version a build takes `package` at, with the commit of a git package or
/// the digest of a registry one, and the `ref` that selected a git one: two
/// `ref`s never agree, even where they name one commit.
fn pin_of(package: &LockedPackage) -> String {
    let selected = match package.git().map(|git| git.git_ref.as_deref()) {
        Some(Some(git_ref)) => format!(", ref {git_ref}"),
        Some(None) => ", by version".to_string(),
        None => String::new(),
    };
    format!("{} ({}{selected})", package.version, package.source.exact())
}

/// The Wado root (dependency cache): `$WADO_ROOT`, else `~/wado`. `None` when
/// neither resolves, so registry deps read as uncached rather than landing at a
/// meaningless relative path.
///
/// Env only, no config parsing: `wado-cli` resolves
/// `$XDG_CONFIG_HOME/wado/config.toml`'s `root` and exports `$WADO_ROOT` at
/// startup, so the CLI and the embedded LSP server see one root.
#[must_use]
pub fn cache_root() -> Option<PathBuf> {
    if let Some(root) = std::env::var_os("WADO_ROOT").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(root));
    }
    home_dir().map(|home| home.join("wado"))
}

/// The user's home directory, as the platform names it (`%USERPROFILE%` on
/// Windows, where `HOME` is normally unset). An empty or relative `HOME` names
/// none: a relative one would be a different directory from every working
/// directory, so a checkout could supply it.
#[must_use]
pub fn home_dir() -> Option<PathBuf> {
    std::env::home_dir().filter(|home| home.is_absolute())
}

/// The entry module of the source dependency `key` = `source` at `dep_path`:
/// the file itself for a path naming a file, otherwise the directory's
/// `[package].lib`, which must be the package the entry names. Shared by the
/// path, git, and inline-git resolution paths so all three locate an entry the
/// same way.
pub fn keyed_lib_entry(
    key: &str,
    source: Option<&DependencySource>,
    dep_path: &Path,
    files: &dyn PackageFiles,
) -> Result<PathBuf, String> {
    keyed_package(key, source, dep_path, files)?.lib_entry()
}

/// The package of the source dependency `key` = `source` at `dep_path`, which
/// must be the package the key names.
fn keyed_package(
    key: &str,
    source: Option<&DependencySource>,
    dep_path: &Path,
    files: &dyn PackageFiles,
) -> Result<SourcePackage, String> {
    let metadata = std::fs::metadata(dep_path)
        .map_err(|e| format!("cannot read {}: {e}", dep_path.display()))?;
    if metadata.is_file() {
        wado_manifest::dependency::check_source_package(key, source, None)?;
        return Ok(SourcePackage::File(dep_path.to_path_buf()));
    }
    let manifest_path = dep_path.join(MANIFEST_FILENAME);
    let text = files
        .read(&manifest_path)
        .map_err(|e| format!("cannot read {}: {e}", manifest_path.display()))?;
    // Apply `[workspace.package]` inheritance: a dependency that is a workspace
    // member force-inherits `version` and fails a standalone parse.
    let manifest = resolve_member_manifest(dep_path, &text, files)
        .map_err(|e| format!("invalid {}: {e}", manifest_path.display()))?;
    wado_manifest::dependency::check_source_package(key, source, manifest.package.as_ref())?;
    Ok(SourcePackage::Package {
        root: dep_path.to_path_buf(),
        manifest: Box::new(manifest),
    })
}

/// The root and manifest of the package whose `[package].lib` is `entry`, a
/// dependency's entry module. `None` for a single-file dependency, which is a
/// package of its own with no manifest, whatever package's tree holds it.
#[must_use]
pub fn lib_package(entry: &Path, files: &dyn PackageFiles) -> Option<(PathBuf, Manifest)> {
    let root = nearest_manifest_dir(entry, files)?;
    let text = files.read(&root.join(MANIFEST_FILENAME)).ok()?;
    let manifest = resolve_member_manifest(&root, &text, files).ok()?;
    let lib = manifest.package.as_ref()?.lib.as_ref()?;
    let is_lib = normalize_path(&root.join(lib)) == absolute(entry);
    is_lib.then_some((root, manifest))
}

#[cfg(test)]
mod tests {
    use super::*;
    use wado_manifest::{LockedGit, LockedSource};

    #[cfg(unix)]
    #[test]
    fn a_file_resolves_within_its_package_through_its_links() {
        use std::os::unix::fs::symlink;
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("far.md"), "").unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::write(root.join("a.md"), "").unwrap();
        symlink(root.join("a.md"), root.join("near.md")).unwrap();
        symlink(outside.path().join("far.md"), root.join("far.md")).unwrap();
        symlink(outside.path(), root.join("away")).unwrap();
        symlink(outside.path().join("missing.md"), root.join("dangling.md")).unwrap();
        symlink(root.join("missing.md"), root.join("dangling_in.md")).unwrap();
        assert!(!resolves_within(root, &root.join("dangling.md")).unwrap());
        assert!(resolves_within(root, &root.join("dangling_in.md")).unwrap());
        assert!(resolves_within(root, &root.join("near.md")).unwrap());
        assert!(resolves_within(root, &root.join("unsaved.wado")).unwrap());
        assert!(!resolves_within(root, &root.join("far.md")).unwrap());
        assert!(!resolves_within(root, &root.join("away/unsaved.wado")).unwrap());
    }

    #[test]
    fn a_git_package_reads_once_its_submodules_are_checked_out() {
        let tmp = tempfile::tempdir().unwrap();
        let (url, version, sha) = ("https://example.com/org/mono.git", "0.1.0", "0".repeat(40));
        let relative = wado_manifest::cache::git_worktree_relative(url, version, &sha).unwrap();
        let package = tmp.path().join(&relative).join("pkgs/foo");
        std::fs::create_dir_all(package.join("src")).unwrap();
        std::fs::write(
            package.join(MANIFEST_FILENAME),
            "[package]\nnamespace = \"acme\"\nname = \"foo\"\nversion = \"0.1.0\"\nlib = \"src/lib.wado\"\n",
        )
        .unwrap();
        std::fs::write(package.join("src/lib.wado"), "").unwrap();
        let checkout_marker = tmp
            .path()
            .join(wado_manifest::cache::git_checkout_ready_relative(&relative));
        std::fs::write(&checkout_marker, "").unwrap();
        let id = git_lock_id(url, Some("pkgs/foo"));
        let pin = LockedPackage::new(
            id.clone(),
            version.to_string(),
            LockedSource::Git(LockedGit {
                url: url.to_string(),
                commit: sha,
                git_ref: Some("main".to_string()),
                directory: Some("pkgs/foo".to_string()),
            }),
        );
        let locked = BTreeMap::from([(id, pin)]);
        let source = DependencySource::Git {
            url: url.to_string(),
            pin: wado_manifest::GitPin::Ref("main".to_string()),
            directory: Some("pkgs/foo".to_string()),
        };
        let entry = || {
            git_dependency_dir(&locked, "foo", url, Some("pkgs/foo"), Some(tmp.path()))
                .and_then(|dir| keyed_lib_entry("foo", Some(&source), &dir, &Disk))
        };

        let reason = entry().expect_err("checked out, submodules not yet");
        assert!(reason.contains("wado fetch"), "{reason}");

        let package_marker = tmp
            .path()
            .join(wado_manifest::cache::git_package_ready_relative(
                &relative,
                Some("pkgs/foo"),
            ));
        std::fs::create_dir_all(package_marker.parent().unwrap()).unwrap();
        std::fs::write(&package_marker, "").unwrap();
        assert_eq!(entry().unwrap(), package.join("src/lib.wado"));
    }

    /// A workspace root with one `members` entry, and that member's directory.
    fn workspace_with_member(member: &str) -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join(WORKSPACE_FILENAME),
            format!(
                "[workspace]\nmembers = [\"{member}\"]\n\n[workspace.package]\nversion = \"0.4.0\"\nnamespace = \"acme\"\n"
            ),
        )
        .unwrap();
        let member_dir = tmp.path().join(member);
        std::fs::create_dir(&member_dir).unwrap();
        (tmp, member_dir)
    }

    #[test]
    fn member_manifest_inherits_version_from_the_workspace() {
        // A member omitting `version` (force-inherited) resolves by applying
        // `[workspace.package]` — the case a standalone parse rejects.
        let (_tmp, member_dir) = workspace_with_member("member");
        let member_toml = "[package]\nname = \"member\"\n";
        std::fs::write(member_dir.join(MANIFEST_FILENAME), member_toml).unwrap();

        let manifest = resolve_member_manifest(&member_dir, member_toml, &Disk).unwrap();
        assert_eq!(manifest.package.unwrap().version, "0.4.0");
    }

    #[test]
    fn a_member_reached_through_parent_dirs_still_inherits() {
        // `path = "../.."` from a nested package names the member lexically.
        let (_tmp, member_dir) = workspace_with_member("member");
        let member_toml = "[package]\nname = \"member\"\n";
        std::fs::write(member_dir.join(MANIFEST_FILENAME), member_toml).unwrap();
        std::fs::create_dir_all(member_dir.join("tests/nested")).unwrap();

        let via_parents = member_dir.join("tests/nested/../..");
        let manifest = resolve_member_manifest(&via_parents, member_toml, &Disk).unwrap();
        assert_eq!(manifest.package.unwrap().version, "0.4.0");
    }

    #[cfg(unix)]
    #[test]
    fn the_disk_reads_where_a_path_folds() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("real/sub")).unwrap();
        std::fs::write(root.join("real/f.txt"), "real").unwrap();
        std::fs::write(root.join("f.txt"), "spelled").unwrap();
        std::os::unix::fs::symlink(root.join("real/sub"), root.join("link")).unwrap();
        assert_eq!(Disk.read(&root.join("link/../f.txt")).unwrap(), "spelled");
    }

    #[cfg(unix)]
    #[test]
    fn a_parent_dir_past_a_symlink_is_the_one_its_text_names() {
        let (_tmp, member_dir) = workspace_with_member("member");
        let member_toml = "[package]\nname = \"member\"\n";
        std::fs::write(member_dir.join(MANIFEST_FILENAME), member_toml).unwrap();
        let outside = tempfile::tempdir().unwrap();
        let link = member_dir.join("link");
        std::os::unix::fs::symlink(outside.path(), &link).unwrap();

        let manifest = resolve_member_manifest(&link.join(".."), member_toml, &Disk).unwrap();
        assert_eq!(manifest.package.unwrap().version, "0.4.0");
    }

    #[test]
    fn a_member_locks_in_its_workspace() {
        let (tmp, member_dir) = workspace_with_member("member");
        assert_eq!(lock_dir(&member_dir, &Disk).unwrap(), tmp.path());
    }

    #[test]
    fn a_member_with_a_lock_of_its_own_is_an_error() {
        let (_tmp, member_dir) = workspace_with_member("member");
        std::fs::write(member_dir.join(LOCK_FILENAME), "").unwrap();
        let reason = lock_dir(&member_dir, &Disk).unwrap_err();
        assert!(reason.contains("workspace"), "{reason}");
    }

    #[test]
    fn a_package_in_no_workspace_locks_beside_itself() {
        let (_tmp, member_dir) = workspace_with_member("member");
        let outside = member_dir.parent().unwrap().join("outside");
        std::fs::create_dir(&outside).unwrap();
        assert_eq!(lock_dir(&outside, &Disk).unwrap(), outside);
    }

    #[test]
    fn normalize_path_keeps_a_parent_chain_it_cannot_pop() {
        for (input, expected) in [
            ("./../../pkg/gen.wado", "../../pkg/gen.wado"),
            ("a/b/../c", "a/c"),
            ("../a/..", ".."),
            ("/a/b/../c", "/a/c"),
            ("/../a", "/a"),
        ] {
            assert_eq!(
                normalize_path(Path::new(input)),
                Path::new(expected),
                "{input:?}"
            );
        }
    }

    #[test]
    fn relative_path_climbs_from_the_base_to_the_target() {
        for (base, target, expected) in [
            ("/p/gen", "/p/gen", "."),
            ("/p", "/p/a/b.wado", "./a/b.wado"),
            ("/p/src", "/p/shared/h.wado", "../shared/h.wado"),
            ("/p/a/../src", "/p/src/x.wado", "./x.wado"),
            ("../pkg/src", "../pkg/shared/h.wado", "../shared/h.wado"),
            ("../pkg", "../../x.wado", "../../x.wado"),
        ] {
            assert_eq!(
                relative_path(Path::new(base), Path::new(target)),
                expected,
                "{base:?} to {target:?}"
            );
        }
    }

    #[test]
    #[should_panic(expected = "a relative target needs a base no higher than itself")]
    fn a_relative_target_below_its_base_has_no_relative_path() {
        let _ = relative_path(Path::new("../pkg"), Path::new("src/a.wado"));
    }

    #[test]
    fn a_target_under_another_root_keeps_its_root() {
        assert_eq!(
            relative_path(Path::new("/p/src"), Path::new("//srv/share/x.wado")),
            "//srv/share/x.wado"
        );
    }

    #[cfg(windows)]
    #[test]
    fn a_drive_is_one_root_however_it_is_written() {
        for (base, target, expected) in [
            (r"D:\a\windrow", r"\\?\C:\Users\x.wado", "C:/Users/x.wado"),
            (r"\\?\c:\p", r"C:\p\a.wado", "a.wado"),
        ] {
            assert_eq!(
                relative_path(Path::new(base), Path::new(target)),
                expected,
                "{base:?} to {target:?}"
            );
        }
    }

    #[test]
    fn standalone_manifest_parses_without_a_workspace() {
        let tmp = tempfile::tempdir().unwrap();
        let toml = "[package]\nnamespace = \"acme\"\nname = \"solo\"\nversion = \"1.0.0\"\n";
        let manifest = resolve_member_manifest(tmp.path(), toml, &Disk).unwrap();
        assert_eq!(manifest.package.unwrap().name, "solo");
    }

    #[test]
    fn non_member_directory_does_not_inherit() {
        // A directory under a workspace root but not covered by `members` is not
        // governed, so a manifest missing `version` there fails rather than
        // silently inheriting.
        let (tmp, _member_dir) = workspace_with_member("member");
        let outsider = tmp.path().join("outsider");
        std::fs::create_dir(&outsider).unwrap();
        assert!(governing_workspace(&outsider, &Disk).is_none());
    }

    // A `members` entry the workspace parse refuses leaves the workspace
    // governing everything under it, so the member's parse reports the entry
    // rather than reading the member as a package of its own.
    #[test]
    fn an_invalid_members_entry_is_reported_to_the_member() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join(WORKSPACE_FILENAME),
            "[workspace]\nmembers = [\"packages/*\"]\n",
        )
        .unwrap();
        let member = tmp.path().join("packages/core");
        std::fs::create_dir_all(&member).unwrap();
        let toml = "[package]\nname = \"core\"\n";
        let err = resolve_member_manifest(&member, toml, &Disk).unwrap_err();
        assert!(
            matches!(err, ManifestError::InvalidWorkspaceMember { .. }),
            "{err:?}"
        );
    }

    #[test]
    fn a_workspace_member_resolves_as_a_path_dependency() {
        // The whole point of the walk: a path dependency pointing at a member
        // must reach its `[package].lib` rather than failing the inheritance.
        let (_tmp, member_dir) = workspace_with_member("member");
        std::fs::write(
            member_dir.join(MANIFEST_FILENAME),
            "[package]\nname = \"member\"\nlib = \"src/lib.wado\"\n",
        )
        .unwrap();

        let entry =
            keyed_lib_entry("lib:member", None, &member_dir, &Disk).expect("member resolves");
        assert_eq!(entry, member_dir.join("src/lib.wado"));
    }

    #[test]
    fn a_single_file_is_its_own_entry_whatever_its_extension() {
        let tmp = tempfile::tempdir().unwrap();
        let solo = tmp.path().join("solo.g4");
        std::fs::write(&solo, "pub fn f() {}\n").unwrap();
        assert_eq!(
            keyed_lib_entry("lib:solo", None, &solo, &Disk).unwrap(),
            solo
        );
    }

    #[test]
    fn a_missing_path_is_named_itself() {
        let tmp = tempfile::tempdir().unwrap();
        let missing = tmp.path().join("solo.wado");
        let error = keyed_lib_entry("lib:solo", None, &missing, &Disk).unwrap_err();
        assert!(
            error.starts_with(&format!("cannot read {}: ", missing.display())),
            "{error}"
        );
    }

    #[test]
    fn a_package_without_a_lib_entry_says_so() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join(MANIFEST_FILENAME),
            "[package]\nnamespace = \"acme\"\nname = \"nolib\"\nversion = \"1.0.0\"\n",
        )
        .unwrap();
        let err = keyed_lib_entry("lib:nolib", None, tmp.path(), &Disk).unwrap_err();
        assert!(err.contains("[package].lib"), "{err}");
    }

    /// A package `acme:geo` with a `lib`, in a temporary directory.
    fn geo_package() -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join(MANIFEST_FILENAME),
            "[package]\nnamespace = \"acme\"\nname = \"geo\"\nversion = \"1.0.0\"\nlib = \"lib.wado\"\n",
        )
        .unwrap();
        tmp
    }

    #[test]
    fn a_coordinate_key_reaches_the_package_declaring_it() {
        let geo = geo_package();
        for key in ["acme:geo", "lib:anything", "geo"] {
            assert_eq!(
                keyed_lib_entry(key, None, geo.path(), &Disk).unwrap(),
                geo.path().join("lib.wado"),
                "{key}"
            );
        }
    }

    #[test]
    fn a_coordinate_key_naming_another_package_is_refused() {
        let geo = geo_package();
        let err = keyed_lib_entry("acme:shapes", None, geo.path(), &Disk).unwrap_err();
        assert_eq!(
            err,
            "`acme:shapes` names the package `acme:shapes`, but its source declares `acme:geo`"
        );
    }

    /// A manifest with one registry dependency on `wado-lang:marl`.
    fn manifest_with_registry_dep(specifier: &str) -> Manifest {
        format!(
            "[package]\nnamespace = \"acme\"\nname = \"app\"\nversion = \"0.1.0\"\n\n\
             [registries]\ndefault = \"oci://ghcr.io\"\n\n\
             [dependencies]\n\"wado-lang:marl\" = {{ version = \"{specifier}\" }}\n"
        )
        .parse()
        .unwrap()
    }

    // Two aliases of one package take one version, so a pin only one of them
    // admits pins neither.
    #[test]
    fn a_pin_one_alias_refuses_pins_neither() {
        for (first, second) in [("=1.0.0", "^1.0.0"), ("^1.0.0", "=1.0.0")] {
            let manifest: Manifest = format!(
                "[package]\nnamespace = \"acme\"\nname = \"app\"\nversion = \"0.1.0\"\n\n\
                 [registries]\ndefault = \"oci://ghcr.io\"\n\n\
                 [dependencies]\n\
                 \"lib:a\" = {{ package = \"wado-lang:marl\", version = \"{first}\" }}\n\
                 \"lib:b\" = {{ package = \"wado-lang:marl\", version = \"{second}\" }}\n"
            )
            .parse()
            .unwrap();
            let pinned = [LockedPackage::registry(
                MARL.to_string(),
                "1.1.0".to_string(),
                "sha256:110".to_string(),
            )];
            assert!(
                admitted_registry_pins(&manifest, DevDependencies::Excluded, &pinned).is_empty()
            );
        }
    }

    #[test]
    fn nearest_manifest_dir_walks_up_to_the_package() {
        let (_tmp, member_dir) = workspace_with_member("member");
        std::fs::write(member_dir.join(MANIFEST_FILENAME), "[package]\n").unwrap();
        let nested = member_dir.join("src");
        std::fs::create_dir(&nested).unwrap();
        assert_eq!(
            nearest_manifest_dir(&nested.join("main.wado"), &Disk),
            Some(member_dir)
        );
    }

    #[test]
    fn a_workspace_bounds_the_walk() {
        let outer = tempfile::tempdir().unwrap();
        std::fs::write(outer.path().join(MANIFEST_FILENAME), "[package]\n").unwrap();
        let workspace = outer.path().join("ws");
        std::fs::create_dir_all(workspace.join("tools")).unwrap();
        std::fs::write(workspace.join(WORKSPACE_FILENAME), "[workspace]\n").unwrap();
        assert_eq!(
            nearest_manifest_dir(&workspace.join("tools/gen.wado"), &Disk),
            None
        );
    }

    #[test]
    fn a_manifest_beside_a_workspace_is_refused() {
        let (tmp, _member_dir) = workspace_with_member("member");
        let toml = "[package]\nnamespace = \"acme\"\nname = \"root\"\nversion = \"1.0.0\"\n";
        assert_eq!(
            resolve_member_manifest(tmp.path(), toml, &Disk).unwrap_err(),
            ManifestError::PackageInWorkspace
        );
    }

    #[test]
    fn a_package_resolved_afresh_twice_keeps_its_first_pin() {
        let pinned = |sha: &str| {
            LockedPackage::new(
                "git+github.com/acme/x".to_string(),
                "0.1.0".to_string(),
                LockedSource::Git(LockedGit {
                    url: "https://github.com/acme/x".to_string(),
                    commit: sha.to_string(),
                    git_ref: Some("main".to_string()),
                    directory: None,
                }),
            )
        };
        let lock = RootLock::new(None, Ok(None));
        lock.take(vec![pinned("first")]).unwrap();
        lock.take(vec![pinned("first")]).unwrap();
        let err = lock.take(vec![pinned("second")]).unwrap_err();
        assert!(err.contains("first") && err.contains("second"), "{err}");
        assert_eq!(
            lock.git_pins().unwrap()["git+github.com/acme/x"]
                .source
                .exact(),
            "first"
        );
        assert_eq!(lock.resolved().len(), 1);
    }

    // Two `ref`s never agree, even where they name one commit, and neither do
    // a `ref` and a `version`.
    #[test]
    fn one_commit_by_two_refs_is_two_packages_taken() {
        let by = |git_ref: Option<&str>| {
            LockedPackage::new(
                "git+github.com/acme/x".to_string(),
                "0.1.0".to_string(),
                LockedSource::Git(LockedGit {
                    url: "https://github.com/acme/x".to_string(),
                    commit: "c1".to_string(),
                    git_ref: git_ref.map(str::to_string),
                    directory: None,
                }),
            )
        };
        for [first, then] in [
            [Some("main"), Some("v1")],
            [Some("v1"), Some("main")],
            [Some("main"), None],
            [None, Some("main")],
        ] {
            let lock = RootLock::new(None, Ok(None));
            lock.take(vec![by(first)]).unwrap();
            lock.take(vec![by(then)]).unwrap_err();
        }
    }

    // A generator's component shares its package's id and version, so a
    // lookup of the package by them must not find the component.
    #[test]
    fn a_generator_component_is_no_package_pin() {
        let id = "registry+oci://ghcr.io/acme:gen";
        let package = LockedPackage::registry(id.into(), "1.0.0".into(), "sha256:lib".into());
        let component = LockedPackage::new(
            id.into(),
            "1.0.0".into(),
            LockedSource::Registry {
                integrity: "sha256:gen".into(),
                component: Some("core:kiln/generator".into()),
            },
        );
        let lock = RootLock::new(None, Ok(None)).in_graph(Graph::Build);
        lock.take(vec![package, component]).unwrap();
        let integrities = |pins: Vec<LockedPackage>| -> Vec<String> {
            pins.iter()
                .map(|p| p.integrity().unwrap().to_string())
                .collect()
        };
        assert_eq!(integrities(lock.pinned()), ["sha256:lib"]);
        assert_eq!(integrities(lock.resolved()), ["sha256:lib"]);
        assert_eq!(lock.pinned_with_components().len(), 2);
    }

    #[test]
    fn a_batch_with_a_conflict_takes_none_of_its_packages() {
        let entry = |id: &str, version: &str| {
            LockedPackage::registry(
                id.to_string(),
                version.to_string(),
                format!("sha256:{version}"),
            )
        };
        let lock = RootLock::new(None, Ok(None));
        lock.take(vec![entry(MARL, "0.1.0")]).unwrap();
        lock.take(vec![
            entry("registry+oci://ghcr.io/wado-lang:other", "1.0.0"),
            entry(MARL, "0.2.0"),
        ])
        .unwrap_err();
        assert_eq!(lock.resolved().len(), 1);
    }

    #[test]
    fn one_version_at_two_digests_is_two_packages_taken() {
        let lock = RootLock::new(None, Ok(None));
        let at = |integrity: &str| {
            LockedPackage::registry(MARL.to_string(), "0.1.0".to_string(), integrity.to_string())
        };
        lock.take(vec![at("sha256:aa")]).unwrap();
        let err = lock.take(vec![at("sha256:bb")]).unwrap_err();
        assert!(
            err.contains("sha256:aa") && err.contains("sha256:bb"),
            "{err}"
        );
    }

    const MARL: &str = "registry+oci://ghcr.io/wado-lang:marl";

    /// A root lock whose file pins `wado-lang:marl` at `version`.
    fn lock_pinning_marl(version: &str) -> RootLock {
        let text = format!(
            "[[package]]\nid = \"{MARL}\"\nversion = \"{version}\"\n\
             integrity = \"sha256:{version}\"\ndeps = []\n"
        );
        RootLock::new(None, Ok(Some(text.parse().unwrap())))
    }

    /// Reading what pins a package takes none of it: a resolution of the
    /// whole graph may still need another version.
    #[test]
    fn reading_the_pins_takes_none_of_them() {
        let lock = lock_pinning_marl("0.1.2");
        let pins = pinned_registry_versions(
            &manifest_with_registry_dep("^0.1"),
            DevDependencies::Excluded,
            &lock,
        )
        .unwrap();
        assert_eq!(pins[MARL].version, "0.1.2");
        lock.take(vec![LockedPackage::registry(
            MARL.to_string(),
            "0.1.0".to_string(),
            "sha256:0.1.0".to_string(),
        )])
        .unwrap();
    }

    #[test]
    fn what_the_build_took_outranks_the_lock() {
        let lock = lock_pinning_marl("0.1.0");
        lock.take(vec![LockedPackage::registry(
            MARL.to_string(),
            "0.2.0".to_string(),
            "sha256:0.2.0".to_string(),
        )])
        .unwrap();
        let versions: Vec<String> = lock.pinned().into_iter().map(|p| p.version).collect();
        assert_eq!(versions, ["0.2.0"]);
    }
}
