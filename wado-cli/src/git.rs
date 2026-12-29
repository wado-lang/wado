//! System `git` backend for git dependencies. Acquisition is two-tier:
//! resolution reads a manifest from a blob (`git show <sha>:…`, no checkout);
//! materialization adds a worktree only when source files must be on disk. All
//! mutations of one repository are serialized by a per-repo advisory file lock;
//! reads of a completed (marker-present) worktree take none.

use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

use wado_host::sync::joined;
use wado_lsp::host::discovery::{
    Disk, PackageFiles, absolute, absolutize, keyed_lib_entry, normalize_path,
    resolve_member_manifest, slash_separated,
};
use wado_manifest::{
    DependencySource, GitTagInfo, LockedPackage, MANIFEST_FILENAME, Manifest, ProviderError,
};

use crate::cache::{hold, root};
use crate::discover::checkout_root;
use crate::graph_access::{network_may_be_reached, provider_may_reach};
use crate::registry::parse_version_tag;

/// List a repository's semver tags via `git ls-remote --tags`.
pub fn list_tags(url: &str) -> Result<Vec<GitTagInfo>, ProviderError> {
    let out = run_git_remote(url, None, &["ls-remote", "--tags", url])?;
    // Prefer an annotated tag's peeled (`^{}`) commit over the tag object.
    let mut by_name: BTreeMap<String, String> = BTreeMap::new();
    for line in out.lines() {
        let Some((sha, git_ref)) = line.split_once('\t') else {
            continue;
        };
        let Some(tag) = git_ref.strip_prefix("refs/tags/") else {
            continue;
        };
        let (name, peeled) = match tag.strip_suffix("^{}") {
            Some(name) => (name, true),
            None => (tag, false),
        };
        if peeled || !by_name.contains_key(name) {
            by_name.insert(name.to_string(), sha.to_string());
        }
    }
    Ok(by_name
        .into_iter()
        .filter_map(|(name, sha)| {
            parse_version_tag(&name).map(|version| GitTagInfo { version, sha })
        })
        .collect())
}

/// Resolve `git_ref` to the full commit SHA it names: a commit spelled in full
/// names itself, a branch or tag the commit `git ls-remote` answers, and an
/// abbreviated commit the one commit of the clone it begins.
pub fn resolve_ref(url: &str, git_ref: &str) -> Result<String, ProviderError> {
    if is_full_sha(git_ref) {
        return Ok(git_ref.to_ascii_lowercase());
    }
    // Offline, an abbreviated commit is what the clone holds; online, a
    // branch or tag of that name comes first, as git takes it.
    if is_hex_sha(git_ref) && provider_may_reach(url).is_err() {
        return expand_commit(url, git_ref);
    }
    let out = run_git_remote(url, None, &["ls-remote", url, git_ref])?;
    if let Some((sha, _)) = out.lines().next().and_then(|l| l.split_once('\t')) {
        return Ok(sha.to_string());
    }
    if is_hex_sha(git_ref) {
        return expand_commit(url, git_ref);
    }
    Err(ProviderError::NotFound {
        source: format!("{url}#{git_ref}"),
        message: "git ref not found".to_string(),
    })
}

/// The commit of the clone of `url` that `abbreviated` begins, fetching its
/// branches and tags where the clone has no such commit yet.
fn expand_commit(url: &str, abbreviated: &str) -> Result<String, ProviderError> {
    let (repo, _lock) = held_clone(url)?;
    let commit = format!("{abbreviated}^{{commit}}");
    let parse = || run_git(Some(&repo), &["rev-parse", "--verify", "--quiet", &commit]);
    let full = if let Ok(full) = parse() {
        full
    } else {
        run_git_remote(url, Some(&repo), &["fetch", "--tags", "--force", "origin"])?;
        parse().map_err(|_| ProviderError::NotFound {
            source: format!("{url}#{abbreviated}"),
            message: "no commit of the repository begins so".to_string(),
        })?
    };
    Ok(full.trim().to_string())
}

/// Read a git package's manifest at `sha` without a checkout: ensure the clone
/// and the commit's objects, then `git show <sha>:<directory>/wado.toml`.
pub fn fetch_manifest(
    url: &str,
    sha: &str,
    directory: Option<&str>,
) -> Result<Manifest, ProviderError> {
    let (repo, _lock) = held_clone(url)?;
    ensure_commit(url, &repo, sha)?;
    manifest_at(&repo, url, sha, directory)
}

/// The clone of `url`, made where there is none, and the hold on it against
/// every other run, released where the file drops.
fn held_clone(url: &str) -> Result<(PathBuf, fs::File), ProviderError> {
    let repo_rel = repo_relative(url)?;
    let repo = wado_root()?.join(&repo_rel);
    let held = lock_repo(&repo_rel)?;
    ensure_repo(url, &repo)?;
    Ok((repo, held))
}

/// The manifest of the package in `directory` of the clone `repo` at `sha`,
/// inheriting from the `wado-workspace.toml` that governs it at that commit.
fn manifest_at(
    repo: &Path,
    url: &str,
    sha: &str,
    directory: Option<&str>,
) -> Result<Manifest, ProviderError> {
    let tree = Commit {
        repo,
        sha,
        root: absolutize(Path::new(std::path::MAIN_SEPARATOR_STR)),
    };
    let member_dir = tree.root.join(directory.unwrap_or("").trim_matches('/'));
    let manifest_path = member_dir.join(MANIFEST_FILENAME);
    let source = format!("{url}@{sha}");
    // A missing `wado.toml` (tag predating the manifest, or a wrong `directory`)
    // reads clearer than raw `git show` plumbing.
    let text = match tree.find(&manifest_path) {
        Some(read) => read.map_err(|e| io_err(&manifest_path, &e))?,
        None => {
            return Err(ProviderError::NotFound {
                source,
                message: format!(
                    "no {} at this commit (the tag/ref may predate the manifest, or \
                     `directory` is wrong)",
                    manifest_path.display()
                ),
            });
        }
    };
    resolve_member_manifest(&member_dir, &text, &tree).map_err(|e| ProviderError::InvalidManifest {
        source,
        message: e.to_string(),
    })
}

/// The files of a commit, each at its path from the repository root taken as
/// `root`, a filesystem root: the workspace lookup walks up to it.
struct Commit<'a> {
    repo: &'a Path,
    sha: &'a str,
    root: PathBuf,
}

impl PackageFiles for Commit<'_> {
    fn read(&self, path: &Path) -> std::io::Result<String> {
        let rel = slash_separated(
            normalize_path(path)
                .strip_prefix(&self.root)
                .expect("a commit's paths lie under its root"),
        );
        let rel = rel.as_str();
        let git_err = |e: ProviderError| std::io::Error::other(e.to_string());
        let listed = run_git(
            Some(self.repo),
            &["ls-tree", "--name-only", self.sha, "--", rel],
        )
        .map_err(git_err)?;
        if listed.is_empty() {
            return Err(std::io::ErrorKind::NotFound.into());
        }
        run_git(Some(self.repo), &["show", &format!("{}:{rel}", self.sha)]).map_err(git_err)
    }
}

/// Where one commit of a git dependency lives under the Wado root.
struct Checkout {
    root: PathBuf,
    repo_rel: String,
    worktree_rel: String,
}

impl Checkout {
    fn locate(url: &str, version: &str, sha: &str) -> Result<Self, ProviderError> {
        Ok(Self {
            root: wado_root()?,
            repo_rel: repo_relative(url)?,
            worktree_rel: wado_manifest::cache::git_worktree_relative(url, version, sha)
                .ok_or_else(|| bad_url(url))?,
        })
    }

    fn worktree(&self) -> PathBuf {
        self.root.join(&self.worktree_rel)
    }

    /// Written last once the checkout is whole, so a partial one (a concurrent
    /// or crashed `worktree add`) is never taken for a warm hit.
    fn checkout_marker(&self) -> PathBuf {
        self.root
            .join(wado_manifest::cache::git_checkout_ready_relative(
                &self.worktree_rel,
            ))
    }

    fn checked_out(&self) -> bool {
        self.worktree().is_dir() && self.checkout_marker().is_file()
    }

    fn package_marker(&self, directory: Option<&str>) -> PathBuf {
        self.root
            .join(wado_manifest::cache::git_package_ready_relative(
                &self.worktree_rel,
                directory,
            ))
    }
}

/// Check out a per-version worktree at `sha` under the Wado root, with no
/// submodule. Idempotent: a complete warm worktree is reused lock-free; a
/// missing or partial one is rebuilt under the per-repo lock, re-checking in
/// case another process finished while we waited.
fn check_out(url: &str, version: &str, sha: &str) -> Result<Checkout, ProviderError> {
    let checkout = Checkout::locate(url, version, sha)?;
    if !checkout.checked_out() {
        let _lock = lock_repo(&checkout.repo_rel)?;
        if !checkout.checked_out() {
            let repo = checkout.root.join(&checkout.repo_rel);
            ensure_repo(url, &repo)?;
            ensure_commit(url, &repo, sha)?;
            rebuild_worktree(&repo, &checkout, sha)?;
        }
    }
    Ok(checkout)
}

/// [`materialize_package`] the git package `pin` pins, on a blocking thread,
/// answering the package's directory in its worktree.
///
/// # Errors
///
/// As [`materialize_package`].
pub async fn materialize_pinned(pin: &LockedPackage) -> Result<PathBuf, ProviderError> {
    let git = pin.git().expect("a git package's pin").clone();
    let version = pin.version.clone();
    joined(
        tokio::task::spawn_blocking(move || {
            let worktree =
                materialize_package(&git.url, &version, &git.commit, git.directory.as_deref())?;
            Ok(match &git.directory {
                Some(directory) => worktree.join(directory),
                None => worktree,
            })
        })
        .await,
    )
}

/// [`check_out`], then check out the submodules the package in `directory`
/// reads (see [`check_out_package_submodules`]), returning the worktree's
/// absolute path. The rest of the repository's submodules stay out: a
/// monorepo's vendored test suites are not its packages' source.
pub fn materialize_package(
    url: &str,
    version: &str,
    sha: &str,
    directory: Option<&str>,
) -> Result<PathBuf, ProviderError> {
    let checkout = check_out(url, version, sha)?;
    let worktree = checkout.worktree();
    let marker = checkout.package_marker(directory);
    if marker.is_file() {
        return Ok(worktree);
    }
    let _lock = lock_repo(&checkout.repo_rel)?;
    if marker.is_file() {
        return Ok(worktree);
    }
    check_out_package_submodules(&worktree, directory)?;
    let parent = marker
        .parent()
        .expect("a package marker lies in a directory");
    fs::create_dir_all(parent).map_err(|e| io_err(parent, &e))?;
    fs::write(&marker, "").map_err(|e| io_err(&marker, &e))?;
    Ok(worktree)
}

/// The package the `path` dependency of the package in `directory` (`""` for
/// the root) of a checkout of `url` at `sha` names, as the checkout resolves
/// it: its directory from the worktree's root, and its manifest. `None` where
/// it names a single file.
///
/// # Errors
///
/// The checkout fails, the path leaves the repository, or the manifest there
/// cannot be read.
pub fn path_manifest(
    url: &str,
    version: &str,
    sha: &str,
    directory: &str,
    path: &str,
) -> Result<Option<(String, Manifest)>, ProviderError> {
    let package = (!directory.is_empty()).then_some(directory);
    let worktree = absolute(&materialize_package(url, version, sha, package)?);
    let reached = worktree.join(directory).join(path);
    let real = {
        let checkout = Checkout::locate(url, version, sha)?;
        let _lock = lock_repo(&checkout.repo_rel)?;
        check_out_submodules_under(&worktree, &reached)?
    };
    let Some(real) = real else {
        return Err(ProviderError::NotFound {
            source: format!("{url}@{sha}"),
            message: format!("path {path:?} from {directory:?} leaves the repository"),
        });
    };
    if real.is_file() {
        return Ok(None);
    }
    let manifest = read_package_manifest(&real)?;
    let relative = real
        .strip_prefix(&worktree)
        .expect("a path inside the worktree lies under it");
    Ok(Some((slash_separated(relative), manifest)))
}

/// The manifest of the package in `dir`, a workspace member's with what it
/// inherits from the workspace.
pub(crate) fn read_package_manifest(dir: &Path) -> Result<Manifest, ProviderError> {
    let manifest_path = dir.join(MANIFEST_FILENAME);
    let text = Disk
        .read(&manifest_path)
        .map_err(|e| io_err(&manifest_path, &e))?;
    resolve_member_manifest(dir, &text, &Disk).map_err(|e| ProviderError::InvalidManifest {
        source: manifest_path.display().to_string(),
        message: e.to_string(),
    })
}

/// Lifts Windows' 260-character path limit on what git checks out, which a
/// dependency's own files may pass; elsewhere git ignores it.
const LONG_PATHS: &str = "core.longpaths=true";

/// Check out the submodules inside the package in `directory` and inside every
/// package it reaches by `path` from its `[dependencies]` or
/// `[build-dependencies]`: what compiling it reads. A directory's submodules
/// are checked out before its manifest is read, since a package reached by
/// `path` may be a submodule itself. A `path` out of the worktree holds none of
/// its submodules, and a `path` naming a file is a pathspec that matches none.
fn check_out_package_submodules(
    worktree: &Path,
    directory: Option<&str>,
) -> Result<(), ProviderError> {
    let worktree = absolute(worktree);
    let mut pending = vec![worktree.join(directory.unwrap_or("").trim_matches('/'))];
    let mut visited: Vec<PathBuf> = Vec::new();
    while let Some(reached) = pending.pop() {
        let Some(dir) = check_out_submodules_under(&worktree, &reached)? else {
            continue;
        };
        if visited.contains(&dir) {
            continue;
        }
        visited.push(dir.clone());
        if dir.is_file() {
            continue;
        }
        let manifest = read_package_manifest(&dir)?;
        for dep in manifest
            .dependencies
            .values()
            .chain(manifest.build_dependencies.values())
        {
            if let DependencySource::Path { path, .. } = &dep.source {
                pending.push(dir.join(path));
            }
        }
    }
    Ok(())
}

/// Check out the submodules under `path` in `worktree`, returning `path`
/// folded as text, or `None` when that is out of the worktree. Each submodule
/// the folded path enters is checked out before the next component, since until
/// then nothing inside it exists. A path that a symlink takes out of the
/// worktree is out of it too: what is read there is outside the repository,
/// and no git command runs there.
fn check_out_submodules_under(
    worktree: &Path,
    path: &Path,
) -> Result<Option<PathBuf>, ProviderError> {
    let folded = normalize_path(path);
    let Ok(inside) = folded.strip_prefix(worktree) else {
        return Ok(None);
    };
    let mut dir = worktree.to_path_buf();
    for component in inside.components() {
        dir.push(component);
        if !lands_inside(worktree, &dir) {
            return Ok(None);
        }
        check_out_if_submodule(&dir)?;
    }
    if folded.is_dir() {
        submodule_update(&folded, &["--recursive", "--", "."])?;
    }
    Ok(Some(folded))
}

/// Whether reading `path` stays inside `worktree`, or `path` is not there to
/// read. A read follows a symlink, so this is the one question asked of where
/// one leads.
#[expect(
    clippy::disallowed_methods,
    reason = "an escape check asks where a link leads"
)]
fn lands_inside(worktree: &Path, path: &Path) -> bool {
    let worktree = fs::canonicalize(worktree).expect("a checked-out worktree exists");
    fs::canonicalize(path).map_or(true, |path| path.starts_with(worktree))
}

/// Check out `dir` if it is a submodule not yet checked out: git leaves one
/// as an empty directory its superproject tracks as a gitlink, or with only
/// its `.git` when cut off between the clone and the checkout.
fn check_out_if_submodule(dir: &Path) -> Result<(), ProviderError> {
    let (Some(parent), Some(name)) = (dir.parent(), dir.file_name()) else {
        return Ok(());
    };
    let unpopulated = fs::read_dir(dir)
        .is_ok_and(|mut entries| entries.all(|e| e.is_ok_and(|e| e.file_name() == ".git")));
    if !unpopulated {
        return Ok(());
    }
    let name = name.to_string_lossy();
    let entry = run_git(Some(parent), &["ls-files", "--stage", "--", &name])?;
    if entry.starts_with("160000 ") {
        submodule_update(parent, &["--", &name])?;
    }
    Ok(())
}

/// `git submodule update --init --force` in `cwd`, with `args` after it.
/// `--force` checks out a submodule already at its commit too: a run cut off
/// between a submodule's clone and its checkout leaves it there, files missing,
/// and the package's missing marker brings the walk back to finish it.
fn submodule_update(cwd: &Path, args: &[&str]) -> Result<String, ProviderError> {
    let init = ["-c", LONG_PATHS, "submodule", "update", "--init", "--force"];
    let remote = format!("a submodule of {}", cwd.display());
    let Err(offline) = network_may_be_reached(&remote) else {
        return run_git(Some(cwd), &[&init[..], args].concat());
    };
    // What the clone holds checks out with no remote: git is let reach none,
    // and fails only where it would.
    let local: Vec<&str> = init
        .into_iter()
        .chain(["--no-fetch"])
        .chain(args.iter().copied())
        .collect();
    run_git_unreaching(Some(cwd), &local).map_err(|e| ProviderError::Offline {
        message: format!("{offline}: {e}"),
    })
}

/// Rebuild the worktree from scratch at `sha`: clear any partial leftover and
/// every package marker, add the checkout, verify `HEAD`, then publish the
/// checkout's completion marker last.
fn rebuild_worktree(repo: &Path, checkout: &Checkout, sha: &str) -> Result<(), ProviderError> {
    let worktree = checkout.worktree();
    let marker = checkout.checkout_marker();
    let _ = fs::remove_file(&marker);
    let _ = fs::remove_dir_all(checkout.root.join(
        wado_manifest::cache::git_package_markers_relative(&checkout.worktree_rel),
    ));
    let _ = run_git(Some(repo), &["worktree", "prune"]);
    if worktree.exists() {
        let _ = run_git(
            Some(repo),
            &["worktree", "remove", "--force", &worktree.to_string_lossy()],
        );
    }
    run_git(
        Some(repo),
        &[
            "-c",
            LONG_PATHS,
            "worktree",
            "add",
            "--detach",
            &worktree.to_string_lossy(),
            sha,
        ],
    )?;
    let head = run_git(Some(&worktree), &["rev-parse", "HEAD"])?;
    if !head.trim().starts_with(sha) {
        return Err(ProviderError::IoError {
            path: worktree.display().to_string(),
            message: format!("worktree did not check out to {sha}"),
        });
    }
    fs::write(&marker, sha).map_err(|e| io_err(&marker, &e))
}

/// Clone the canonical repository if it is not already present. The clone is a
/// normal (non-bare) checkout so it stays ghq-browsable; `.worktrees/` is added
/// to `.git/info/exclude` so nested worktrees never show as untracked.
fn ensure_repo(url: &str, repo: &Path) -> Result<(), ProviderError> {
    if repo.join(".git").exists() {
        return Ok(());
    }
    if let Some(parent) = repo.parent() {
        fs::create_dir_all(parent).map_err(|e| io_err(parent, &e))?;
    }
    run_git_remote(url, None, &["clone", url, &repo.to_string_lossy()])?;
    let exclude = repo.join(".git").join("info").join("exclude");
    if let Ok(text) = fs::read_to_string(&exclude)
        && !text.lines().any(|l| l.trim() == ".worktrees/")
    {
        let _ = fs::write(&exclude, format!("{text}\n.worktrees/\n"));
    }
    Ok(())
}

/// Ensure the commit's objects are present, fetching if needed. Prefers a narrow
/// by-SHA fetch, falling back to a full branch+tag fetch when the server rejects
/// it (`uploadpack.allowReachableSHA1InWant` off).
fn ensure_commit(url: &str, repo: &Path, sha: &str) -> Result<(), ProviderError> {
    if commit_present(repo, sha) {
        return Ok(());
    }
    provider_may_reach(url)?;
    if run_git(Some(repo), &["fetch", "--depth", "1", "origin", sha]).is_ok()
        && commit_present(repo, sha)
    {
        return Ok(());
    }
    run_git(Some(repo), &["fetch", "--tags", "--force", "origin"])?;
    if commit_present(repo, sha) {
        return Ok(());
    }
    Err(ProviderError::NotFound {
        source: format!("{url}@{sha}"),
        message: "commit not found in the repository after fetch".to_string(),
    })
}

/// Materialize a worktree and return the absolute `[package].lib` entry path of
/// the dependency `key` names. `directory` selects a monorepo subdirectory
/// within the worktree.
pub fn materialize_entry(
    key: &str,
    url: &str,
    version: &str,
    sha: &str,
    directory: Option<&str>,
) -> Result<String, ProviderError> {
    let worktree = materialize_package(url, version, sha, directory)?;
    let pkg_dir = match directory {
        Some(dir) => worktree.join(dir),
        None => worktree,
    };
    let entry = keyed_lib_entry(key, None, &pkg_dir, &Disk).map_err(|message| {
        ProviderError::InvalidManifest {
            source: pkg_dir.display().to_string(),
            message,
        }
    })?;
    Ok(entry.display().to_string())
}

/// Prune a clone's worktree admin entries for checkouts removed on disk. Used by
/// `wado clean` after deleting the `.worktrees/` directory. Best-effort.
pub fn prune_worktrees(repo: &Path) -> Result<(), ProviderError> {
    run_git(Some(repo), &["worktree", "prune"]).map(|_| ())
}

fn commit_present(repo: &Path, sha: &str) -> bool {
    run_git(
        Some(repo),
        &["cat-file", "-e", &format!("{sha}^{{commit}}")],
    )
    .is_ok()
}

/// A `git` that finds its repository from where it runs, whatever repository
/// the environment names, as inside a hook. Like git's own spawn into another
/// repository, it clears the variables `git rev-parse --local-env-vars` lists
/// and keeps the configuration a `git -c` passed down.
pub(crate) fn command() -> Command {
    static LOCAL_ENV_VARS: OnceLock<Vec<String>> = OnceLock::new();
    let local = LOCAL_ENV_VARS.get_or_init(|| {
        // With no `git` to ask, the command built here cannot spawn either,
        // and its caller reports that.
        Command::new("git")
            .args(["rev-parse", "--local-env-vars"])
            .output()
            .map(|out| {
                String::from_utf8_lossy(&out.stdout)
                    .lines()
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    });
    let mut cmd = Command::new("git");
    for var in local {
        if var != "GIT_CONFIG_PARAMETERS" && var != "GIT_CONFIG_COUNT" {
            cmd.env_remove(var);
        }
    }
    cmd
}

/// Whether git ignores `path`, as `git check-ignore` answers: every source of
/// ignore rules git reads, `.git/info/exclude` and `core.excludesFile`
/// included. Outside a checkout, or with no `git` to ask, nothing is ignored,
/// since no commit can then take the path either way.
pub(crate) fn ignores(path: &Path) -> Result<bool, String> {
    let Some(checkout) = checkout_root(path) else {
        return Ok(false);
    };
    let output = match command()
        .current_dir(checkout)
        .args(["check-ignore", "-q", "--"])
        .arg(path)
        .output()
    {
        Ok(output) => output,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(format!("running git check-ignore: {e}")),
    };
    match output.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(format!(
            "git check-ignore {}: {}",
            path.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        )),
    }
}

/// The files of `checkout` that differ from the commit where `HEAD` parted from
/// `revision`, each relative to `checkout`: committed since, edited or deleted
/// in the working tree, or untracked and not ignored.
pub(crate) fn changed_since(checkout: &Path, revision: &str) -> Result<Vec<PathBuf>, String> {
    let ask = |args: &[&str]| {
        run_git(Some(checkout), args).map_err(|e| {
            let reason = match e {
                // What `run_git` calls any failure of git's, though none of
                // these commands reaches a network.
                ProviderError::NetworkError { message, .. } => message,
                other => other.to_string(),
            };
            format!("cannot tell what changed since {revision}: {reason}")
        })
    };
    let commit = format!("{revision}^{{commit}}");
    let commit = ask(&["rev-parse", "--verify", "--end-of-options", &commit])?;
    let parted = ask(&["merge-base", commit.trim(), "HEAD"]).map_err(|e| {
        format!("{e}\n{revision} and HEAD share no commit here; a shallow clone may lack it")
    })?;
    let changed = ask(&[
        "diff",
        "--name-only",
        "--no-renames",
        "--no-relative",
        "-z",
        parted.trim(),
    ])?;
    let untracked = ask(&["ls-files", "--others", "--exclude-standard", "-z"])?;
    Ok(changed
        .split_terminator('\0')
        .chain(untracked.split_terminator('\0'))
        .map(PathBuf::from)
        .collect())
}

/// [`run_git`] for a command that reaches `remote` over the network.
fn run_git_remote(
    remote: &str,
    cwd: Option<&Path>,
    args: &[&str],
) -> Result<String, ProviderError> {
    provider_may_reach(remote)?;
    run_git(cwd, args)
}

/// Run `git`, returning stdout on success. A missing `git` binary or a non-zero
/// exit becomes a descriptive [`ProviderError`].
fn run_git(cwd: Option<&Path>, args: &[&str]) -> Result<String, ProviderError> {
    run_command(command(), cwd, args)
}

/// [`run_git`] with every transport refused, a local one included, whatever
/// the user's configuration allows: `GIT_ALLOW_PROTOCOL` overrides each
/// `protocol.<name>.allow`, which itself overrides `protocol.allow`.
fn run_git_unreaching(cwd: Option<&Path>, args: &[&str]) -> Result<String, ProviderError> {
    let mut cmd = command();
    cmd.env("GIT_ALLOW_PROTOCOL", "");
    run_command(cmd, cwd, args)
}

fn run_command(
    mut cmd: Command,
    cwd: Option<&Path>,
    args: &[&str],
) -> Result<String, ProviderError> {
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    cmd.args(args);
    let output = cmd.output().map_err(|e| {
        if e.kind() == ErrorKind::NotFound {
            ProviderError::NotFound {
                source: "git".to_string(),
                message: "the `git` executable was not found on PATH".to_string(),
            }
        } else {
            ProviderError::NetworkError {
                url: format!("git {}", args.join(" ")),
                message: e.to_string(),
            }
        }
    })?;
    if !output.status.success() {
        // stderr is only a diagnostic, so a lossy decode is acceptable here.
        return Err(ProviderError::NetworkError {
            url: format!("git {}", args.join(" ")),
            message: String::from_utf8_lossy(&output.stderr).trim().to_string(),
        });
    }
    // stdout is parsed as data (ref lists, a manifest blob, a SHA), and stdio is
    // not guaranteed UTF-8 in general, so reject invalid bytes rather than
    // silently replacing them and parsing garbage.
    String::from_utf8(output.stdout).map_err(|e| ProviderError::InvalidManifest {
        source: format!("git {}", args.join(" ")),
        message: format!("output is not valid UTF-8: {e}"),
    })
}

fn repo_relative(url: &str) -> Result<String, ProviderError> {
    wado_manifest::cache::git_repo_relative(url).ok_or_else(|| bad_url(url))
}

fn wado_root() -> Result<PathBuf, ProviderError> {
    root().map_err(|message| ProviderError::IoError {
        path: "<wado-root>".to_string(),
        message,
    })
}

fn bad_url(url: &str) -> ProviderError {
    ProviderError::NotFound {
        source: url.to_string(),
        message: "not a host/owner/repo git URL".to_string(),
    }
}

pub(crate) fn io_err(path: &Path, e: &std::io::Error) -> ProviderError {
    let (path, message) = (path.display().to_string(), e.to_string());
    if e.kind() == ErrorKind::NotFound {
        ProviderError::NotFound {
            source: path,
            message,
        }
    } else {
        ProviderError::IoError { path, message }
    }
}

fn is_hex_sha(s: &str) -> bool {
    s.len() >= 4 && s.chars().all(|c| c.is_ascii_hexdigit())
}

/// A commit of SHA-1 or SHA-256, spelled in full.
fn is_full_sha(s: &str) -> bool {
    matches!(s.len(), 40 | 64) && is_hex_sha(s)
}

/// Hold one repository against every other mutation of it until the returned
/// file drops.
fn lock_repo(repo_rel: &str) -> Result<fs::File, ProviderError> {
    hold(&format!("{}.lock", repo_rel.replace('/', "_"))).map_err(|message| {
        ProviderError::IoError {
            path: "<wado-root>/.locks".to_string(),
            message,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use wado_manifest::Version;

    fn init_repo(dir: &Path) {
        run_git(Some(dir), &["init", "-q", "-b", "main"]).unwrap();
        run_git(Some(dir), &["config", "user.email", "t@t"]).unwrap();
        run_git(Some(dir), &["config", "user.name", "t"]).unwrap();
    }

    fn commit_all(dir: &Path, message: &str) -> String {
        run_git(Some(dir), &["add", "-A"]).unwrap();
        run_git(Some(dir), &["commit", "-q", "-m", message]).unwrap();
        run_git(Some(dir), &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string()
    }

    // A local `file://` origin exercises the real git plumbing with no network.
    fn origin_url(dir: &Path) -> String {
        format!("file://{}", dir.display())
    }

    #[test]
    fn lists_semver_tags_and_resolves_refs() {
        let tmp = tempfile::tempdir().unwrap();
        let origin = tmp.path().join("router");
        fs::create_dir(&origin).unwrap();
        init_repo(&origin);
        fs::write(
            origin.join("wado.toml"),
            "[package]\nnamespace = \"acme\"\nname=\"router\"\nversion=\"1.0.0\"\n",
        )
        .unwrap();
        let sha_10 = commit_all(&origin, "v1.0.0");
        run_git(Some(&origin), &["tag", "v1.0.0"]).unwrap();
        fs::write(origin.join("x.txt"), "x").unwrap();
        commit_all(&origin, "wip");
        run_git(Some(&origin), &["tag", "not-semver"]).unwrap();

        let url = origin_url(&origin);
        let tags = list_tags(&url).unwrap();
        assert_eq!(tags.len(), 1, "only the semver tag is kept: {tags:?}");
        assert_eq!(tags[0].version, Version::parse("1.0.0").unwrap());
        assert_eq!(tags[0].sha, sha_10);

        assert_eq!(resolve_ref(&url, "main").unwrap().len(), 40);
        assert_eq!(resolve_ref(&url, "v1.0.0").unwrap(), sha_10);
    }

    // A path folds as text, and one a symlink leads out of the worktree is out
    // of it: what would be read there is outside the repository.
    #[cfg(unix)]
    #[test]
    fn a_path_in_a_worktree_folds_as_text_and_stays_inside_it() {
        let tmp = tempfile::tempdir().unwrap();
        let worktree = tmp.path().join("worktree");
        let outside = tmp.path().join("outside");
        for dir in [worktree.join("a"), worktree.join("b"), outside.clone()] {
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("keep.txt"), "").unwrap();
        }
        init_repo(&worktree);
        std::os::unix::fs::symlink(&outside, worktree.join("out")).unwrap();
        std::os::unix::fs::symlink(worktree.join("b"), worktree.join("in")).unwrap();
        commit_all(&worktree, "tree");
        // A repository outside, holding a submodule nothing has checked out:
        // no git command reaches it through the link.
        init_repo(&outside);
        let sha = commit_all(&outside, "outside");
        fs::create_dir(outside.join("sub")).unwrap();
        let gitlink = format!("160000,{sha},sub");
        run_git(
            Some(&outside),
            &["update-index", "--add", "--cacheinfo", &gitlink],
        )
        .unwrap();
        let reached = |path: &str| check_out_submodules_under(&worktree, &worktree.join(path));
        assert_eq!(reached("a/../b").unwrap(), Some(worktree.join("b")));
        assert_eq!(reached("in").unwrap(), Some(worktree.join("in")));
        assert_eq!(reached("out").unwrap(), None);
        assert_eq!(reached("out/sub").unwrap(), None);
        assert_eq!(reached("../outside").unwrap(), None);
    }

    // A commit spelled in full names itself: no repository is asked.
    #[test]
    fn a_full_commit_resolves_without_the_repository() {
        let sha = "0123456789abcdef0123456789abcdef01234567";
        assert_eq!(resolve_ref("file:///nowhere/at/all", sha).unwrap(), sha);
    }

    #[test]
    fn fetches_manifest_and_materializes_a_worktree() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("wado-root");
        let origin = tmp.path().join("lib");
        fs::create_dir(&origin).unwrap();
        init_repo(&origin);
        fs::write(
            origin.join("wado.toml"),
            "[package]\nnamespace = \"acme\"\nname=\"lib\"\nversion=\"0.3.0\"\nlib=\"src/lib.wado\"\n",
        )
        .unwrap();
        fs::create_dir(origin.join("src")).unwrap();
        fs::write(
            origin.join("src/lib.wado"),
            "export fn f() -> i32 { return 1 }\n",
        )
        .unwrap();
        let sha = commit_all(&origin, "init");
        let url = origin_url(&origin);

        // SAFETY: single-threaded test; WADO_ROOT is process-global here.
        unsafe { std::env::set_var("WADO_ROOT", &root) };

        let manifest = fetch_manifest(&url, &sha, None).unwrap();
        assert_eq!(manifest.package.unwrap().version, "0.3.0");
        assert_eq!(
            resolve_ref(&url, &sha[..7]).unwrap(),
            sha,
            "an abbreviated commit resolves to the commit in full"
        );

        let worktree = materialize_package(&url, "0.3.0", &sha, None).unwrap();
        assert!(worktree.join("src/lib.wado").is_file());
        assert!(
            worktree.ends_with(format!(".worktrees/0.3.0-{}", &sha[..8])),
            "{}",
            worktree.display()
        );
        // A second call is a warm hit (idempotent).
        assert_eq!(
            materialize_package(&url, "0.3.0", &sha, None).unwrap(),
            worktree
        );

        unsafe { std::env::remove_var("WADO_ROOT") };
    }

    #[test]
    fn a_member_manifest_inherits_from_its_workspace_at_the_commit() {
        let tmp = tempfile::tempdir().unwrap();
        let origin = tmp.path().join("mono");
        fs::create_dir_all(origin.join("pkgs/lib")).unwrap();
        init_repo(&origin);
        fs::write(
            origin.join("wado-workspace.toml"),
            "[workspace]\nmembers = [\"pkgs/lib\"]\n\n\
             [workspace.package]\nnamespace = \"acme\"\nversion = \"0.4.0\"\n",
        )
        .unwrap();
        fs::write(
            origin.join("pkgs/lib/wado.toml"),
            "[package]\nname = \"lib\"\n",
        )
        .unwrap();
        let sha = commit_all(&origin, "init");

        let manifest = manifest_at(&origin, "origin", &sha, Some("pkgs/lib/")).unwrap();
        let package = manifest.package.unwrap();
        assert_eq!(package.namespace, "acme");
        assert_eq!(package.version, "0.4.0");
    }
}
