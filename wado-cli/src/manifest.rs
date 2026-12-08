use std::collections::BTreeSet;
use std::env;
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;
use std::sync::Mutex;
use std::{fs, io};

use wado_host::atomic_write;
use wado_host::sync::lock;

use wado_compiler::remote::Integrity;
use wado_lsp::host::discovery::{
    Disk, PackageFiles, absolutize, governing_workspace, member_lock, normalize_path,
    resolve_member_manifest, slash_separated, unchecked_lock_dir,
};
use wado_manifest::{
    MANIFEST_FILENAME, Manifest, ManifestError, WORKSPACE_FILENAME, WorkspaceManifest,
};
use wado_path_pattern::PathPattern;

use crate::args::CliExit;
use crate::compile::build_dir;
use crate::run_cache::RunCache;
use crate::update::repair_scope_lock;

/// A discovered manifest with its root directory.
#[derive(Debug, Clone)]
pub struct ProjectManifest {
    /// The parsed manifest.
    pub manifest: Manifest,
    /// The directory containing `wado.toml`.
    pub root: PathBuf,
}

/// Errors that can occur during manifest discovery.
#[derive(Debug)]
pub enum DiscoveryError {
    Io(io::Error),
    Parse(ManifestError),
    /// A dependency's source holds another package than its entry names.
    Source(String),
}

impl std::fmt::Display for DiscoveryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DiscoveryError::Io(e) => write!(f, "failed to read a manifest: {e}"),
            DiscoveryError::Parse(e) => write!(f, "invalid wado.toml: {e}"),
            DiscoveryError::Source(reason) => write!(f, "invalid wado.toml: {reason}"),
        }
    }
}

impl std::error::Error for DiscoveryError {}

/// Search for `wado.toml` starting from `start_dir` and walking up to parent
/// directories, reading through `files`.
///
/// Returns `None` if no `wado.toml` is found.
///
/// # Errors
///
/// Returns an error if `wado.toml` is found but cannot be read or parsed.
pub fn discover(
    start_dir: &Path,
    files: &dyn PackageFiles,
) -> Result<Option<ProjectManifest>, DiscoveryError> {
    let Some(root) = package_root(start_dir, files) else {
        return Ok(None);
    };
    let manifest = manifest_in(&root, files)?.expect("`package_root` found a `wado.toml` there");
    Ok(Some(ProjectManifest { manifest, root }))
}

/// The directory of each package the lock in `dir` pins: the members of the
/// workspace there, or the package.
///
/// # Errors
///
/// The workspace manifest cannot be read.
fn package_dirs(dir: &Path, files: &dyn PackageFiles) -> Result<Vec<PathBuf>, String> {
    Ok(match workspace_in(dir, files).map_err(|e| e.to_string())? {
        Some(workspace) => workspace_member_dirs(dir, &workspace.workspace.members, files)?,
        None => vec![dir.to_path_buf()],
    })
}

/// Whether a member of the workspace in `dir` holds a lock of its own.
///
/// # Errors
///
/// The workspace manifest cannot be read.
pub(crate) fn has_member_lock(dir: &Path, files: &dyn PackageFiles) -> Result<bool, String> {
    Ok(package_dirs(dir, files)?
        .iter()
        .any(|member_dir| member_lock(member_dir, files).is_some()))
}

/// The packages one `wado.lock` pins, and the directory it lies in: a
/// workspace's members, resolved as one graph, or a package in no workspace.
pub(crate) struct LockScope {
    pub dir: PathBuf,
    /// Each package, with its directory relative to [`Self::dir`].
    pub packages: Vec<(String, Manifest)>,
    /// The lock a member holds of its own, for the lock in [`Self::dir`] to
    /// absorb.
    pub member_locks: Vec<PathBuf>,
}

impl LockScope {
    /// The directory of the lock pinning the current directory, for a command
    /// that resolves it: its package's, warned about as any command warns, or,
    /// in a workspace outside every member, the workspace's. Its lock is as it
    /// is; [`Self::repaired`] repairs it.
    ///
    /// # Errors
    ///
    /// No package or workspace holds the current directory.
    pub fn current_dir() -> Result<PathBuf, CliExit> {
        let cwd = env::current_dir()
            .map_err(|e| CliExit::error(format!("cannot get current directory: {e}")))?;
        Ok(match discover(&cwd, &Disk).map_err(CliExit::error)? {
            Some(project) => {
                emit_manifest_warnings(&project);
                unchecked_lock_dir(&project.root, &Disk)
            }
            None => absolute(&cwd)
                .ancestors()
                .find(|dir| dir.join(WORKSPACE_FILENAME).is_file())
                .ok_or_else(|| CliExit::error("no wado.toml or wado-workspace.toml found"))?
                .to_path_buf(),
        })
    }

    /// The scope of the lock in `dir`, once the lock is repaired as a build
    /// repairs it, a member's own merged in.
    ///
    /// # Errors
    ///
    /// The lock cannot be repaired, or a manifest of the scope read.
    pub async fn repaired(dir: PathBuf) -> Result<Self, CliExit> {
        repair_scope_lock(&dir, &RunCache::new())
            .await
            .map_err(CliExit::error)?;
        Self::at(dir, &Disk).map_err(CliExit::error)
    }

    /// The scope of the lock in `dir`: the workspace there, or the package,
    /// each manifest read through `files`.
    ///
    /// # Errors
    ///
    /// A manifest of the scope cannot be read.
    pub fn at(dir: PathBuf, files: &dyn PackageFiles) -> Result<Self, String> {
        let member_dirs = package_dirs(&dir, files)?;
        let member_locks = member_dirs
            .iter()
            .filter_map(|member_dir| member_lock(member_dir, files))
            .collect();
        let mut packages = Vec::with_capacity(member_dirs.len());
        for member_dir in member_dirs {
            let manifest = manifest_in(&member_dir, files)
                .map_err(|e| format!("{}: {e}", member_dir.display()))?
                .expect("a member directory holds a `wado.toml`");
            let relative = member_dir
                .strip_prefix(&dir)
                .expect("a member lies under its workspace");
            packages.push((slash_separated(relative), manifest));
        }
        Ok(Self {
            dir,
            packages,
            member_locks,
        })
    }
}

/// A package's `wado.lock`, held against every other writer until this drops.
/// A writer relying on its caller to hold the lock takes one, so it cannot be
/// called unheld.
pub(crate) struct LockFileHeld {
    _write: fs::File,
    _update: Option<fs::File>,
}

/// Hold the `wado.lock` of the package at `root`. A writer replaces the lock
/// whole, which a hold on the lock itself would not survive, so the hold is on
/// a file of its own beside it, in the package's build directory: every writer
/// of one lock meets there, whatever cache it uses. While a `wado update` of
/// another process runs, the hold waits for it: the update drops every pin
/// only a build records and records them again, so a write between the two
/// would be lost or would undo the update.
///
/// # Errors
///
/// `root` cannot be resolved, or the hold file cannot be opened or held.
pub(crate) fn hold_lock_file(root: &Path) -> Result<LockFileHeld, String> {
    Ok(LockFileHeld {
        _update: hold_against_update(root)?,
        _write: hold_beside(root, WRITE_HOLD, atomic_write::hold)?,
    })
}

/// Hold the `wado.lock` of the package at `root` against a `wado update` of
/// another process, waiting for one that runs, until this drops. A reader that
/// writes back what it read holds it from the read: an update's lock lacks
/// what only its builds record again until they have. `None` where this
/// process runs the update, or where `root` cannot be written: no process
/// writes a lock there, so none is to be waited for.
///
/// # Errors
///
/// As [`hold_lock_file`].
pub(crate) fn hold_against_update(root: &Path) -> Result<Option<fs::File>, String> {
    if lock(&UPDATING).contains(&lock_key(root)?) {
        return Ok(None);
    }
    let path = build_dir(root).join(UPDATE_HOLD);
    match atomic_write::hold_shared(&path) {
        Ok(file) => Ok(Some(file)),
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::PermissionDenied | io::ErrorKind::ReadOnlyFilesystem
            ) =>
        {
            Ok(None)
        }
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

const WRITE_HOLD: &str = "wado.lock.hold";
const UPDATE_HOLD: &str = "wado.lock.update";

fn hold_beside(
    root: &Path,
    name: &str,
    hold: fn(&Path) -> io::Result<fs::File>,
) -> Result<fs::File, String> {
    let path = build_dir(root).join(name);
    hold(&path).map_err(|e| format!("{}: {e}", path.display()))
}

/// The lock keys whose `wado update` this process runs, which its own writes
/// hold no further.
static UPDATING: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

/// The `wado update` of the `wado.lock` of the package at `root`, held against
/// every writer of another process until this drops.
pub(crate) struct UpdateHeld {
    key: String,
    _file: fs::File,
}

impl Drop for UpdateHeld {
    fn drop(&mut self) {
        lock(&UPDATING).remove(&self.key);
    }
}

/// Hold the `wado.lock` of the package at `root` for a `wado update`, for the
/// whole of its run.
///
/// # Errors
///
/// As [`hold_lock_file`].
pub(crate) fn hold_lock_for_update(root: &Path) -> Result<UpdateHeld, String> {
    let key = lock_key(root)?;
    let file = hold_beside(root, UPDATE_HOLD, atomic_write::hold)?;
    assert!(
        lock(&UPDATING).insert(key.clone()),
        "one update of a lock at a time"
    );
    Ok(UpdateHeld { key, _file: file })
}

fn lock_key(root: &Path) -> Result<String, String> {
    let root = fs::canonicalize(root).map_err(|e| format!("{}: {e}", root.display()))?;
    Ok(Integrity::of(root.as_os_str().as_encoded_bytes()).hex())
}

/// The nearest directory at or above `start_dir` holding a `wado.toml`, short
/// of one holding a `wado-workspace.toml`, which no package encloses.
pub(crate) fn package_root(start_dir: &Path, files: &dyn PackageFiles) -> Option<PathBuf> {
    let mut dir = start_dir.to_path_buf();
    loop {
        if files.find(&dir.join(MANIFEST_FILENAME)).is_some() {
            return Some(openable_dir(&dir).to_path_buf());
        }
        if files.find(&dir.join(WORKSPACE_FILENAME)).is_some() {
            return None;
        }
        dir = parent_dir(&dir)?;
    }
}

/// The `wado-workspace.toml` in `dir` itself, parsed: `None` when `dir` has none.
pub(crate) fn workspace_in(
    dir: &Path,
    files: &dyn PackageFiles,
) -> Result<Option<WorkspaceManifest>, DiscoveryError> {
    let path = dir.join(WORKSPACE_FILENAME);
    let content = match files.find(&path) {
        Some(Ok(content)) => content,
        None => return Ok(None),
        Some(Err(e)) => {
            return Err(DiscoveryError::Io(io::Error::new(
                e.kind(),
                format!("{}: {e}", path.display()),
            )));
        }
    };
    if files.find(&dir.join(MANIFEST_FILENAME)).is_some() {
        return Err(DiscoveryError::Parse(ManifestError::PackageInWorkspace));
    }
    content.parse().map(Some).map_err(DiscoveryError::Parse)
}

/// The `wado.toml` in `dir` itself, parsed: `None` when `dir` has none, an
/// error when the one there cannot be read or parsed.
pub(crate) fn manifest_in(
    dir: &Path,
    files: &dyn PackageFiles,
) -> Result<Option<Manifest>, DiscoveryError> {
    let Some(content) = files.find(&dir.join(MANIFEST_FILENAME)) else {
        return Ok(None);
    };
    let content = content.map_err(DiscoveryError::Io)?;
    resolve_manifest(dir, &content, files).map(Some)
}

/// The directory above `dir`, spelled the way `dir` is: a relative path stays
/// relative and walks past the working directory with `..`, where `pop()`
/// would stop at it. `None` at the filesystem root.
fn parent_dir(dir: &Path) -> Option<PathBuf> {
    match dir.components().next_back() {
        Some(Component::Normal(_)) => Some(dir.parent()?.to_path_buf()),
        Some(Component::RootDir | Component::Prefix(_)) => None,
        None | Some(Component::CurDir | Component::ParentDir) => {
            let above_root = fs::canonicalize(openable_dir(dir)).ok()?.parent().is_none();
            // A `..` after a named component leaves wherever that component
            // resolves to, a symlink's target included, so only dots fold.
            let only_dots = dir
                .components()
                .all(|c| matches!(c, Component::CurDir | Component::ParentDir));
            let above = dir.join("..");
            (!above_root).then(|| {
                if only_dots {
                    normalize_path(&above)
                } else {
                    above
                }
            })
        }
    }
}

/// `.` for the empty path, which `pop()` and `Path::parent` both produce. It
/// joins like `.` but opens like nothing, and a directory is made to be opened.
pub(crate) fn openable_dir(dir: &Path) -> &Path {
    if dir.as_os_str().is_empty() {
        return Path::new(".");
    }
    dir
}

/// `path` as an absolute, lexically normalized path, so two paths spelled
/// independently can be expressed against each other.
pub(crate) fn absolute(path: &Path) -> PathBuf {
    let path = openable_dir(path);
    std::path::absolute(path).map_or_else(|_| path.to_path_buf(), |p| normalize_path(&p))
}

/// Parse a member's `wado.toml`, applying `[workspace.package]` inheritance when
/// the directory belongs to a workspace; otherwise parse it standalone.
pub(crate) fn resolve_manifest(
    member_dir: &Path,
    member_content: &str,
    files: &dyn PackageFiles,
) -> Result<Manifest, DiscoveryError> {
    resolve_member_manifest(member_dir, member_content, files).map_err(DiscoveryError::Parse)
}

/// The directory of the workspace governing the package at `member_dir`, if it
/// is a workspace member. Used to gate `wado publish` to the workspace.
pub(crate) fn governing_workspace_root_dir(member_dir: &Path) -> Option<PathBuf> {
    governing_workspace(member_dir, &Disk).map(|(dir, _)| dir)
}

/// The directory a `license-file` path resolves against: the package's own root
/// when the package declares its own license slot, or the governing workspace
/// root when the `license-file` is inherited from `[workspace.package]` (per the
/// package-manifest WEP). Falls back to `package_root` when the own manifest is
/// unreadable or the package is standalone.
pub(crate) fn license_file_base_dir(package_root: &Path) -> PathBuf {
    let content = fs::read_to_string(package_root.join(MANIFEST_FILENAME)).unwrap_or_default();
    if own_manifest_declares_license_slot(&content) {
        return package_root.to_path_buf();
    }
    governing_workspace_root_dir(package_root).unwrap_or_else(|| package_root.to_path_buf())
}

/// Whether `[package]` sets `license` or `license-file` directly.
fn own_manifest_declares_license_slot(content: &str) -> bool {
    let Ok(table) = content.parse::<toml::Table>() else {
        return false;
    };
    let Some(pkg) = table.get("package").and_then(toml::Value::as_table) else {
        return false;
    };
    pkg.contains_key("license") || pkg.contains_key("license-file")
}

/// Member package directories of the workspace rooted at `root_dir`: the
/// directories below it that some `members` pattern matches and that hold a
/// `wado.toml`. The walk enters only directories a pattern leads through,
/// following symbolic links as `workspace_governs` reads a path, and never a
/// directory its own path already passed through. It lists each directory and
/// looks for each `wado.toml` through `files`.
///
/// # Errors
///
/// A directory the walk enters cannot be resolved or listed: the members it
/// holds would be missed.
pub(crate) fn workspace_member_dirs(
    root_dir: &Path,
    members: &[String],
    files: &dyn PackageFiles,
) -> Result<Vec<PathBuf>, String> {
    let patterns: Vec<PathPattern> = members
        .iter()
        .map(|m| PathPattern::parse(m).expect("a parsed workspace validated its members"))
        .collect();
    let mut dirs: Vec<PathBuf> = Vec::new();
    let mut pending: Vec<(PathBuf, Rc<Vec<PathBuf>>)> = vec![(PathBuf::new(), Rc::default())];
    while let Some((rel, passed)) = pending.pop() {
        let dir = root_dir.join(&rel);
        if !patterns.iter().any(|p| p.may_match_below(&rel)) {
            continue;
        }
        let unlisted = |e: io::Error| format!("{}: {e}", dir.display());
        let canon = fs::canonicalize(&dir).map_err(unlisted)?;
        if passed.contains(&canon) {
            continue;
        }
        let passed = Rc::new(passed.iter().cloned().chain([canon]).collect::<Vec<_>>());
        for name in files.subdirs(&dir).map_err(unlisted)? {
            let child = rel.join(&name);
            let path = dir.join(&name);
            if patterns.iter().any(|p| p.matches(&child))
                && files.find(&path.join(MANIFEST_FILENAME)).is_some()
            {
                dirs.push(path);
            }
            pending.push((child, passed.clone()));
        }
    }
    dirs.sort();
    Ok(dirs)
}

/// The kind of entry point to resolve, identified by the CM world it targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryPointKind {
    /// `wasi:cli/command` — for `wado run` and `wado build -o -` (default).
    Command,
    /// `wasi:http/service` — for `wado serve`.
    Service,
    /// The library world — for `wado wit --lib`. Its entry comes from
    /// `[package].lib` (not the `[world]` table) and the world FQ is derived
    /// from `[package]` identity rather than being a fixed WASI world.
    Lib,
}

impl EntryPointKind {
    /// The fully-qualified CM world name this entry point targets, used to look
    /// it up in the manifest's `[world]` table. `Lib` has no fixed world FQ
    /// (it is derived from `[package]`), so it returns `None`.
    #[must_use]
    pub const fn world_fq(self) -> Option<&'static str> {
        match self {
            EntryPointKind::Command => Some("wasi:cli/command"),
            EntryPointKind::Service => Some("wasi:http/service"),
            EntryPointKind::Lib => None,
        }
    }
}

/// The emitted name of a library's world — the component's anonymous root.
/// Re-exported from [`wado_compiler::wit_emit`], the single source of truth.
pub const LIB_WORLD_NAME: &str = wado_compiler::wit_emit::LIB_WORLD_NAME;

/// A library FQ `namespace:name/<segment>@version`, rejecting a package name
/// that (case-insensitively) equals the reserved [`LIB_WORLD_NAME`].
fn lib_fq(pkg: &wado_manifest::Package, segment: &str) -> Result<String, CliExit> {
    if pkg.name.eq_ignore_ascii_case(LIB_WORLD_NAME) {
        return Err(CliExit::error(format!(
            "[package].name {name:?} is reserved: a library's world is named \
             {LIB_WORLD_NAME:?}, so the default interface cannot share it",
            name = pkg.name
        )));
    }
    Ok(format!(
        "{namespace}:{name}/{segment}@{version}",
        namespace = pkg.namespace,
        name = pkg.name,
        version = pkg.version,
    ))
}

/// The library's default-interface FQ, in the `namespace:name/name@version`
/// shape — the identity consumers import.
pub fn lib_world_fq(pkg: &wado_manifest::Package) -> Result<String, CliExit> {
    lib_fq(pkg, &pkg.name)
}

/// A resolved `--lib` package: everything needed to build and emit its world.
pub struct LibTarget {
    /// Entry-point source path (`[package].lib`).
    pub entry: PathBuf,
    /// Default-interface FQ `namespace:name/name@version` — the codegen key and
    /// the identity consumers import.
    pub interface_fq: String,
}

/// Resolve the `--lib` package: its `ProjectManifest` and [`LibTarget`].
///
/// `--lib` requires a manifest (directory input or a `wado.toml` discovered
/// from the cwd); a bare `.wado` file argument is rejected because the package
/// namespace — required to form the world FQ — lives only in `[package]`. The
/// entry comes from `[package].lib`, not the `[world]` table.
pub fn resolve_lib_project(
    explicit_input: Option<String>,
    usage: &str,
) -> Result<(ProjectManifest, LibTarget), CliExit> {
    let project = if let Some(input) = explicit_input {
        let path = Path::new(&input);
        if !path.is_dir() {
            return Err(CliExit::error(
                "`--lib` requires a package directory (or a wado.toml in the \
                 current directory); a single .wado file has no [package] namespace",
            ));
        }
        load_from_dir(path).map_err(|e| match e {
            DiscoveryError::Io(io_err) if io_err.kind() == io::ErrorKind::NotFound => {
                CliExit::error(format!("no wado.toml found in directory '{input}'"))
            }
            other => CliExit::error(other),
        })?
    } else {
        let cwd = env::current_dir()
            .map_err(|e| CliExit::error(format!("cannot get current directory: {e}")))?;
        match discover(&cwd, &Disk) {
            Ok(Some(p)) => p,
            Ok(None) => {
                return Err(CliExit::error_with_usage(
                    "no input file specified and no wado.toml found",
                    usage,
                ));
            }
            Err(e) => return Err(CliExit::error(e)),
        }
    };
    emit_manifest_warnings(&project);

    let pkg = project
        .manifest
        .package
        .as_ref()
        .ok_or_else(|| CliExit::error("`--lib` requires a `[package]` section in wado.toml"))?;
    let interface_fq = lib_world_fq(pkg)?;
    let lib_rel = pkg
        .lib
        .as_deref()
        .ok_or_else(|| CliExit::error("`--lib` requires `[package].lib` in wado.toml"))?;
    let target = LibTarget {
        entry: project.root.join(lib_rel),
        interface_fq,
    };
    Ok((project, target))
}

/// Resolve the `--lib` entry point and default-interface FQ.
///
/// Returns `(entry_path, interface_fq)`.
pub fn resolve_lib_input(
    explicit_input: Option<String>,
    usage: &str,
) -> Result<(String, String), CliExit> {
    let (_, target) = resolve_lib_project(explicit_input, usage)?;
    Ok((
        target.entry.to_string_lossy().into_owned(),
        target.interface_fq,
    ))
}

/// Resolve an entry point path from a manifest.
///
/// Returns the absolute path to the entry point source file, or `None` if the
/// manifest's `[world]` table has no entry for the targeted world.
#[must_use]
pub fn resolve_entry_point(project: &ProjectManifest, kind: EntryPointKind) -> Option<PathBuf> {
    let relative = project.manifest.world_entry(kind.world_fq()?)?;
    Some(project.root.join(relative))
}

/// The inverse of [`resolve_entry_point`]: the `[world]` key whose entry is
/// `path`, or `None` when the file is no world's entry.
///
/// Paths are absolutized, so a manifest-relative entry and a cwd-relative
/// argument meet in one frame.
#[must_use]
pub fn world_declaring(project: &ProjectManifest, path: &Path) -> Option<String> {
    let target = absolutize(path);
    project
        .manifest
        .world
        .iter()
        .find(|(_, entry)| absolutize(&project.root.join(&entry.entry)) == target)
        .map(|(world, _)| world.clone())
}

/// Whether `path` is the entry `project` declares for `world`, in the frame
/// [`world_declaring`] compares in. One file may enter several worlds.
#[must_use]
pub fn declares_entry(project: &ProjectManifest, world: &str, path: &Path) -> bool {
    project
        .manifest
        .world
        .get(world)
        .is_some_and(|entry| absolutize(&project.root.join(&entry.entry)) == absolutize(path))
}

/// Load a `wado.toml` directly from `dir` (does not walk parents).
///
/// Returns an error if the directory has no `wado.toml` or the file is invalid.
fn load_from_dir(dir: &Path) -> Result<ProjectManifest, DiscoveryError> {
    let candidate = dir.join(MANIFEST_FILENAME);
    let content = fs::read_to_string(&candidate).map_err(DiscoveryError::Io)?;
    let manifest = resolve_manifest(dir, &content, &Disk)?;
    Ok(ProjectManifest {
        manifest,
        root: dir.to_path_buf(),
    })
}

// Call at a command boundary, not inside `discover`/`load_from_dir`, so commands
// that walk many directories (`wado test`, `wado format`) don't re-emit per dir.
pub fn emit_manifest_warnings(project: &ProjectManifest) {
    let path = project.root.join(MANIFEST_FILENAME);
    for w in project.manifest.warnings() {
        eprintln!("warning: {}: {w}", path.display());
    }
}

/// Resolve an entry point from a project manifest, returning a `CliExit` error
/// when the requested field is unset.
fn entry_point_or_error(
    project: &ProjectManifest,
    kind: EntryPointKind,
) -> Result<PathBuf, CliExit> {
    resolve_entry_point(project, kind).ok_or_else(|| {
        CliExit::error(format!(
            "wado.toml found but [world].\"{}\" is not set",
            kind.world_fq().unwrap_or("<library>")
        ))
    })
}

/// Resolve input file: use the explicit argument if given, otherwise discover
/// `wado.toml` and use the entry point for `kind`.
///
/// When `explicit_input` points to a directory, load `<dir>/wado.toml` and
/// resolve the entry point for `kind` (e.g. `wado run package-gale` →
/// `package-gale/src/main.wado` via `[world]."wasi:cli/command"`).
///
/// # Errors
///
/// Returns a `CliExit` if:
/// - No input file and no `wado.toml` found
/// - The explicit input is a directory without `wado.toml`
/// - `wado.toml` is found but the requested entry point is not set
/// - `wado.toml` is invalid
pub fn resolve_input(
    explicit_input: Option<String>,
    kind: EntryPointKind,
    usage: &str,
) -> Result<String, CliExit> {
    resolve_input_with_project(explicit_input, kind, usage).map(|resolved| resolved.entry)
}

/// The entry [`resolve_input`] resolves, and the project whose manifest named
/// it; `None` for a file named directly.
pub struct ResolvedInput {
    pub entry: String,
    pub project: Option<ProjectManifest>,
}

/// [`resolve_input`], keeping the project it read.
pub fn resolve_input_with_project(
    explicit_input: Option<String>,
    kind: EntryPointKind,
    usage: &str,
) -> Result<ResolvedInput, CliExit> {
    if let Some(input) = explicit_input {
        let path = Path::new(&input);
        if !path.is_dir() {
            return Ok(ResolvedInput {
                entry: input,
                project: None,
            });
        }
        let project = load_from_dir(path).map_err(|e| match e {
            DiscoveryError::Io(io_err) if io_err.kind() == io::ErrorKind::NotFound => {
                CliExit::error(format!("no wado.toml found in directory '{input}'"))
            }
            other => CliExit::error(other),
        })?;
        emit_manifest_warnings(&project);
        return named_by(project, kind);
    }

    let cwd = env::current_dir()
        .map_err(|e| CliExit::error(format!("cannot get current directory: {e}")))?;

    let project = match discover(&cwd, &Disk) {
        Ok(Some(p)) => p,
        Ok(None) => {
            return Err(CliExit::error_with_usage(
                "no input file specified and no wado.toml found",
                usage,
            ));
        }
        Err(e) => {
            return Err(CliExit::error(e));
        }
    };
    emit_manifest_warnings(&project);
    named_by(project, kind)
}

fn named_by(project: ProjectManifest, kind: EntryPointKind) -> Result<ResolvedInput, CliExit> {
    let entry = entry_point_or_error(&project, kind)?;
    Ok(ResolvedInput {
        entry: entry.to_string_lossy().into_owned(),
        project: Some(project),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::assert_matches;
    use std::fs;
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn a_lock_write_waits_for_an_update_running_elsewhere() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_path_buf();
        // What a `wado update` in another process holds, whatever its
        // `WADO_ROOT`.
        let elsewhere = atomic_write::hold(&root.join("build/wado.lock.update")).unwrap();
        let (sent, received) = mpsc::channel();
        let writer = std::thread::spawn(move || {
            let held = hold_lock_file(&root).unwrap();
            sent.send(()).unwrap();
            drop(held);
        });
        assert!(
            received.recv_timeout(Duration::from_millis(300)).is_err(),
            "a write waits while an update runs"
        );
        drop(elsewhere);
        received.recv_timeout(Duration::from_secs(30)).unwrap();
        writer.join().unwrap();
    }

    #[test]
    fn an_update_writes_the_lock_it_holds() {
        let tmp = tempfile::tempdir().unwrap();
        let _update = hold_lock_for_update(tmp.path()).unwrap();
        drop(hold_lock_file(tmp.path()).unwrap());
        drop(hold_lock_file(tmp.path()).unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn parent_dir_leaves_a_symlink_where_the_filesystem_does() {
        let tmp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(tmp.path()).unwrap();
        fs::create_dir_all(root.join("a/b/c")).unwrap();
        std::os::unix::fs::symlink(root.join("a/b/c"), root.join("link")).unwrap();
        let above = parent_dir(&root.join("link/..")).unwrap();
        assert_eq!(fs::canonicalize(above).unwrap(), root.join("a"));
    }

    #[test]
    fn parent_dir_walks_a_relative_path_past_the_working_directory() {
        assert_eq!(parent_dir(Path::new("a/b")), Some(PathBuf::from("a")));
        assert_eq!(parent_dir(Path::new("a")), Some(PathBuf::new()));
        assert_eq!(parent_dir(Path::new("")), Some(PathBuf::from("..")));
        assert_eq!(parent_dir(Path::new("..")), Some(PathBuf::from("../..")));
        assert_eq!(parent_dir(Path::new("/")), None);
    }

    // `wado format sub` walks the root this returns, so it must open.
    #[test]
    fn a_root_found_by_popping_a_relative_dir_is_openable() {
        assert_eq!(openable_dir(Path::new("")), Path::new("."));
        assert_eq!(openable_dir(Path::new("pkg")), Path::new("pkg"));
        assert_eq!(openable_dir(Path::new("/abs")), Path::new("/abs"));
        assert!(fs::read_dir(openable_dir(Path::new(""))).is_ok());
    }

    #[test]
    fn discover_in_current_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let toml = r#"
[package]
namespace = "acme"
name = "test-app"
version = "0.1.0"
command = "src/main.wado"
"#;
        fs::write(tmp.path().join("wado.toml"), toml).unwrap();

        let result = discover(tmp.path(), &Disk).unwrap().unwrap();
        assert_eq!(result.root, tmp.path());
        let pkg = result.manifest.package.as_ref().unwrap();
        assert_eq!(pkg.name, "test-app");
    }

    #[test]
    fn discover_in_parent_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let toml = r#"
[package]
namespace = "acme"
name = "parent-app"
version = "0.1.0"
command = "src/main.wado"
"#;
        fs::write(tmp.path().join("wado.toml"), toml).unwrap();

        let subdir = tmp.path().join("src").join("deep");
        fs::create_dir_all(&subdir).unwrap();

        let result = discover(&subdir, &Disk).unwrap().unwrap();
        assert_eq!(result.root, tmp.path());
    }

    /// A directory above the temporary one may hold a `wado.toml`, so only
    /// what lies inside it is asserted.
    #[test]
    fn discover_finds_no_manifest_where_there_is_none() {
        let tmp = tempfile::tempdir().unwrap();
        let subdir = tmp.path().join("no-manifest");
        fs::create_dir_all(&subdir).unwrap();

        let found = discover(&subdir, &Disk).unwrap();
        assert!(found.is_none_or(|manifest| !manifest.root.starts_with(tmp.path())));
    }

    #[test]
    fn discover_returns_error_on_invalid_toml() {
        let tmp = tempfile::tempdir().unwrap();
        fs::write(tmp.path().join("wado.toml"), "invalid [[[toml").unwrap();

        let err = discover(tmp.path(), &Disk).unwrap_err();
        assert_matches!(err, DiscoveryError::Parse(_));
    }

    #[test]
    fn resolve_entry_point_command() {
        let tmp = tempfile::tempdir().unwrap();
        let toml = r#"
[package]
namespace = "acme"
name = "app"
version = "0.1.0"

[world]
"wasi:cli/command" = "src/main.wado"
"wasi:http/service" = "src/server.wado"
"#;
        fs::write(tmp.path().join("wado.toml"), toml).unwrap();

        let project = discover(tmp.path(), &Disk).unwrap().unwrap();
        assert_eq!(
            resolve_entry_point(&project, EntryPointKind::Command),
            Some(tmp.path().join("src/main.wado"))
        );
        assert_eq!(
            resolve_entry_point(&project, EntryPointKind::Service),
            Some(tmp.path().join("src/server.wado"))
        );
    }

    #[test]
    fn resolve_input_directory_arg_command() {
        let tmp = tempfile::tempdir().unwrap();
        let toml = r#"
[package]
namespace = "acme"
name = "app"
version = "0.1.0"

[world]
"wasi:cli/command" = "src/main.wado"
"#;
        fs::write(tmp.path().join("wado.toml"), toml).unwrap();

        let dir_arg = tmp.path().to_string_lossy().into_owned();
        let resolved = resolve_input(Some(dir_arg), EntryPointKind::Command, "usage").unwrap();
        assert_eq!(
            resolved,
            tmp.path()
                .join("src/main.wado")
                .to_string_lossy()
                .into_owned()
        );
    }

    #[test]
    fn resolve_input_directory_arg_without_manifest() {
        let tmp = tempfile::tempdir().unwrap();
        let subdir = tmp.path().join("no-manifest");
        fs::create_dir_all(&subdir).unwrap();

        let err = resolve_input(
            Some(subdir.to_string_lossy().into_owned()),
            EntryPointKind::Command,
            "usage",
        )
        .unwrap_err();
        assert!(err.message.contains("no wado.toml found"));
    }

    #[test]
    fn resolve_input_directory_arg_missing_entry_point() {
        let tmp = tempfile::tempdir().unwrap();
        let toml = r#"
[package]
namespace = "acme"
name = "app"
version = "0.1.0"

[world]
"wasi:cli/command" = "src/main.wado"
"#;
        fs::write(tmp.path().join("wado.toml"), toml).unwrap();

        let err = resolve_input(
            Some(tmp.path().to_string_lossy().into_owned()),
            EntryPointKind::Service,
            "usage",
        )
        .unwrap_err();
        assert!(
            err.message
                .contains("[world].\"wasi:http/service\" is not set")
        );
    }

    #[test]
    fn resolve_input_file_path_passthrough() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("main.wado");
        fs::write(&file, "").unwrap();

        let file_arg = file.to_string_lossy().into_owned();
        let resolved =
            resolve_input(Some(file_arg.clone()), EntryPointKind::Command, "usage").unwrap();
        assert_eq!(resolved, file_arg);
    }

    #[test]
    fn lib_world_fq_from_package() {
        let toml = r#"
[package]
namespace = "wado"
name = "cm-catalog-min"
version = "0.1.0"
lib = "src/lib.wado"
"#;
        let m = toml.parse::<Manifest>().unwrap();
        let fq = lib_world_fq(m.package.as_ref().unwrap()).unwrap();
        assert_eq!(fq, "wado:cm-catalog-min/cm-catalog-min@0.1.0");
    }

    #[test]
    fn lib_fq_rejects_reserved_root_package_name_any_case() {
        for name in ["root", "Root", "ROOT"] {
            let toml = format!(
                "[package]\nnamespace = \"wado\"\nname = \"{name}\"\nversion = \"0.1.0\"\nlib = \"src/lib.wado\"\n"
            );
            let m = toml.parse::<Manifest>().unwrap();
            let pkg = m.package.as_ref().unwrap();
            let iface_err = lib_world_fq(pkg).unwrap_err();
            assert!(
                iface_err.message.contains("reserved"),
                "{}",
                iface_err.message
            );
        }
    }

    #[test]
    fn resolve_lib_input_resolves_entry_and_world() {
        let tmp = tempfile::tempdir().unwrap();
        let toml = r#"
[package]
namespace = "wado"
name = "mylib"
version = "0.2.0"
lib = "src/lib.wado"
"#;
        fs::write(tmp.path().join("wado.toml"), toml).unwrap();

        let (entry, world) =
            resolve_lib_input(Some(tmp.path().to_string_lossy().into_owned()), "usage").unwrap();
        assert_eq!(
            entry,
            tmp.path()
                .join("src/lib.wado")
                .to_string_lossy()
                .into_owned()
        );
        assert_eq!(world, "wado:mylib/mylib@0.2.0");
    }

    #[test]
    fn resolve_lib_input_requires_lib_field() {
        let tmp = tempfile::tempdir().unwrap();
        let toml = r#"
[package]
namespace = "wado"
name = "mylib"
version = "0.2.0"
"#;
        fs::write(tmp.path().join("wado.toml"), toml).unwrap();

        let err = resolve_lib_input(Some(tmp.path().to_string_lossy().into_owned()), "usage")
            .unwrap_err();
        assert!(err.message.contains("[package].lib"), "{}", err.message);
    }

    #[test]
    fn resolve_lib_input_rejects_single_file() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("lib.wado");
        fs::write(&file, "").unwrap();
        let err =
            resolve_lib_input(Some(file.to_string_lossy().into_owned()), "usage").unwrap_err();
        assert!(err.message.contains("package directory"), "{}", err.message);
    }

    #[test]
    fn resolve_entry_point_missing_field() {
        let tmp = tempfile::tempdir().unwrap();
        let toml = r#"
[package]
namespace = "acme"
name = "app"
version = "0.1.0"

[world]
"wasi:cli/command" = "src/main.wado"
"#;
        fs::write(tmp.path().join("wado.toml"), toml).unwrap();

        let project = discover(tmp.path(), &Disk).unwrap().unwrap();
        assert!(resolve_entry_point(&project, EntryPointKind::Service).is_none());
    }

    const WS_ROOT: &str = r#"
[workspace]
members = ["packages/*"]

[workspace.package]
version = "0.1.0"
repository = "https://github.com/org/monorepo"
namespace = "org"
license = "MIT"
authors = ["Alice"]
"#;

    fn write(path: &Path, content: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    #[test]
    fn member_inherits_workspace_metadata_via_discovery() {
        let tmp = tempfile::tempdir().unwrap();
        write(&tmp.path().join(WORKSPACE_FILENAME), WS_ROOT);
        let member_dir = tmp.path().join("packages/core");
        write(
            &member_dir.join("wado.toml"),
            "[package]\nname = \"core\"\nlib = \"src/lib.wado\"\n",
        );
        let project = discover(&member_dir, &Disk).unwrap().unwrap();
        let pkg = project.manifest.package.unwrap();
        assert_eq!(pkg.name, "core");
        assert_eq!(pkg.version, "0.1.0");
        assert_eq!(pkg.namespace, "org");
        assert_eq!(pkg.license.as_deref(), Some("MIT"));
    }

    #[test]
    fn a_manifest_beside_a_workspace_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        write(&tmp.path().join(WORKSPACE_FILENAME), WS_ROOT);
        write(
            &tmp.path().join("wado.toml"),
            "[package]\nname = \"root-pkg\"\nversion = \"0.1.0\"\n",
        );
        let refused = |err: DiscoveryError| {
            matches!(
                err,
                DiscoveryError::Parse(ManifestError::PackageInWorkspace)
            )
        };
        assert!(refused(discover(tmp.path(), &Disk).unwrap_err()));
        assert!(refused(workspace_in(tmp.path(), &Disk).unwrap_err()));
    }

    #[test]
    fn no_package_encloses_a_file_under_a_workspace() {
        let tmp = tempfile::tempdir().unwrap();
        write(
            &tmp.path().join("wado.toml"),
            "[package]\nname = \"outer\"\n",
        );
        let workspace = tmp.path().join("ws");
        write(&workspace.join(WORKSPACE_FILENAME), WS_ROOT);
        fs::create_dir_all(workspace.join("tools")).unwrap();
        assert_eq!(package_root(&workspace.join("tools"), &Disk), None);
    }

    #[test]
    fn governing_workspace_root_dir_identifies_root_for_member() {
        let tmp = tempfile::tempdir().unwrap();
        write(&tmp.path().join(WORKSPACE_FILENAME), WS_ROOT);
        let member_dir = tmp.path().join("packages/core");
        write(
            &member_dir.join("wado.toml"),
            "[package]\nname = \"core\"\nlib = \"src/lib.wado\"\n",
        );
        assert_eq!(
            governing_workspace_root_dir(&member_dir).as_deref(),
            Some(tmp.path())
        );
    }

    #[test]
    fn governing_workspace_root_dir_none_for_standalone() {
        let tmp = tempfile::tempdir().unwrap();
        write(
            &tmp.path().join("wado.toml"),
            "[package]\nnamespace = \"acme\"\nname = \"solo\"\nversion = \"0.1.0\"\nlib = \"src/lib.wado\"\n",
        );
        assert!(governing_workspace_root_dir(tmp.path()).is_none());
    }

    #[test]
    fn workspace_member_dirs_expands_globs() {
        let tmp = tempfile::tempdir().unwrap();
        write(&tmp.path().join(WORKSPACE_FILENAME), WS_ROOT);
        write(
            &tmp.path().join("packages/a/wado.toml"),
            "[package]\nname = \"a\"\n",
        );
        write(
            &tmp.path().join("packages/b/wado.toml"),
            "[package]\nname = \"b\"\n",
        );
        fs::create_dir_all(tmp.path().join("packages/empty")).unwrap();
        let dirs = workspace_member_dirs(tmp.path(), &["packages/*".to_string()], &Disk).unwrap();
        assert_eq!(
            dirs,
            vec![tmp.path().join("packages/a"), tmp.path().join("packages/b")]
        );
    }

    // The root is a place on disk, not part of the pattern, so a `[` or a `*`
    // in it is just a character.
    #[test]
    fn workspace_member_dirs_takes_the_root_literally() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("ws[1]*");
        write(
            &root.join("packages/a/wado.toml"),
            "[package]\nname = \"a\"\n",
        );
        let dirs = workspace_member_dirs(&root, &["packages/*".to_string()], &Disk).unwrap();
        assert_eq!(dirs, vec![root.join("packages/a")]);
    }

    #[test]
    fn workspace_member_dirs_reaches_any_depth_through_a_double_star() {
        let tmp = tempfile::tempdir().unwrap();
        for member in ["packages/a", "packages/group/b"] {
            write(
                &tmp.path().join(member).join("wado.toml"),
                "[package]\nname = \"m\"\n",
            );
        }
        let dirs = workspace_member_dirs(tmp.path(), &["packages/**".to_string()], &Disk).unwrap();
        assert_eq!(
            dirs,
            vec![
                tmp.path().join("packages/a"),
                tmp.path().join("packages/group/b")
            ]
        );
    }

    // A member reached through a symbolic link is a member, as
    // `workspace_governs` reads its path; a link back up is entered once.
    #[cfg(unix)]
    #[test]
    fn workspace_member_dirs_follows_symbolic_links_once() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write(
            &root.join("shared/a/wado.toml"),
            "[package]\nname = \"a\"\n",
        );
        fs::create_dir_all(root.join("packages")).unwrap();
        std::os::unix::fs::symlink(root.join("shared/a"), root.join("packages/a")).unwrap();
        std::os::unix::fs::symlink(root, root.join("packages/loop")).unwrap();
        let dirs = workspace_member_dirs(root, &["packages/**".to_string()], &Disk).unwrap();
        assert_eq!(dirs, vec![root.join("packages/a")]);
    }

    // Two links to one directory are two paths, and each is matched.
    #[cfg(unix)]
    #[test]
    fn workspace_member_dirs_matches_each_alias_of_a_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        for member in ["shared/x", "shared/y"] {
            write(
                &root.join(member).join("wado.toml"),
                "[package]\nname = \"m\"\n",
            );
        }
        std::os::unix::fs::symlink(root.join("shared"), root.join("a")).unwrap();
        std::os::unix::fs::symlink(root.join("shared"), root.join("b")).unwrap();
        let dirs =
            workspace_member_dirs(root, &["a/x".to_string(), "b/y".to_string()], &Disk).unwrap();
        assert_eq!(dirs, vec![root.join("a/x"), root.join("b/y")]);
    }

    const WS_ROOT_LICENSE_FILE: &str = r#"
[workspace]
members = ["packages/*"]

[workspace.package]
version = "0.1.0"
repository = "https://github.com/org/monorepo"
namespace = "org"
license-file = "COMPANY-LICENSE.txt"
authors = ["Alice"]
"#;

    #[test]
    fn license_file_base_dir_standalone_uses_package_root() {
        let tmp = tempfile::tempdir().unwrap();
        write(
            &tmp.path().join("wado.toml"),
            "[package]\nnamespace = \"acme\"\nname = \"solo\"\nversion = \"0.1.0\"\nlicense-file = \"LICENSE\"\n",
        );
        assert_eq!(license_file_base_dir(tmp.path()), tmp.path());
    }

    #[test]
    fn license_file_base_dir_inherited_uses_workspace_root() {
        let tmp = tempfile::tempdir().unwrap();
        write(&tmp.path().join(WORKSPACE_FILENAME), WS_ROOT_LICENSE_FILE);
        let member_dir = tmp.path().join("packages/core");
        write(
            &member_dir.join("wado.toml"),
            "[package]\nname = \"core\"\nlib = \"src/lib.wado\"\n",
        );
        // No license slot of its own, so it inherits the workspace's.
        assert_eq!(license_file_base_dir(&member_dir), tmp.path());
    }

    #[test]
    fn license_file_base_dir_member_own_license_file_uses_member() {
        let tmp = tempfile::tempdir().unwrap();
        write(&tmp.path().join(WORKSPACE_FILENAME), WS_ROOT_LICENSE_FILE);
        let member_dir = tmp.path().join("packages/core");
        write(
            &member_dir.join("wado.toml"),
            "[package]\nname = \"core\"\nlib = \"src/lib.wado\"\nlicense-file = \"OWN-LICENSE\"\n",
        );
        assert_eq!(license_file_base_dir(&member_dir), member_dir);
    }

    #[test]
    fn non_member_directory_does_not_inherit() {
        let tmp = tempfile::tempdir().unwrap();
        write(&tmp.path().join(WORKSPACE_FILENAME), WS_ROOT);
        let outside = tmp.path().join("tools/helper");
        write(
            &outside.join("wado.toml"),
            "[package]\nname = \"helper\"\nlib = \"src/lib.wado\"\n",
        );
        let err = discover(&outside, &Disk).unwrap_err();
        assert_matches!(
            &err,
            DiscoveryError::Parse(e)
                if matches!(e, wado_manifest::ManifestError::MissingField { field, .. } if field == "version")
        );
    }
}
