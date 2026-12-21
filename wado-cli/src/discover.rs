//! Source discovery for `wado test`, `wado format` and `wado query`, respecting
//! package boundaries, ignore rules and caller filters.

use std::ffi::OsString;
use std::fs;
use std::io;
use std::marker::PhantomData;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use wado_compiler::hashmap::{IndexMap, IndexSet};
use wado_lsp::host::discovery::Disk;
use wado_manifest::Manifest;
use wado_path_pattern::{PathPattern, PathPatternError, Subpath, WadoPath};

use crate::args::CliExit;
use crate::git;
use crate::manifest::{self as project_manifest, absolute};

/// Which filter layer a [`GlobSet`] is, selecting only its error variant.
pub trait GlobRole {
    fn invalid(pattern: String, source: PathPatternError) -> WalkError;
}

/// `[test].exclude` / `[format].exclude` / `--exclude`.
#[derive(Debug)]
pub struct Exclude;

/// `[test].include` / `[format].include`: overrides that survive the exclude layer.
#[derive(Debug)]
pub struct Include;

impl GlobRole for Exclude {
    fn invalid(pattern: String, source: PathPatternError) -> WalkError {
        WalkError::InvalidExclude { pattern, source }
    }
}

impl GlobRole for Include {
    fn invalid(pattern: String, source: PathPatternError) -> WalkError {
        WalkError::InvalidInclude { pattern, source }
    }
}

/// The compiled path patterns of one filter layer.
#[derive(Debug)]
pub struct GlobSet<R> {
    patterns: Vec<PathPattern>,
    role: PhantomData<R>,
}

impl<R> Default for GlobSet<R> {
    fn default() -> Self {
        Self {
            patterns: Vec::new(),
            role: PhantomData,
        }
    }
}

impl<R: GlobRole> GlobSet<R> {
    /// Compile every glob in `patterns`. Errors carry the user-supplied
    /// source string so the CLI can name the pattern that failed.
    pub fn compile<S: AsRef<str>>(patterns: &[S]) -> Result<Self, WalkError> {
        let compiled = patterns
            .iter()
            .map(|raw| {
                let raw = raw.as_ref();
                PathPattern::parse(raw).map_err(|e| R::invalid(raw.to_string(), e))
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self {
            patterns: compiled,
            role: PhantomData,
        })
    }

    /// True when `path` matches any pattern.
    pub fn matches(&self, path: &Subpath) -> bool {
        self.patterns.iter().any(|p| p.matches(path))
    }

    /// True when `path`, a host path below the base the patterns are written
    /// against, matches any pattern. A name the fold refuses, a file `C:x` at
    /// the base, matches none.
    pub fn matches_path(&self, path: &Path) -> bool {
        WadoPath::of_host(path).is_ok_and(|path| {
            self.matches(&Subpath::try_from(path).expect("the path lies below the base"))
        })
    }

    /// True when no patterns were compiled. Asked of the include layer: with
    /// no includes, exclude prunes whole directories; with any, an excluded
    /// directory must still be descended in case it holds an included file.
    pub fn is_empty(&self) -> bool {
        self.patterns.is_empty()
    }
}

pub type ExcludeSet = GlobSet<Exclude>;
pub type IncludeSet = GlobSet<Include>;

#[derive(Debug)]
pub enum WalkError {
    /// I/O failure on a specific filesystem entry (broken symlink,
    /// permission denied, race with deletion, ...). The path is captured
    /// so the runner can report exactly which entry failed.
    Io { path: PathBuf, source: io::Error },
    InvalidExclude {
        pattern: String,
        source: PathPatternError,
    },
    InvalidInclude {
        pattern: String,
        source: PathPatternError,
    },
    /// Asking git what it ignores failed.
    Git(String),
}

impl std::fmt::Display for WalkError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WalkError::Io { path, source } => {
                write!(f, "io error reading {}: {source}", path.display())
            }
            WalkError::InvalidExclude { pattern, source } => {
                write!(f, "invalid exclude pattern {pattern:?}: {source}")
            }
            WalkError::InvalidInclude { pattern, source } => {
                write!(f, "invalid include pattern {pattern:?}: {source}")
            }
            WalkError::Git(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for WalkError {}

/// Result of a package-rooted discovery walk.
#[derive(Debug, Default)]
struct DiscoveryResult {
    /// `*.wado` files belonging to this package, sorted.
    files: Vec<PathBuf>,
    /// `*.md` files belonging to this package, sorted.
    markdown: Vec<PathBuf>,
    /// Sub-directories skipped because they contain their own `wado.toml`.
    /// [`discover_tree`] recurses into them as separate package contexts.
    subpackages: Vec<PathBuf>,
}

/// Discover all `*.wado` files reachable from `root`.
///
/// `excludes` are path patterns matched against paths relative to `root`, and
/// `command_line`'s against each path as it is returned. Returned paths are
/// absolute (relative to whatever `root` was given) and sorted for stable
/// output. Returned sub-package roots are sorted as well.
#[expect(
    clippy::disallowed_methods,
    reason = "the visited set guards against a link back up, so it holds where each directory really is"
)]
fn discover_wado_files(
    root: &Path,
    excludes: &ExcludeSet,
    includes: &IncludeSet,
    command_line: Option<&CommandLinePatterns>,
    listings: &mut GitListings,
) -> Result<DiscoveryResult, WalkError> {
    let walk_root = fs::canonicalize(root).map_err(|source| WalkError::Io {
        path: root.to_path_buf(),
        source,
    })?;
    let mut visited: IndexSet<PathBuf> = IndexSet::default();
    visited.insert(walk_root.clone());

    let mut result = DiscoveryResult::default();
    let git = match checkout_root(&walk_root) {
        Some(checkout) => listings.root_scope(checkout, &walk_root)?,
        None => None,
    };
    let walk = Walk {
        root: &walk_root,
        shown_root: root,
        excludes,
        includes,
        command_line,
    };
    walk_dir(
        &walk,
        &walk_root,
        git.as_ref(),
        listings,
        &mut visited,
        &mut result,
    )?;

    for list in [
        &mut result.files,
        &mut result.markdown,
        &mut result.subpackages,
    ] {
        for path in list.iter_mut() {
            *path = walk.shown(path);
        }
        list.sort();
    }
    Ok(result)
}

/// What a walk holds fixed from its root down.
struct Walk<'a> {
    /// Where the root really is, which the walk reads from.
    root: &'a Path,
    /// The root as the caller named it, which the returned paths start with.
    shown_root: &'a Path,
    excludes: &'a ExcludeSet,
    includes: &'a IncludeSet,
    command_line: Option<&'a CommandLinePatterns>,
}

impl Walk<'_> {
    /// `path`, reached from [`Self::root`], as it is returned.
    fn shown(&self, path: &Path) -> PathBuf {
        self.shown_root.join(
            path.strip_prefix(self.root)
                .expect("walk stays under its root"),
        )
    }
}

/// `git` is what git keeps where `dir` lies, or `None` where git does not
/// speak: outside a checkout, or below a symbolic link.
#[expect(
    clippy::disallowed_methods,
    reason = "the visited set guards against a link back up, so it holds where each directory really is"
)]
fn walk_dir(
    walk: &Walk<'_>,
    dir: &Path,
    git: Option<&GitScope>,
    listings: &mut GitListings,
    visited: &mut IndexSet<PathBuf>,
    out: &mut DiscoveryResult,
) -> Result<(), WalkError> {
    let mut entries: Vec<_> = fs::read_dir(dir)
        .map_err(|source| WalkError::Io {
            path: dir.to_path_buf(),
            source,
        })?
        .filter_map(Result::ok)
        .collect();
    entries.sort_by_key(std::fs::DirEntry::file_name);

    for entry in entries {
        let path = entry.path();
        let name = entry.file_name();
        let name_str = name.to_string_lossy();

        if name_str.starts_with('.') {
            continue;
        }

        let Some(metadata) = entry_metadata(&path)? else {
            continue;
        };
        let is_dir = metadata.is_dir();

        if git.is_some_and(|scope| !scope.keeps(&path)) {
            continue;
        }

        // The command line's `--exclude` prunes before the package's
        // patterns, and no `[test].include` carves a file back out of it.
        if walk
            .command_line
            .is_some_and(|command_line| command_line.excludes(&walk.shown(&path)))
        {
            continue;
        }

        // Apply `[test].exclude`. With no `[test].include` patterns this is
        // straightforward: a matching path (file or directory) is pruned.
        // When `include` patterns are present they "carve out" excluded
        // regions, so excluded directories must still be descended (any
        // depth, since includes use globs); only files matched by exclude
        // *without* also matching include are dropped.
        //
        // `excluded_descend` records that we entered an excluded directory
        // only because the include set might match something inside it.
        // In that state we still walk for include-matching files, but we
        // do **not** record the directory as a sub-package boundary: the
        // user's `exclude` overrides cross-package recursion regardless of
        // what include patterns this package declares.
        let mut excluded_descend = false;
        if let Ok(rel) = path.strip_prefix(walk.root)
            && walk.excludes.matches_path(rel)
            && !walk.includes.matches_path(rel)
        {
            if is_dir && !walk.includes.is_empty() {
                excluded_descend = true;
            } else {
                continue;
            }
        }

        if is_dir {
            // Nested wado.toml: separate package boundary; record it for the
            // caller to recurse into and do not enter it ourselves.
            //
            // Skip the boundary check when we're only descending under
            // `excluded_descend`: the parent excluded this subtree, so the
            // sub-package shouldn't be queued for its own `wado test` run.
            if !excluded_descend && path.join("wado.toml").is_file() {
                out.subpackages.push(path);
                continue;
            }

            if let Ok(canon) = fs::canonicalize(&path)
                && !visited.insert(canon)
            {
                continue;
            }

            let below = if entry.file_type().is_ok_and(|t| t.is_symlink()) {
                None
            } else if path.join(".git").exists() {
                listings.scope(&path, &path)?
            } else {
                git.cloned()
            };
            walk_dir(walk, &path, below.as_ref(), listings, visited, out)?;
        } else if path.extension().is_some_and(|ext| ext == "wado") {
            out.files.push(path);
        } else if path.extension().is_some_and(|ext| ext == "md") {
            out.markdown.push(path);
        }
    }
    Ok(())
}

/// The entry's metadata, or `None` for a symlink to nothing — which names no
/// file to discover. A permission or a racing delete is still an error.
fn entry_metadata(path: &Path) -> Result<Option<fs::Metadata>, WalkError> {
    match fs::metadata(path) {
        Ok(metadata) => Ok(Some(metadata)),
        Err(source) => {
            if fs::symlink_metadata(path).is_ok_and(|m| m.is_symlink()) {
                return Ok(None);
            }
            Err(WalkError::Io {
                path: path.to_path_buf(),
                source,
            })
        }
    }
}

// ---------------------------------------------------------------------------
// Directory expansion
// ---------------------------------------------------------------------------

/// One package reached by a directory walk, and the `*.wado` and `*.md` files
/// it owns.
#[derive(Debug)]
pub struct PackageFiles {
    pub root: PathBuf,
    pub files: Vec<PathBuf>,
    pub markdown: Vec<PathBuf>,
}

/// What a walk leaves out: a package's own patterns, and the command line's.
#[derive(Clone, Copy)]
pub struct Filters<'a> {
    /// Asked once per package root reached, because the globs are written
    /// relative to it. A subcommand's implementation is one [`filters_at`]
    /// call.
    package: &'a dyn Fn(&Path) -> Result<(ExcludeSet, IncludeSet), CliExit>,
    command_line: Option<&'a CommandLinePatterns>,
}

impl<'a> Filters<'a> {
    pub fn package(
        package: &'a dyn Fn(&Path) -> Result<(ExcludeSet, IncludeSet), CliExit>,
    ) -> Self {
        Self {
            package,
            command_line: None,
        }
    }

    /// These filters, and `command_line`'s `--exclude` too.
    #[must_use]
    pub fn and(self, command_line: Option<&'a CommandLinePatterns>) -> Self {
        Self {
            command_line,
            ..self
        }
    }
}

/// The compiled filters for the package rooted exactly at `pkg_root`: its
/// manifest's `section`, plus the subcommand's own `extra_excludes`. A
/// manifest found only in an ancestor governs a different root, so it is not
/// read here.
pub fn filters_at<S: AsRef<str>>(
    pkg_root: &Path,
    section: impl Fn(&Manifest) -> (&[String], &[String]),
    extra_excludes: &[S],
) -> Result<(ExcludeSet, IncludeSet), CliExit> {
    let manifest = match project_manifest::discover(pkg_root, &Disk) {
        Ok(Some(project)) if project.root == pkg_root => Some(project.manifest),
        Ok(_) => None,
        Err(e) => return Err(CliExit::error(e)),
    };
    let none: &[String] = &[];
    let (exclude, include) = manifest.as_ref().map_or((none, none), section);
    let excludes: Vec<&str> = exclude
        .iter()
        .map(String::as_str)
        .chain(extra_excludes.iter().map(AsRef::as_ref))
        .collect();
    Ok((
        ExcludeSet::compile(&excludes).map_err(CliExit::error)?,
        IncludeSet::compile(include).map_err(CliExit::error)?,
    ))
}

/// Filters that drop nothing, for a caller that must see what a package
/// excludes. What git ignores, and submodules, still prune: they hide a file
/// from the repository, not from one subcommand.
pub fn no_filters(_pkg_root: &Path) -> Result<(ExcludeSet, IncludeSet), CliExit> {
    Ok((ExcludeSet::default(), IncludeSet::default()))
}

/// Cargo-workspace-style walk from `root`: one entry for `root` itself, then
/// one per transitively discovered sub-package, depth-first and root-first.
pub fn discover_tree(root: &Path, filters: Filters<'_>) -> Result<Vec<PackageFiles>, CliExit> {
    let mut packages = Vec::new();
    let mut listings = GitListings::default();
    let mut queue = vec![root.to_path_buf()];
    while let Some(pkg_root) = queue.pop() {
        let result = walk_package(&pkg_root, filters, &mut listings)?;
        queue.extend(result.subpackages.into_iter().rev());
        packages.push(PackageFiles {
            root: pkg_root,
            files: result.files,
            markdown: result.markdown,
        });
    }
    Ok(packages)
}

/// The `*.wado` files of the package at `root`, its sub-packages left out.
pub fn package_files(root: &Path, filters: Filters<'_>) -> Result<Vec<PathBuf>, CliExit> {
    Ok(walk_package(root, filters, &mut GitListings::default())?.files)
}

fn walk_package(
    root: &Path,
    filters: Filters<'_>,
    listings: &mut GitListings,
) -> Result<DiscoveryResult, CliExit> {
    let (excludes, includes) = (filters.package)(root)?;
    discover_wado_files(root, &excludes, &includes, filters.command_line, listings)
        .map_err(CliExit::error)
}

/// The `*.wado` files one directory argument expands to. Matching nothing is
/// an error: silence cannot distinguish an over-eager filter from an empty tree.
pub fn files_in_dir(dir: &Path, filters: Filters<'_>) -> Result<Vec<PathBuf>, CliExit> {
    let (files, _) = walk_sources(dir, filters)?;
    if files.is_empty() {
        return Err(found_nothing(dir, ".wado files"));
    }
    Ok(files)
}

/// The `*.wado` and the `*.md` files one directory argument expands to, for
/// `wado test`, which reads both. Matching neither is an error, as in
/// [`files_in_dir`].
pub fn sources_in_dir(
    dir: &Path,
    filters: Filters<'_>,
) -> Result<(Vec<PathBuf>, Vec<PathBuf>), CliExit> {
    let (files, markdown) = walk_sources(dir, filters)?;
    if files.is_empty() && markdown.is_empty() {
        return Err(found_nothing(dir, ".wado or .md files"));
    }
    Ok((files, markdown))
}

fn walk_sources(dir: &Path, filters: Filters<'_>) -> Result<(Vec<PathBuf>, Vec<PathBuf>), CliExit> {
    let (files, markdown): (Vec<_>, Vec<_>) = discover_dir(dir, filters)?
        .into_iter()
        .map(|pkg| (pkg.files, pkg.markdown))
        .unzip();
    Ok((
        files.into_iter().flatten().collect(),
        markdown.into_iter().flatten().collect(),
    ))
}

fn found_nothing(dir: &Path, what: &str) -> CliExit {
    CliExit::error(format!("no {what} found in directory '{}'", dir.display()))
}

/// Expand one directory argument. A `dir` inside a package is walked from that
/// package, so its root-relative globs match as authored, then narrowed back to
/// `dir`; a package root, or a `dir` outside any package, is walked directly.
fn discover_dir(dir: &Path, filters: Filters<'_>) -> Result<Vec<PackageFiles>, CliExit> {
    let enclosing = match project_manifest::discover(dir, &Disk) {
        Ok(project) => project.map(|p| p.root),
        Err(e) => return Err(CliExit::error(e)),
    };
    match enclosing {
        Some(pkg_root) if pkg_root != dir => {
            Ok(retain_under(discover_tree(&pkg_root, filters)?, dir))
        }
        Some(_) | None => discover_tree(dir, filters),
    }
}

/// `p` folded as a Wado path, the shape `wado test`'s `--filter` and the
/// `exclude` patterns are matched against. A name the fold refuses, a file
/// `C:x` at the top of a relative walk, is shown as the host wrote it.
pub fn display_path(p: &Path) -> String {
    WadoPath::of_host(p).map_or_else(|_| p.display().to_string(), WadoPath::into_string)
}

/// `--filter` and `--exclude`: path patterns read from the working directory,
/// as a pattern on the command line reads from where it is typed. A file
/// outside that directory is an error, since no pattern written there reaches
/// it.
pub struct CommandLinePatterns {
    filters: Vec<PathPattern>,
    excludes: ExcludeSet,
    base: WorkingDir,
}

impl CommandLinePatterns {
    /// The patterns, or `None` where neither list holds one: then nothing is
    /// read from the working directory.
    pub fn parse(filters: &[String], excludes: &[String]) -> Result<Option<Self>, CliExit> {
        if filters.is_empty() && excludes.is_empty() {
            return Ok(None);
        }
        Self::at(filters, excludes, WorkingDir::current()?).map(Some)
    }

    fn at(filters: &[String], excludes: &[String], base: WorkingDir) -> Result<Self, CliExit> {
        let filters = filters
            .iter()
            .map(|s| {
                PathPattern::parse(s)
                    .map_err(|e| CliExit::error(format!("invalid --filter pattern {s:?}: {e}")))
            })
            .collect::<Result<_, _>>()?;
        Ok(Self {
            filters,
            excludes: ExcludeSet::compile(excludes).map_err(CliExit::error)?,
            base,
        })
    }

    /// Keep the files that some filter matches, where any is given, and that
    /// no exclude does. A walk has already left out what an exclude matches;
    /// this also reaches a file the command line names.
    pub fn retain<P: AsRef<Path>>(&self, files: &mut Vec<P>) -> Result<(), CliExit> {
        let mut kept = Vec::with_capacity(files.len());
        for file in files.drain(..) {
            if self.keeps(file.as_ref()).map_err(CliExit::error)? {
                kept.push(file);
            }
        }
        *files = kept;
        Ok(())
    }

    fn keeps(&self, file: &Path) -> Result<bool, String> {
        let path = self.base.subpath(file)?;
        let wanted = self.filters.is_empty() || self.filters.iter().any(|p| p.matches(&path));
        Ok(wanted && !self.excludes.matches(&path))
    }

    /// Whether an exclude matches `path`, a file or a directory a walk
    /// reached. A path outside the working directory matches none: a walk
    /// from a package root above it reaches one only to narrow it away, and
    /// [`Self::retain`] refuses one that stays.
    fn excludes(&self, path: &Path) -> bool {
        self.base
            .subpath(path)
            .is_ok_and(|path| self.excludes.matches(&path))
    }
}

/// The working directory: where the operating system says it is, and where
/// `$PWD` says it is when that is another spelling of it, through a symbolic
/// link, since a path the shell expands spells it so.
struct WorkingDir {
    physical: WadoPath,
    logical: Option<WadoPath>,
}

impl WorkingDir {
    fn current() -> Result<Self, CliExit> {
        let physical = crate::init::current_dir()?;
        let logical = std::env::var_os("PWD").map(PathBuf::from);
        Ok(Self::at(&physical, logical.as_deref()))
    }

    /// `physical`, and `logical` where it names the same directory.
    #[expect(
        clippy::disallowed_methods,
        reason = "`$PWD` is trusted only where it leads where the working directory is"
    )]
    fn at(physical: &Path, logical: Option<&Path>) -> Self {
        let real = fs::canonicalize(physical).ok();
        let logical = logical.filter(|logical| {
            logical.is_absolute() && real.is_some() && fs::canonicalize(logical).ok() == real
        });
        let physical = WadoPath::of_host(physical).expect("the working directory folds");
        // A spelling the fold refuses, such as bash's `//tmp`, is no base.
        let logical = logical
            .and_then(|logical| WadoPath::of_host(logical).ok())
            .filter(|logical| *logical != physical);
        Self { physical, logical }
    }

    /// `path` read from this directory.
    fn subpath(&self, path: &Path) -> Result<Subpath, String> {
        let folded = WadoPath::of_host(&absolute(path))
            .map_err(|reason| format!("{}: {reason}", path.display()))?;
        std::iter::once(&self.physical)
            .chain(&self.logical)
            .find_map(|base| folded.subpath_of(base))
            .ok_or_else(|| {
                format!(
                    "{}: a command-line pattern matches a file from the working directory {}, \
                     and this file lies outside it",
                    path.display(),
                    self.physical
                )
            })
    }
}

/// `arg`, a path the user named, in the one form every later step reads:
/// matching, compiling and finding its package. It is folded by its text
/// alone, as `core:fs` folds one, so a `..` cancels the name before it, past a
/// symbolic link too. A path that climbs above the working directory is
/// joined onto the working directory, since a later step reads no `..`.
pub fn resolve_arg_path(arg: &str) -> Result<String, CliExit> {
    let folded = WadoPath::of_host(Path::new(arg))
        .map_err(|reason| CliExit::error(format!("invalid path '{arg}': {reason}")))?;
    let text = folded.as_str();
    if text != ".." && !text.starts_with("../") {
        return Ok(folded.into_string());
    }
    let cwd = std::env::current_dir()
        .map_err(|e| CliExit::error(format!("cannot resolve '{arg}': {e}")))?;
    let cwd = WadoPath::of_host(&cwd).expect("the working directory is absolute");
    Ok(cwd
        .join(text)
        .expect("a folded path joins onto a root")
        .into_string())
}

/// Keep only the files under `dir`, dropping the packages left with none, and
/// make each kept file relative to `dir`. The package may have been found
/// through `..`, a path the user never wrote, so the two are compared absolute.
fn retain_under(packages: Vec<PackageFiles>, dir: &Path) -> Vec<PackageFiles> {
    let dir_abs = absolute(dir);
    packages
        .into_iter()
        .filter_map(|mut pkg| {
            let under = |files: &[PathBuf]| -> Vec<PathBuf> {
                files
                    .iter()
                    .filter_map(|p| Some(dir.join(absolute(p).strip_prefix(&dir_abs).ok()?)))
                    .collect()
            };
            pkg.files = under(&pkg.files);
            pkg.markdown = under(&pkg.markdown);
            (!pkg.files.is_empty() || !pkg.markdown.is_empty()).then_some(pkg)
        })
        .collect()
}

/// Laying out a package tree on disk, for the tests here and in the
/// subcommands that drive discovery.
#[cfg(test)]
pub(crate) mod fixture {
    use std::collections::BTreeSet;
    use std::fs;
    use std::path::Path;

    use crate::git;

    /// The one-name set a discovery assertion compares against.
    pub(crate) fn one(name: &str) -> BTreeSet<String> {
        [name.to_string()].into_iter().collect()
    }

    /// Make `dir` a git checkout, so what it ignores is ignored.
    pub(crate) fn git_init(dir: &Path) {
        fs::create_dir_all(dir).unwrap();
        let status = git::command()
            .current_dir(dir)
            .args(["init", "-q"])
            .status()
            .unwrap();
        assert!(status.success());
    }

    /// Create an empty file, and the directories leading to it.
    pub(crate) fn touch(path: &Path) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "").unwrap();
    }

    /// Write a `wado.toml` at `dir` carrying `section` verbatim.
    pub(crate) fn write_manifest(dir: &Path, section: &str) {
        fs::write(
            dir.join("wado.toml"),
            format!(
                "[package]\nnamespace = \"acme\"\nname = \"p\"\nversion = \"0.0.0\"\n\n{section}"
            ),
        )
        .unwrap();
    }
}

// ---------------------------------------------------------------------------
// What git ignores
// ---------------------------------------------------------------------------

/// What git keeps of one checkout under the directory listed, as `git ls-files
/// --cached --others --exclude-standard` lists it: every file tracked, or untracked and not
/// ignored, and every directory leading to one, submodules left out. A path it
/// leaves out is a submodule or one git ignores, by any rule git reads: each
/// `.gitignore`, `.git/info/exclude` and `core.excludesFile`.
#[derive(Debug, Clone)]
struct GitScope {
    checkout: PathBuf,
    kept: Rc<IndexSet<PathBuf>>,
}

impl GitScope {
    fn keeps(&self, path: &Path) -> bool {
        let rel = path
            .strip_prefix(&self.checkout)
            .expect("a scope is consulted only under its checkout");
        rel.as_os_str().is_empty() || self.kept.contains(rel)
    }
}

/// The listings one discovery has read: per checkout, each directory listed
/// and what git keeps under it. `None` where there is no `git` to ask, and so
/// nothing is ignored.
#[derive(Debug, Default)]
struct GitListings(IndexMap<PathBuf, Vec<(PathBuf, Option<Rc<IndexSet<PathBuf>>>)>>);

impl GitListings {
    /// The scope a walk from `root` starts in. A root git ignores was named on
    /// purpose, as a file is, so its walk is not narrowed to what git keeps.
    fn root_scope(&mut self, checkout: &Path, root: &Path) -> Result<Option<GitScope>, WalkError> {
        let scope = self.scope(checkout, root)?;
        if let Some(scope) = &scope
            && !scope.keeps(root)
            && git::ignores(root).map_err(WalkError::Git)?
        {
            return Ok(None);
        }
        Ok(scope)
    }

    /// What git keeps of `checkout` under `dir`, listed once per discovery.
    fn scope(&mut self, checkout: &Path, dir: &Path) -> Result<Option<GitScope>, WalkError> {
        let rel = dir
            .strip_prefix(checkout)
            .expect("a directory lies under its checkout");
        let listed = self.0.entry(checkout.to_path_buf()).or_default();
        let kept = if let Some((_, kept)) = listed.iter().find(|(under, _)| rel.starts_with(under))
        {
            kept.clone()
        } else {
            let kept = list_kept(checkout, rel)?.map(Rc::new);
            listed.push((rel.to_path_buf(), kept.clone()));
            kept
        };
        Ok(kept.map(|kept| GitScope {
            checkout: checkout.to_path_buf(),
            kept,
        }))
    }
}

fn list_kept(checkout: &Path, under: &Path) -> Result<Option<IndexSet<PathBuf>>, WalkError> {
    let mut command = git::command();
    command.current_dir(checkout).args([
        "ls-files",
        "-z",
        "--cached",
        "--others",
        "--exclude-standard",
        "--stage",
    ]);
    if !under.as_os_str().is_empty() {
        let mut pathspec = OsString::from(":(literal)");
        pathspec.push(under);
        command.arg("--").arg(pathspec);
    }
    let output = match command.output() {
        Ok(output) => output,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(WalkError::Io {
                path: checkout.to_path_buf(),
                source,
            });
        }
    };
    if !output.status.success() {
        return Err(WalkError::Git(format!(
            "git ls-files in {}: {}",
            checkout.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    let mut kept: IndexSet<PathBuf> = IndexSet::default();
    for entry in output.stdout.split(|&b| b == 0).filter(|e| !e.is_empty()) {
        let entry = String::from_utf8_lossy(entry);
        let path = match staged_entry(&entry) {
            Some((GITLINK_MODE, _)) => continue,
            Some((_, path)) => path,
            // An untracked entry; a nested repository is listed as its
            // directory, with a trailing `/`.
            None => entry.trim_end_matches('/'),
        };
        for ancestor in Path::new(path).ancestors() {
            if ancestor.as_os_str().is_empty() || !kept.insert(ancestor.to_path_buf()) {
                break;
            }
        }
    }
    Ok(Some(kept))
}

/// The mode of a submodule's entry in the index. A submodule is a checkout of
/// its own, which no walk of this one enters.
const GITLINK_MODE: &str = "160000";

/// A tracked entry of `ls-files --stage`, `<mode> <object> <stage>\t<path>`, as
/// its mode and path. An untracked entry is the bare path.
fn staged_entry(entry: &str) -> Option<(&str, &str)> {
    let (info, path) = entry.split_once('\t')?;
    let mut fields = info.split(' ');
    let mode = fields.next()?;
    let object = fields.next()?;
    let stage = fields.next()?;
    let is_staged = fields.next().is_none()
        && mode.len() == 6
        && mode.bytes().all(|b| b.is_ascii_digit())
        && object.bytes().all(|b| b.is_ascii_hexdigit())
        && stage.len() == 1
        && stage.bytes().all(|b| b.is_ascii_digit());
    is_staged.then_some((mode, path))
}

/// The root of the git checkout holding `path`.
pub(crate) fn checkout_root(path: &Path) -> Option<&Path> {
    path.ancestors().find(|dir| dir.join(".git").exists())
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::assert_matches;
    use std::collections::BTreeSet;
    use wado_path_pattern::wado_path;

    use super::discover_wado_files as discover_with_listings;
    use super::fixture::{git_init, one, touch, write_manifest};

    fn discover_wado_files(
        root: &Path,
        excludes: &ExcludeSet,
        includes: &IncludeSet,
    ) -> Result<DiscoveryResult, WalkError> {
        discover_with_listings(root, excludes, includes, None, &mut GitListings::default())
    }

    fn names_of(root: &Path, paths: &[PathBuf]) -> BTreeSet<String> {
        paths
            .iter()
            .map(|p| {
                p.strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/")
            })
            .collect()
    }

    #[test]
    fn discovers_wado_files_recursively() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();

        touch(&root.join("a.wado"));
        touch(&root.join("nested/b.wado"));
        touch(&root.join("nested/deep/c.wado"));
        touch(&root.join("readme.md"));
        touch(&root.join("nested/notes.txt"));

        let files = discover_wado_files(root, &ExcludeSet::default(), &IncludeSet::default())
            .unwrap()
            .files;
        let got = names_of(root, &files);
        let want: BTreeSet<_> = ["a.wado", "nested/b.wado", "nested/deep/c.wado"]
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(got, want);
    }

    #[test]
    fn skips_dot_prefixed() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        touch(&root.join("a.wado"));
        touch(&root.join(".hidden/secret.wado"));

        let files = discover_wado_files(root, &ExcludeSet::default(), &IncludeSet::default())
            .unwrap()
            .files;
        let got = names_of(root, &files);
        assert_eq!(got.len(), 1);
        assert!(got.contains("a.wado"));
    }

    #[test]
    fn honours_git_info_exclude() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        git_init(root);
        fs::write(root.join(".git/info/exclude"), "local.wado\n").unwrap();
        touch(&root.join("a.wado"));
        touch(&root.join("local.wado"));

        let files = discover_wado_files(root, &ExcludeSet::default(), &IncludeSet::default())
            .unwrap()
            .files;
        assert_eq!(names_of(root, &files), one("a.wado"));
    }

    // Naming a directory git ignores asks for it, as naming a file does.
    #[test]
    fn an_ignored_walk_root_is_walked_whole() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        git_init(root);
        fs::write(root.join(".gitignore"), "scratch/\n").unwrap();
        touch(&root.join("scratch/a.wado"));

        let scratch = root.join("scratch");
        let files = discover_wado_files(&scratch, &ExcludeSet::default(), &IncludeSet::default())
            .unwrap()
            .files;
        assert_eq!(names_of(&scratch, &files), one("a.wado"));
    }

    // A root git keeps nothing under is not one git ignores: its files are
    // still each asked about.
    #[test]
    fn a_kept_root_holding_only_ignored_files_yields_none() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        git_init(root);
        fs::write(root.join(".gitignore"), "*.gen.wado\n").unwrap();
        touch(&root.join("gen/x.gen.wado"));

        let files = discover_wado_files(
            &root.join("gen"),
            &ExcludeSet::default(),
            &IncludeSet::default(),
        )
        .unwrap()
        .files;
        assert_eq!(files, Vec::<PathBuf>::new());
    }

    // The listing covers the walk, not the whole checkout.
    #[test]
    #[expect(
        clippy::disallowed_methods,
        reason = "the walk keys its listings by where its root really is"
    )]
    fn git_lists_only_what_lies_under_the_walk_root() {
        let tmp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(tmp.path()).unwrap();
        git_init(&root);
        touch(&root.join("pkg/a.wado"));
        touch(&root.join("other/b.wado"));

        let mut listings = GitListings::default();
        discover_with_listings(
            &root.join("pkg"),
            &ExcludeSet::default(),
            &IncludeSet::default(),
            None,
            &mut listings,
        )
        .unwrap();
        let scope = listings.scope(&root, &root.join("pkg")).unwrap().unwrap();
        assert!(scope.keeps(&root.join("pkg/a.wado")));
        assert!(!scope.kept.contains(Path::new("other/b.wado")));
    }

    #[test]
    fn honours_gitignore_at_root() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        git_init(root);
        touch(&root.join("a.wado"));
        touch(&root.join("target/build.wado"));
        fs::write(root.join(".gitignore"), "target/\n").unwrap();

        let files = discover_wado_files(root, &ExcludeSet::default(), &IncludeSet::default())
            .unwrap()
            .files;
        let got = names_of(root, &files);
        assert!(got.contains("a.wado"));
        assert!(!got.iter().any(|p| p.starts_with("target/")));
    }

    #[test]
    fn honours_nested_gitignore_with_negation() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        git_init(root);
        touch(&root.join("pkg/a.wado"));
        touch(&root.join("pkg/skip/b.wado"));
        touch(&root.join("pkg/skip/keep.wado"));
        fs::write(root.join("pkg/.gitignore"), "skip/\n!skip/keep.wado\n").unwrap();

        let files = discover_wado_files(root, &ExcludeSet::default(), &IncludeSet::default())
            .unwrap()
            .files;
        let got = names_of(root, &files);
        // Negation cannot resurrect files inside an ignored directory because
        // the directory itself is skipped — match git's actual behaviour.
        assert!(got.contains("pkg/a.wado"));
        assert!(!got.contains("pkg/skip/b.wado"));
    }

    #[test]
    fn unanchored_gitignore_pattern_matches_anywhere() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        git_init(root);
        touch(&root.join("a.wado"));
        touch(&root.join("nested/a.wado"));
        touch(&root.join("nested/skipme.wado"));
        fs::write(root.join(".gitignore"), "skipme.wado\n").unwrap();

        let files = discover_wado_files(root, &ExcludeSet::default(), &IncludeSet::default())
            .unwrap()
            .files;
        let got = names_of(root, &files);
        assert!(got.contains("a.wado"));
        assert!(got.contains("nested/a.wado"));
        assert!(!got.contains("nested/skipme.wado"));
    }

    // A submodule is git's gitlink entry, wherever the walk starts from.
    #[test]
    fn skips_submodule_directories() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        git_init(root);
        touch(&root.join("pkg/a.wado"));
        git_init(&root.join("pkg/vendor/sub"));
        touch(&root.join("pkg/vendor/sub/lib.wado"));
        let status = git::command()
            .current_dir(root)
            .args(["update-index", "--add", "--cacheinfo"])
            .arg(format!("160000,{},pkg/vendor/sub", "1".repeat(40)))
            .status()
            .unwrap();
        assert!(status.success());

        let pkg = root.join("pkg");
        let files = discover_wado_files(&pkg, &ExcludeSet::default(), &IncludeSet::default())
            .unwrap()
            .files;
        assert_eq!(names_of(&pkg, &files), one("a.wado"));
    }

    #[test]
    fn skips_nested_wado_toml_packages_and_records_them() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        touch(&root.join("a.wado"));
        touch(&root.join("subpkg/main.wado"));
        fs::write(
            root.join("subpkg/wado.toml"),
            "[package]\nnamespace = \"acme\"\nname=\"sub\"\nversion=\"0.1.0\"\ncommand=\"main.wado\"\n",
        )
        .unwrap();

        let result =
            discover_wado_files(root, &ExcludeSet::default(), &IncludeSet::default()).unwrap();
        let got = names_of(root, &result.files);
        assert!(got.contains("a.wado"));
        assert!(!got.contains("subpkg/main.wado"));
        // The nested package directory is reported so the caller can recurse.
        assert_eq!(result.subpackages, vec![root.join("subpkg")]);
    }

    #[test]
    fn applies_manifest_excludes() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        touch(&root.join("src/main.wado"));
        touch(&root.join("compiler/tests/fixture.wado"));

        let files = discover_wado_files(
            root,
            &ExcludeSet::compile(&["compiler/tests/**".to_string()]).unwrap(),
            &IncludeSet::default(),
        )
        .unwrap()
        .files;
        let got = names_of(root, &files);
        assert!(got.contains("src/main.wado"));
        assert!(!got.contains("compiler/tests/fixture.wado"));
    }

    #[test]
    fn dir_globstar_pattern_excludes_the_directory_itself() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        touch(&root.join("keep.wado"));
        touch(&root.join("skip/me.wado"));
        touch(&root.join("skip/deep/also.wado"));

        let result = discover_wado_files(
            root,
            &ExcludeSet::compile(&["skip/**".to_string()]).unwrap(),
            &IncludeSet::default(),
        )
        .unwrap();
        let got = names_of(root, &result.files);
        assert_eq!(got.len(), 1);
        assert!(got.contains("keep.wado"));
    }

    #[test]
    fn dir_globstar_excludes_subpackage_root_too() {
        // `--exclude package/**` must also stop the runner from recursing
        // into the sub-package.
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        touch(&root.join("a.wado"));
        touch(&root.join("subpkg/main.wado"));
        fs::write(
            root.join("subpkg/wado.toml"),
            "[package]\nnamespace = \"acme\"\nname=\"sub\"\nversion=\"0.1.0\"\ncommand=\"main.wado\"\n",
        )
        .unwrap();

        let result = discover_wado_files(
            root,
            &ExcludeSet::compile(&["subpkg/**".to_string()]).unwrap(),
            &IncludeSet::default(),
        )
        .unwrap();
        let got = names_of(root, &result.files);
        assert_eq!(got.len(), 1);
        assert!(got.contains("a.wado"));
        assert!(
            result.subpackages.is_empty(),
            "subpkg should be excluded entirely, got {:?}",
            result.subpackages,
        );
    }

    #[test]
    fn star_matches_within_one_path_component() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        touch(&root.join("src/top.wado"));
        touch(&root.join("src/sub/inner.wado"));

        let files = discover_wado_files(
            root,
            &ExcludeSet::compile(&["src/*.wado".to_string()]).unwrap(),
            &IncludeSet::default(),
        )
        .unwrap()
        .files;
        let got = names_of(root, &files);
        assert!(!got.contains("src/top.wado"));
        assert!(got.contains("src/sub/inner.wado"));
    }

    #[test]
    fn double_star_matches_at_any_depth() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        touch(&root.join("a/foo.wado"));
        touch(&root.join("a/b/foo.wado"));
        touch(&root.join("a/b/c/foo.wado"));
        touch(&root.join("a/b/keep.wado"));

        let files = discover_wado_files(
            root,
            &ExcludeSet::compile(&["**/foo.wado".to_string()]).unwrap(),
            &IncludeSet::default(),
        )
        .unwrap()
        .files;
        let got = names_of(root, &files);
        assert!(!got.iter().any(|p| p.ends_with("/foo.wado")));
        assert!(got.contains("a/b/keep.wado"));
    }

    #[test]
    fn rejects_invalid_exclude_pattern() {
        let err = ExcludeSet::compile(&["a**".to_string()]).unwrap_err();
        assert_matches!(err, WalkError::InvalidExclude { .. });
    }

    // A symlink pointing nowhere names no file to discover. Refusing to run
    // any test, format any file, or answer any query because one sits in the
    // tree is worse than walking past it. A real I/O failure still propagates.
    #[cfg(unix)]
    #[test]
    fn a_dangling_symlink_is_walked_past() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        touch(&root.join("a.wado"));
        symlink(root.join("nowhere"), root.join("broken.wado")).unwrap();
        symlink(root.join("nowhere"), root.join("broken_dir")).unwrap();

        let files = discover_wado_files(root, &ExcludeSet::default(), &IncludeSet::default())
            .unwrap()
            .files;
        assert_eq!(names_of(root, &files), one("a.wado"));
    }

    #[cfg(unix)]
    #[test]
    fn follows_symlinks_with_cycle_detection() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        touch(&root.join("real/a.wado"));
        // Create a symlink loop: root/loop -> root
        symlink(root, root.join("loop")).unwrap();

        let files = discover_wado_files(root, &ExcludeSet::default(), &IncludeSet::default())
            .unwrap()
            .files;
        let got = names_of(root, &files);
        assert!(got.contains("real/a.wado"));
        // The loop must not produce duplicate entries; each canonical path is
        // visited once.
        assert_eq!(files.len(), 1);
    }

    #[test]
    fn include_carves_out_excluded_subtree() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        touch(&root.join("lib/core/prelude/string.wado"));
        touch(&root.join("lib/core/prelude/string_test.wado"));
        touch(&root.join("lib/core/prelude/nested/array.wado"));
        touch(&root.join("lib/core/prelude/nested/array_test.wado"));
        touch(&root.join("lib/core/cli.wado"));

        let files = discover_wado_files(
            root,
            &ExcludeSet::compile(&["lib/core/prelude/**".to_string()]).unwrap(),
            &IncludeSet::compile(&["lib/**/*_test.wado".to_string()]).unwrap(),
        )
        .unwrap()
        .files;
        let got = names_of(root, &files);
        // Non-test files in excluded subtree are still pruned.
        assert!(!got.contains("lib/core/prelude/string.wado"));
        assert!(!got.contains("lib/core/prelude/nested/array.wado"));
        // *_test.wado in excluded subtree (at any depth) is discovered.
        assert!(got.contains("lib/core/prelude/string_test.wado"));
        assert!(got.contains("lib/core/prelude/nested/array_test.wado"));
        // Files outside the excluded subtree are unaffected.
        assert!(got.contains("lib/core/cli.wado"));
    }

    #[test]
    fn empty_include_keeps_exclude_pruning_behaviour() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        touch(&root.join("a.wado"));
        touch(&root.join("excluded/b.wado"));
        touch(&root.join("excluded/b_test.wado"));

        let files = discover_wado_files(
            root,
            &ExcludeSet::compile(&["excluded/**".to_string()]).unwrap(),
            &IncludeSet::default(),
        )
        .unwrap()
        .files;
        let got = names_of(root, &files);
        assert!(got.contains("a.wado"));
        // Without includes, even `*_test.wado` under an excluded dir is pruned.
        assert!(!got.contains("excluded/b.wado"));
        assert!(!got.contains("excluded/b_test.wado"));
    }

    #[test]
    fn excluded_subpackage_not_recorded_even_with_includes() {
        // Regression: when `[test].include` is non-empty, the walker
        // descends excluded directories to look for include matches. It
        // must not, however, treat a nested `wado.toml` inside an excluded
        // subtree as a sub-package — the user's exclude should still
        // suppress cross-package recursion.
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        touch(&root.join("vendor/wado.toml"));
        touch(&root.join("vendor/src/a.wado"));
        touch(&root.join("lib/stdlib_test.wado"));

        let result = discover_wado_files(
            root,
            &ExcludeSet::compile(&["vendor/**".to_string()]).unwrap(),
            &IncludeSet::compile(&["lib/**/*_test.wado".to_string()]).unwrap(),
        )
        .unwrap();
        let got = names_of(root, &result.files);
        // The include-matched test in `lib/` is still discovered.
        assert!(got.contains("lib/stdlib_test.wado"));
        // The excluded sub-package directory is not queued for recursion.
        assert!(result.subpackages.is_empty(), "{:?}", result.subpackages);
        // And nothing inside it was discovered.
        assert!(!got.contains("vendor/src/a.wado"));
    }

    // ---- directory expansion ----

    #[test]
    fn subpackage_inherits_ancestor_gitignore_rules() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let sub = root.join("sub");
        git_init(root);
        fs::create_dir_all(&sub).unwrap();
        write_manifest(root, "[test]\n");
        write_manifest(&sub, "[test]\n");
        fs::write(root.join(".gitignore"), "build/\n*.generated.wado\n").unwrap();
        fs::write(sub.join(".gitignore"), "!keep.generated.wado\n").unwrap();
        touch(&sub.join("build/stale.wado"));
        touch(&sub.join("drop.generated.wado"));
        touch(&sub.join("keep.generated.wado"));
        touch(&sub.join("source.wado"));

        for start in [root, sub.as_path()] {
            let packages = discover_tree(start, Filters::package(&no_filters)).unwrap();
            let files: Vec<_> = packages.into_iter().flat_map(|p| p.files).collect();
            assert_eq!(
                names_of(root, &files),
                ["sub/keep.generated.wado", "sub/source.wado"]
                    .into_iter()
                    .map(str::to_string)
                    .collect()
            );
        }
    }

    #[test]
    fn ancestor_gitignore_stops_at_repository_boundary() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let sub = root.join("sub");
        git_init(root);
        fs::write(root.join(".gitignore"), "*.wado\n").unwrap();
        git_init(&sub);
        touch(&sub.join("source.wado"));

        let files = files_in_dir(&sub, Filters::package(&no_filters)).unwrap();
        assert_eq!(names_of(&sub, &files), one("source.wado"));
    }

    // A `.gitignore` git does not read is no ignore rule.
    #[test]
    fn outside_a_checkout_nothing_is_ignored() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        assert!(root.ancestors().all(|dir| !dir.join(".git").exists()));
        write_manifest(root, "[test]\n");
        fs::write(root.join(".gitignore"), "ignored.wado\n").unwrap();
        touch(&root.join("source.wado"));
        touch(&root.join("ignored.wado"));

        let files: Vec<_> = discover_tree(root, Filters::package(&no_filters))
            .unwrap()
            .into_iter()
            .flat_map(|package| package.files)
            .collect();
        assert_eq!(
            names_of(root, &files),
            ["ignored.wado", "source.wado"]
                .into_iter()
                .map(str::to_string)
                .collect()
        );
    }

    // Which section a subcommand names is its own business; the driver is the
    // same either way, so these tests pick one.
    fn section_filters(pkg_root: &Path) -> Result<(ExcludeSet, IncludeSet), CliExit> {
        filters_at::<&str>(pkg_root, |m| (&m.test.exclude, &m.test.include), &[])
    }

    // Narrowing back to the subdirectory must not leak the rest of the package.
    #[test]
    fn subdir_expansion_keeps_only_files_under_the_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write_manifest(root, "[test]\n");
        touch(&root.join("sub/inside.wado"));
        touch(&root.join("outside.wado"));
        // A sibling sharing the argument's name as a prefix stays out too.
        touch(&root.join("sub2/sibling.wado"));

        let files = files_in_dir(&root.join("sub"), Filters::package(&section_filters)).unwrap();
        assert_eq!(names_of(root, &files), one("sub/inside.wado"));
    }

    // Each package's globs are read from its own manifest, so a sub-package's
    // exclude is relative to the sub-package, not to the walk's origin.
    #[test]
    fn tree_expansion_reads_each_subpackage_manifest() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let sub = root.join("sub");
        fs::create_dir_all(&sub).unwrap();
        write_manifest(root, "[test]\nexclude = [\"skip.wado\"]\n");
        write_manifest(&sub, "[test]\nexclude = [\"skip.wado\"]\n");
        for dir in [root, &sub] {
            touch(&dir.join("keep.wado"));
            touch(&dir.join("skip.wado"));
        }

        let packages = discover_tree(root, Filters::package(&section_filters)).unwrap();
        let roots: Vec<_> = packages.iter().map(|p| p.root.clone()).collect();
        assert_eq!(roots, vec![root.to_path_buf(), sub]);
        let files: Vec<_> = packages.into_iter().flat_map(|p| p.files).collect();
        assert_eq!(
            names_of(root, &files),
            ["keep.wado", "sub/keep.wado"]
                .iter()
                .map(ToString::to_string)
                .collect()
        );
    }

    // A directory that matches nothing is an error naming it, so an over-eager
    // filter cannot look like an empty tree.
    #[test]
    fn a_directory_matching_nothing_is_an_error() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write_manifest(root, "[test]\nexclude = [\"sub/**\"]\n");
        touch(&root.join("sub/skip.wado"));

        let err = files_in_dir(&root.join("sub"), Filters::package(&section_filters)).unwrap_err();
        assert!(err.message.contains("no .wado files found"), "{err:?}");
    }

    // `wado test` reads Markdown as it reads source, so a directory of guides
    // alone is a directory with files in it.
    #[test]
    fn a_directory_of_markdown_alone_has_sources() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write_manifest(root, "");
        touch(&root.join("docs/guide.md"));

        let (files, markdown) =
            sources_in_dir(&root.join("docs"), Filters::package(&section_filters)).unwrap();
        assert_eq!(files, [] as [PathBuf; 0]);
        assert_eq!(markdown, [root.join("docs/guide.md")]);
        let err = files_in_dir(&root.join("docs"), Filters::package(&section_filters)).unwrap_err();
        assert!(err.message.contains("no .wado files found"), "{err:?}");
    }

    // A manifest found only in an ancestor governs a different root, so its
    // globs must not be applied to this one. Reaching up would exclude
    // `sub/skip.wado` here, because the pattern is relative to `root`.
    #[test]
    fn filters_at_ignores_an_ancestor_manifest() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write_manifest(root, "[test]\nexclude = [\"skip.wado\"]\n");
        touch(&root.join("sub/skip.wado"));

        let (excludes, _) = section_filters(&root.join("sub")).unwrap();
        assert!(!excludes.matches_path(Path::new("skip.wado")));
        let (excludes, _) = section_filters(root).unwrap();
        assert!(excludes.matches_path(Path::new("skip.wado")));
    }

    fn command_line(filters: &[&str], excludes: &[&str], cwd: &Path) -> CommandLinePatterns {
        let owned =
            |patterns: &[&str]| patterns.iter().map(ToString::to_string).collect::<Vec<_>>();
        CommandLinePatterns::at(&owned(filters), &owned(excludes), WorkingDir::at(cwd, None))
            .unwrap()
    }

    // A pattern on the command line reads a file from the working directory,
    // whatever package holds it, and a file outside that directory is refused.
    #[test]
    fn a_filter_matches_a_file_from_the_working_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let cwd = tmp.path().join("work");
        let file = cwd.join("pkg/src/b_test.wado");
        touch(&file);
        write_manifest(&cwd.join("pkg"), "");
        let patterns = command_line(&["pkg/**/*_test.wado"], &[], &cwd);

        let mut files = vec![file.clone(), cwd.join("pkg/src/c.wado")];
        patterns.retain(&mut files).unwrap();
        assert_eq!(files, [file]);
        let mut outside = vec![tmp.path().join("other_test.wado")];
        assert!(patterns.retain(&mut outside).is_err());
    }

    // `--exclude` keeps the walk out of a directory, so what lies there, a
    // package whose manifest does not parse, is never read.
    #[test]
    fn a_command_line_exclude_prunes_the_walk() {
        let tmp = tempfile::tempdir().unwrap();
        let cwd = tmp.path();
        write_manifest(cwd, "[test]\ninclude = [\"scratch/**\"]\n");
        touch(&cwd.join("keep.wado"));
        touch(&cwd.join("scratch/broken/a.wado"));
        fs::write(cwd.join("scratch/broken/wado.toml"), "not toml [").unwrap();
        let patterns = command_line(&[], &["scratch/**"], cwd);

        let files: Vec<_> =
            discover_tree(cwd, Filters::package(&section_filters).and(Some(&patterns)))
                .unwrap()
                .into_iter()
                .flat_map(|package| package.files)
                .collect();
        assert_eq!(names_of(cwd, &files), one("keep.wado"));
    }

    // A directory argument inside a package is walked from the package root,
    // which may lie above the working directory; what lies outside it is not
    // the command line's to prune, and is narrowed away after the walk.
    #[test]
    fn a_walk_from_above_the_working_directory_prunes_only_below_it() {
        let tmp = tempfile::tempdir().unwrap();
        let pkg = tmp.path();
        write_manifest(pkg, "");
        let cwd = pkg.join("sub");
        touch(&pkg.join("a.wado"));
        touch(&cwd.join("b.wado"));
        touch(&cwd.join("gen/c.wado"));
        let patterns = command_line(&[], &["gen/**"], &cwd);

        let files = files_in_dir(
            &cwd,
            Filters::package(&section_filters).and(Some(&patterns)),
        )
        .unwrap();
        assert_eq!(names_of(pkg, &files), one("sub/b.wado"));
    }

    // A path the shell spelled through a symbolic link to the working
    // directory still lies in it.
    #[cfg(unix)]
    #[test]
    fn a_file_spelled_through_the_shell_s_working_directory_lies_in_it() {
        let tmp = tempfile::tempdir().unwrap();
        let real = tmp.path().join("real");
        let link = tmp.path().join("link");
        touch(&real.join("a_test.wado"));
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let owned = vec!["*_test.wado".to_string()];
        let patterns =
            CommandLinePatterns::at(&owned, &[], WorkingDir::at(&real, Some(&link))).unwrap();

        assert_eq!(patterns.keeps(&link.join("a_test.wado")), Ok(true));
        assert_eq!(patterns.keeps(&real.join("a_test.wado")), Ok(true));
        let elsewhere = WorkingDir::at(&real, Some(tmp.path()));
        assert_eq!(elsewhere.logical, None);
    }

    // A `..` cancels the name before it as text, past a symbolic link too, so
    // the fold never depends on the filesystem.
    #[cfg(unix)]
    #[test]
    fn a_parent_step_cancels_the_name_before_it() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::create_dir_all(root.join("real/sub")).unwrap();
        std::os::unix::fs::symlink(root.join("real/sub"), root.join("link")).unwrap();
        let arg = display_path(&root.join("link/../f.wado"));
        assert_eq!(
            resolve_arg_path(&arg).unwrap(),
            display_path(&root.join("f.wado"))
        );
        assert_eq!(resolve_arg_path("src/a.wado").unwrap(), "./src/a.wado");
        assert_eq!(resolve_arg_path("src/../a.wado").unwrap(), "./a.wado");
    }

    // A path above the working directory has no relative form the later steps
    // read, so it is joined onto the working directory.
    #[test]
    fn a_path_above_the_working_directory_is_rooted() {
        let path = resolve_arg_path("../a.wado").unwrap();
        assert!(wado_path::is_rooted(&path), "{path}");
        assert!(path.ends_with("/a.wado"), "{path}");
    }

    #[test]
    fn a_drive_relative_path_is_refused() {
        assert!(resolve_arg_path("./C:a.wado").is_err());
    }

    // The working directory is `.` however it is written: an empty path reads
    // back as no directory at all.
    #[test]
    fn the_working_directory_folds_to_a_dot() {
        assert_eq!(resolve_arg_path("./").unwrap(), ".");
        assert_eq!(resolve_arg_path("src/..").unwrap(), ".");
    }

    #[test]
    fn a_trailing_separator_leaves_the_same_display_path() {
        assert_eq!(display_path(Path::new("pkg/tests/")), "./pkg/tests");
        assert_eq!(display_path(Path::new("./pkg/tests/")), "./pkg/tests");
        assert_eq!(display_path(Path::new("pkg/tests//")), "./pkg/tests");
        assert_eq!(display_path(Path::new("/")), "/");
        assert_eq!(display_path(Path::new("./")), ".");
    }

    fn retained(files: &[&str], dir: &str) -> Vec<String> {
        let (markdown, files) = files
            .iter()
            .map(PathBuf::from)
            .partition(|p| p.extension().is_some_and(|e| e == "md"));
        let pkg = PackageFiles {
            root: PathBuf::from("pkg"),
            files,
            markdown,
        };
        retain_under(vec![pkg], Path::new(dir))
            .into_iter()
            .flat_map(|pkg| pkg.files.into_iter().chain(pkg.markdown))
            .map(|p| display_path(&p))
            .collect()
    }

    #[test]
    fn retain_under_matches_whole_segments() {
        let files = ["pkg/lib/core/a.wado", "pkg/lib/core2/a.wado"];
        assert_eq!(retained(&files, "pkg/lib/core"), ["./pkg/lib/core/a.wado"]);
        // Shell completion writes `wado test some/dir/`.
        assert_eq!(retained(&files, "pkg/lib/core/"), ["./pkg/lib/core/a.wado"]);
        let docs = ["pkg/lib/core/a.md", "pkg/lib/core2/a.md"];
        assert_eq!(retained(&docs, "pkg/lib/core"), ["./pkg/lib/core/a.md"]);
    }

    // The walk and the filters that select a `*.wado` file select a `*.md` one
    // at the same path alike.
    #[test]
    fn markdown_is_found_where_source_is() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fixture::write_manifest(root, "[test]\nexclude = [\"gen/**\"]\n");
        for name in ["README.md", "a.wado", "gen/b.md", "gen/b.wado", "notes.txt"] {
            fixture::touch(&root.join(name));
        }
        let filters =
            |pkg: &Path| filters_at(pkg, |m| (&m.test.exclude, &m.test.include), &[""; 0]);
        let (files, markdown) = sources_in_dir(root, Filters::package(&filters)).unwrap();
        assert_eq!(files, [root.join("a.wado")]);
        assert_eq!(markdown, [root.join("README.md")]);
    }

    #[test]
    fn invalid_include_pattern_says_include() {
        // Regression: `IncludeSet::compile` used to report a bad glob via
        // `WalkError::InvalidExclude`, producing a misleading "invalid
        // exclude pattern" message for what is really an `[test].include`
        // problem.
        let err = IncludeSet::compile(&["a**".to_string()]).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("invalid include pattern"), "{msg}");
        assert!(!msg.contains("invalid exclude pattern"), "{msg}");
    }
}
