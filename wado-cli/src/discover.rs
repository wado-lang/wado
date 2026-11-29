//! Source discovery for `wado test`, `wado format` and `wado query`, respecting
//! package boundaries, ignore rules and caller filters.

use std::fs;
use std::io;
use std::marker::PhantomData;
use std::path::{Path, PathBuf};
use wado_compiler::hashmap::IndexSet;
use wado_lsp::host::discovery::Disk;
use wado_manifest::{Manifest, PathPattern, PathPatternError};

use crate::args::CliExit;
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

    /// True when `path` (relative to the matching root) matches any pattern.
    pub fn matches(&self, path: &Path) -> bool {
        self.patterns.iter().any(|p| p.matches(path))
    }

    /// Convenience for already-rendered path strings.
    pub fn matches_str(&self, path: &str) -> bool {
        self.matches(Path::new(path))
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
        }
    }
}

impl std::error::Error for WalkError {}

/// Result of a package-rooted discovery walk.
#[derive(Debug, Default)]
struct DiscoveryResult {
    /// `*.wado` files belonging to this package, sorted.
    files: Vec<PathBuf>,
    /// Sub-directories skipped because they contain their own `wado.toml`.
    /// [`discover_tree`] recurses into them as separate package contexts.
    subpackages: Vec<PathBuf>,
}

/// Discover all `*.wado` files reachable from `root`.
///
/// `excludes` are shell-style globs evaluated against paths relative to `root`.
/// Returned paths are absolute (relative to whatever `root` was given) and
/// sorted for stable output. Returned sub-package roots are sorted as well.
fn discover_wado_files(
    root: &Path,
    excludes: &ExcludeSet,
    includes: &IncludeSet,
) -> Result<DiscoveryResult, WalkError> {
    let walk_root = fs::canonicalize(root).map_err(|source| WalkError::Io {
        path: root.to_path_buf(),
        source,
    })?;
    let submodules = read_submodule_paths(&walk_root)?
        .into_iter()
        .map(|rel| walk_root.join(rel))
        .collect::<IndexSet<_>>();

    let mut visited: IndexSet<PathBuf> = IndexSet::default();
    visited.insert(walk_root.clone());

    let mut result = DiscoveryResult::default();
    let mut rules: Vec<GitignoreRule> = Vec::new();
    if let Some(checkout) = checkout_root(&walk_root) {
        let above: Vec<&Path> = walk_root
            .ancestors()
            .skip(1)
            .take_while(|dir| dir.starts_with(checkout))
            .collect();
        for dir in above.into_iter().rev() {
            load_gitignore(dir, &mut rules)?;
        }
    }
    walk_dir(
        &walk_root,
        &walk_root,
        excludes,
        includes,
        &submodules,
        &mut rules,
        &mut visited,
        &mut result,
    )?;

    for path in result.files.iter_mut().chain(&mut result.subpackages) {
        *path = root.join(
            path.strip_prefix(&walk_root)
                .expect("walk stays under its root"),
        );
    }
    result.files.sort();
    result.subpackages.sort();
    Ok(result)
}

fn walk_dir(
    dir: &Path,
    root: &Path,
    excludes: &ExcludeSet,
    includes: &IncludeSet,
    submodules: &IndexSet<PathBuf>,
    rules: &mut Vec<GitignoreRule>,
    visited: &mut IndexSet<PathBuf>,
    out: &mut DiscoveryResult,
) -> Result<(), WalkError> {
    let added_rules = load_gitignore(dir, rules)?;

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

        if is_dir && submodules.contains(&path) {
            continue;
        }

        if is_ignored(rules, &path, is_dir) {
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
        if let Ok(rel) = path.strip_prefix(root)
            && excludes.matches(rel)
            && !includes.matches(rel)
        {
            if is_dir && !includes.is_empty() {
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

            walk_dir(
                &path, root, excludes, includes, submodules, rules, visited, out,
            )?;
        } else if path.extension().is_some_and(|ext| ext == "wado") {
            out.files.push(path);
        }
    }

    rules.truncate(rules.len() - added_rules);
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

/// One package reached by a directory walk, and the `*.wado` files it owns.
#[derive(Debug)]
pub struct PackageFiles {
    pub root: PathBuf,
    pub files: Vec<PathBuf>,
}

/// Asked once per package root reached, because the globs are written
/// relative to it. A subcommand's implementation is one [`filters_at`] call.
pub type Filters<'a> = &'a dyn Fn(&Path) -> Result<(ExcludeSet, IncludeSet), CliExit>;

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
/// excludes. `.gitignore` and submodules still prune: they hide a file from
/// the repository, not from one subcommand.
pub fn no_filters(_pkg_root: &Path) -> Result<(ExcludeSet, IncludeSet), CliExit> {
    Ok((ExcludeSet::default(), IncludeSet::default()))
}

/// Cargo-workspace-style walk from `root`: one entry for `root` itself, then
/// one per transitively discovered sub-package, depth-first and root-first.
pub fn discover_tree(root: &Path, filters: Filters<'_>) -> Result<Vec<PackageFiles>, CliExit> {
    let mut packages = Vec::new();
    let mut queue = vec![root.to_path_buf()];
    while let Some(pkg_root) = queue.pop() {
        let result = walk_package(&pkg_root, filters)?;
        queue.extend(result.subpackages.into_iter().rev());
        packages.push(PackageFiles {
            root: pkg_root,
            files: result.files,
        });
    }
    Ok(packages)
}

/// The `*.wado` files of the package at `root`, its sub-packages left out.
pub fn package_files(root: &Path, filters: Filters<'_>) -> Result<Vec<PathBuf>, CliExit> {
    Ok(walk_package(root, filters)?.files)
}

fn walk_package(root: &Path, filters: Filters<'_>) -> Result<DiscoveryResult, CliExit> {
    let (excludes, includes) = filters(root)?;
    discover_wado_files(root, &excludes, &includes).map_err(CliExit::error)
}

/// The `*.wado` files one directory argument expands to. Matching nothing is
/// an error: silence cannot distinguish an over-eager filter from an empty tree.
pub fn files_in_dir(dir: &Path, filters: Filters<'_>) -> Result<Vec<PathBuf>, CliExit> {
    let files: Vec<PathBuf> = discover_dir(dir, filters)?
        .into_iter()
        .flat_map(|pkg| pkg.files)
        .collect();
    if files.is_empty() {
        return Err(CliExit::error(format!(
            "no .wado files found in directory '{}'",
            dir.display()
        )));
    }
    Ok(files)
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

/// Canonical path shape: forward-slashes, no leading `./`, no trailing one,
/// regardless of OS or invocation root. `wado test`'s `--filter` and the
/// `exclude` globs are documented as forward-slash globs and rely on this.
pub fn display_path(p: &Path) -> String {
    let raw = p.display().to_string();
    let normalised = if cfg!(windows) {
        raw.replace('\\', "/")
    } else {
        raw
    };
    let stripped = normalised.trim_prefix("./");
    // Shell completion appends the separator to a directory argument, and a
    // path joined from one already ending in it arrives with several. The root
    // is the one path a separator belongs to.
    let trimmed = stripped.trim_end_matches('/');
    if trimmed.is_empty() {
        return stripped.to_string();
    }
    trimmed.to_string()
}

/// Keep only the files under `dir`, dropping the packages left with none, and
/// spell each kept file from `dir`. The package may have been found through
/// `..`, a spelling the user never wrote, so the two are compared absolute.
fn retain_under(packages: Vec<PackageFiles>, dir: &Path) -> Vec<PackageFiles> {
    let dir_abs = absolute(dir);
    packages
        .into_iter()
        .filter_map(|mut pkg| {
            pkg.files = pkg
                .files
                .iter()
                .filter_map(|p| Some(dir.join(absolute(p).strip_prefix(&dir_abs).ok()?)))
                .collect();
            (!pkg.files.is_empty()).then_some(pkg)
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

    /// The one-name set a discovery assertion compares against.
    pub(crate) fn one(name: &str) -> BTreeSet<String> {
        [name.to_string()].into_iter().collect()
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
// .gitmodules parsing
// ---------------------------------------------------------------------------

fn read_submodule_paths(root: &Path) -> Result<Vec<PathBuf>, WalkError> {
    let path = root.join(".gitmodules");
    let content = match fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(source) => return Err(WalkError::Io { path, source }),
    };
    Ok(parse_gitmodules(&content))
}

fn parse_gitmodules(content: &str) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    for line in content.lines() {
        // Match `path = value` (leading whitespace permitted). Require a
        // word boundary after the `path` key so we don't pick up siblings
        // like `pathology = …`.
        let Some(rest) = line.trim_start().strip_prefix("path") else {
            continue;
        };
        if !rest
            .chars()
            .next()
            .is_some_and(|c| c == '=' || c.is_whitespace())
        {
            continue;
        }
        let Some(value) = rest.trim_start().strip_prefix('=') else {
            continue;
        };
        paths.push(PathBuf::from(value.trim()));
    }
    paths
}

// ---------------------------------------------------------------------------
// .gitignore parsing
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct GitignoreRule {
    /// gitignore(5) syntax, matched against the `/`-separated path relative to
    /// `base`: git's own, not Wado's path patterns.
    pattern: Vec<char>,
    base: PathBuf,
    dir_only: bool,
    negate: bool,
}

/// Append rules from `dir/.gitignore` (if it exists) to `rules`. Returns the
/// number of rules added so the caller can truncate them after leaving `dir`.
/// Missing `.gitignore` files are non-fatal; other I/O failures (permission
/// denied, broken symlink, ...) are propagated so the user is told instead
/// of silently losing ignore coverage.
fn load_gitignore(dir: &Path, rules: &mut Vec<GitignoreRule>) -> Result<usize, WalkError> {
    let path = dir.join(".gitignore");
    let content = match fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(source) => return Err(WalkError::Io { path, source }),
    };
    let added = parse_gitignore(&content, dir);
    let n = added.len();
    rules.extend(added);
    Ok(n)
}

fn parse_gitignore(content: &str, base: &Path) -> Vec<GitignoreRule> {
    let mut out = Vec::new();
    for raw in content.lines() {
        let line = raw.trim_end();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }

        let (negate, body) = match line.strip_prefix('!') {
            Some(rest) => (true, rest),
            None => (false, line),
        };

        let (dir_only, body) = match body.strip_suffix('/') {
            Some(rest) => (true, rest),
            None => (false, body),
        };

        if body.is_empty() {
            continue;
        }

        // Anchored if there is any '/' inside the (already-stripped) body.
        let anchored = body.contains('/');
        let body = body.trim_prefix('/');

        let pattern = if anchored {
            body.to_string()
        } else {
            format!("**/{body}")
        };

        out.push(GitignoreRule {
            pattern: pattern.chars().collect(),
            base: base.to_path_buf(),
            dir_only,
            negate,
        });
    }
    out
}

/// git's wildmatch with `WM_PATHNAME`, as gitignore(5) specifies it: `*`, `?`
/// and a bracket expression never match a `/`; `**` between separators, or at
/// either end of the pattern, matches any number of directories; a backslash
/// quotes the next character. An unterminated bracket expression matches
/// nothing.
fn wildmatch(pattern: &[char], text: &[char]) -> bool {
    wildmatch_from(pattern, text, ComponentStart::Yes)
}

/// Whether the pattern position follows a `/` or the pattern's start, which is
/// where a `**` may span directories.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ComponentStart {
    Yes,
    No,
}

fn wildmatch_from(pattern: &[char], text: &[char], start: ComponentStart) -> bool {
    let Some((&first, rest)) = pattern.split_first() else {
        return text.is_empty();
    };
    let one = |rest: &[char], accepts: &dyn Fn(char) -> bool| {
        text.split_first()
            .is_some_and(|(&c, text)| accepts(c) && wildmatch_from(rest, text, ComponentStart::No))
    };
    match first {
        '\\' => rest
            .split_first()
            .is_some_and(|(&quoted, rest)| one(rest, &|c| c == quoted)),
        '?' => one(rest, &|c| c != '/'),
        '[' => bracket_end(rest).is_some_and(|end| {
            one(&rest[end + 1..], &|c| {
                c != '/' && bracket_matches(&rest[..end], c)
            })
        }),
        '*' => {
            let stars = pattern.iter().take_while(|&&c| c == '*').count();
            let after = &pattern[stars..];
            let spans_directories = stars >= 2
                && start == ComponentStart::Yes
                && after.first().is_none_or(|&c| c == '/');
            if !spans_directories {
                return (0..=text.len())
                    .take_while(|&i| i == 0 || text[i - 1] != '/')
                    .any(|i| wildmatch_from(after, &text[i..], ComponentStart::No));
            }
            let Some(after) = after.strip_prefix(&['/']) else {
                return true;
            };
            (0..=text.len())
                .filter(|&i| i == 0 || text[i - 1] == '/')
                .any(|i| wildmatch_from(after, &text[i..], ComponentStart::Yes))
        }
        literal => text.split_first().is_some_and(|(&c, text)| {
            let next = if c == '/' {
                ComponentStart::Yes
            } else {
                ComponentStart::No
            };
            c == literal && wildmatch_from(rest, text, next)
        }),
    }
}

/// The index of the `]` closing a bracket expression whose body starts at
/// `body`. A `]` first in the body, after an optional `!` or `^`, is a member.
fn bracket_end(body: &[char]) -> Option<usize> {
    let negation = usize::from(body.first().is_some_and(|&c| c == '!' || c == '^'));
    let mut i = negation + usize::from(body.get(negation) == Some(&']'));
    while let Some(&c) = body.get(i) {
        match c {
            ']' => return Some(i),
            '\\' => i += 2,
            _ => i += 1,
        }
    }
    None
}

/// Whether `c` is a member of the bracket expression body `body`, which runs
/// up to its closing `]`: single characters and `a-z` ranges, negated by a
/// leading `!` or `^`, with a backslash quoting the next character.
fn bracket_matches(body: &[char], c: char) -> bool {
    let (negated, mut body) = match body.split_first() {
        Some((&('!' | '^'), rest)) => (true, rest),
        _ => (false, body),
    };
    let mut member = false;
    while let Some((&first, rest)) = body.split_first() {
        let (low, rest) = match (first, rest.split_first()) {
            ('\\', Some((&quoted, rest))) => (quoted, rest),
            _ => (first, rest),
        };
        let (high, rest) = match rest {
            ['-', high, rest @ ..] => (*high, rest),
            _ => (low, rest),
        };
        member |= (low..=high).contains(&c);
        body = rest;
    }
    member != negated
}

/// The root of the git checkout holding `path`.
pub(crate) fn checkout_root(path: &Path) -> Option<&Path> {
    path.ancestors().find(|dir| dir.join(".git").exists())
}

fn is_ignored(rules: &[GitignoreRule], path: &Path, is_dir: bool) -> bool {
    let mut ignored = false;
    for rule in rules {
        if rule.dir_only && !is_dir {
            continue;
        }
        let Ok(rel) = path.strip_prefix(&rule.base) else {
            continue;
        };
        let rel: Vec<char> = display_path(rel).chars().collect();
        if wildmatch(&rule.pattern, &rel) {
            ignored = !rule.negate;
        }
    }
    ignored
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::assert_matches;
    use std::collections::BTreeSet;

    use super::fixture::{one, touch, write_manifest};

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
    fn honours_gitignore_at_root() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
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

    #[test]
    fn gitmodules_parser_requires_word_boundary_after_path_key() {
        let content = "\
[submodule \"sub\"]\n\
\tpath = vendor/sub\n\
\turl  = https://example.com\n\
[submodule \"siblings\"]\n\
pathology = should-not-match\n\
\tpath=vendor/no-spaces\n\
";
        let paths: Vec<String> = parse_gitmodules(content)
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        assert_eq!(paths, vec!["vendor/sub", "vendor/no-spaces"]);
    }

    #[test]
    fn skips_submodule_directories() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        touch(&root.join("a.wado"));
        touch(&root.join("vendor/sub/lib.wado"));
        fs::write(
            root.join(".gitmodules"),
            "[submodule \"sub\"]\n    path = vendor/sub\n    url = https://example.com\n",
        )
        .unwrap();

        let files = discover_wado_files(root, &ExcludeSet::default(), &IncludeSet::default())
            .unwrap()
            .files;
        let got = names_of(root, &files);
        assert!(got.contains("a.wado"));
        assert!(!got.iter().any(|p| p.starts_with("vendor/sub/")));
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

    fn wm(pattern: &str, text: &str) -> bool {
        let pattern: Vec<char> = pattern.chars().collect();
        let text: Vec<char> = text.chars().collect();
        wildmatch(&pattern, &text)
    }

    #[test]
    fn gitignore_wildcards_stop_at_a_separator() {
        assert!(wm("*.log", "a.log"));
        assert!(!wm("*.log", "d/a.log"));
        assert!(wm("a?c", "abc"));
        assert!(!wm("a?c", "a/c"));
        assert!(wm("***.log", "a.log"));
    }

    #[test]
    fn gitignore_bracket_expressions() {
        assert!(wm("[ab].wado", "a.wado"));
        assert!(!wm("[ab].wado", "c.wado"));
        assert!(wm("[a-c]x", "bx"));
        assert!(wm("[!a-c]x", "dx"));
        assert!(!wm("[^a-c]x", "bx"));
        assert!(wm("[]]", "]"));
        assert!(!wm("[/]", "/"));
        assert!(!wm("[ab", "a"));
    }

    #[test]
    fn gitignore_backslash_quotes() {
        assert!(wm(r"\*.wado", "*.wado"));
        assert!(!wm(r"\*.wado", "a.wado"));
        assert!(wm(r"\#x", "#x"));
        assert!(wm(r"[\]]", "]"));
    }

    #[test]
    fn gitignore_double_star_spans_directories_only_as_a_component() {
        assert!(wm("**/foo", "foo"));
        assert!(wm("**/foo", "a/b/foo"));
        assert!(wm("abc/**", "abc/x/y"));
        assert!(!wm("abc/**", "abc"));
        assert!(wm("a/**/b", "a/b"));
        assert!(wm("a/**/b", "a/x/y/b"));
        assert!(!wm("a**b", "a/b"));
        assert!(wm("a**b", "axxb"));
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
        touch(&root.join(".git/HEAD"));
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
            let packages = discover_tree(start, &no_filters).unwrap();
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
        fs::write(root.join(".gitignore"), "*.wado\n").unwrap();
        touch(&sub.join(".git/HEAD"));
        touch(&sub.join("source.wado"));

        let files = files_in_dir(&sub, &no_filters).unwrap();
        assert_eq!(names_of(&sub, &files), one("source.wado"));
    }

    #[test]
    fn unversioned_package_ignores_unrelated_ancestor_rules() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let sub = root.join("sub");
        assert!(root.ancestors().all(|dir| !dir.join(".git").exists()));
        fs::create_dir_all(&sub).unwrap();
        write_manifest(&sub, "[test]\n");
        fs::write(root.join(".gitignore"), "*.wado\n").unwrap();
        fs::write(sub.join(".gitignore"), "ignored.wado\n").unwrap();
        touch(&sub.join("source.wado"));
        touch(&sub.join("ignored.wado"));

        let files = files_in_dir(&sub, &no_filters).unwrap();
        assert_eq!(names_of(&sub, &files), one("source.wado"));
        let files: Vec<_> = discover_tree(&sub, &no_filters)
            .unwrap()
            .into_iter()
            .flat_map(|package| package.files)
            .collect();
        assert_eq!(names_of(&sub, &files), one("source.wado"));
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

        let files = files_in_dir(&root.join("sub"), &section_filters).unwrap();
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

        let packages = discover_tree(root, &section_filters).unwrap();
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

        let err = files_in_dir(&root.join("sub"), &section_filters).unwrap_err();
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
        assert!(!excludes.matches_str("skip.wado"));
        let (excludes, _) = section_filters(root).unwrap();
        assert!(excludes.matches_str("skip.wado"));
    }

    #[test]
    fn a_trailing_separator_leaves_the_same_display_path() {
        assert_eq!(display_path(Path::new("pkg/tests/")), "pkg/tests");
        assert_eq!(display_path(Path::new("./pkg/tests/")), "pkg/tests");
        assert_eq!(display_path(Path::new("pkg/tests//")), "pkg/tests");
        assert_eq!(display_path(Path::new("/")), "/");
    }

    fn retained(files: &[&str], dir: &str) -> Vec<String> {
        let pkg = PackageFiles {
            root: PathBuf::from("pkg"),
            files: files.iter().map(PathBuf::from).collect(),
        };
        retain_under(vec![pkg], Path::new(dir))
            .into_iter()
            .flat_map(|pkg| pkg.files)
            .map(|p| display_path(&p))
            .collect()
    }

    #[test]
    fn retain_under_matches_whole_segments() {
        let files = ["pkg/lib/core/a.wado", "pkg/lib/core2/a.wado"];
        assert_eq!(retained(&files, "pkg/lib/core"), ["pkg/lib/core/a.wado"]);
        // Shell completion writes `wado test some/dir/`.
        assert_eq!(retained(&files, "pkg/lib/core/"), ["pkg/lib/core/a.wado"]);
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
