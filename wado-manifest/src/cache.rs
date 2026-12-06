//! Shared dependency-cache layout: the ghq-style path a fetched registry
//! artifact occupies under the cache root (`~/wado/`, see the CLI-subcommands
//! WEP). Kept here — pure, portable string logic with no filesystem or
//! environment access — so both the CLI (which resolves the root and fetches)
//! and the language server (which reads a warm cache offline) derive an
//! identical path from one place.

/// The cache-root-relative path (forward-slash separated) a registry artifact
/// occupies:
/// `{host}/{prefix?}/{ns}/{name}/[{world_segment}/]{version}/{algorithm}-{hex}/component.wasm`.
///
/// `registry_url` is an `oci://<host>[/<prefix>]` URL; `coordinate` is an
/// `ns:pkg` package. `world_segment` names a non-library world sub-path (a Kiln
/// generator publishes to `core-kiln-generator`); `None` is the package's
/// library component. `integrity` is the `algorithm:hex` digest of the
/// manifest the artifact is pulled by, so one path holds one content: a tag
/// moved to another manifest caches beside the first, and two pulls of one
/// digest write the same bytes. Returns `None` for a non-`oci://` URL, a bare
/// coordinate or a digest of another shape — mirroring `wado publish`'s push
/// layout, so a fetched artifact caches where it was pulled from.
#[must_use]
pub fn registry_cache_relative(
    registry_url: &str,
    coordinate: &str,
    world_segment: Option<&str>,
    version: &str,
    integrity: &str,
) -> Option<String> {
    let dir = registry_cache_version_relative(registry_url, coordinate, world_segment, version)?;
    Some(format!("{dir}/{}", digest_component_relative(integrity)?))
}

/// The cache-root-relative directory holding every cached digest of one
/// version of an artifact, as [`registry_cache_relative`] lays it out.
#[must_use]
pub fn registry_cache_version_relative(
    registry_url: &str,
    coordinate: &str,
    world_segment: Option<&str>,
    version: &str,
) -> Option<String> {
    let dir = registry_cache_dir_relative(registry_url, coordinate, world_segment)?;
    Some(format!("{dir}/{version}"))
}

/// Under a version directory, the path of the component pulled by `integrity`.
#[must_use]
pub fn digest_component_relative(integrity: &str) -> Option<String> {
    Some(format!("{}/{COMPONENT_FILE}", digest_segment(integrity)?))
}

/// The file a cached registry artifact is.
pub const COMPONENT_FILE: &str = "component.wasm";

/// The path segment naming the digest `algorithm:hex`: `algorithm-hex`, as a
/// `:` is no file name on every host.
#[must_use]
pub fn digest_segment(integrity: &str) -> Option<String> {
    let (algorithm, hex) = integrity.split_once(':')?;
    let plain = |s: &str, ok: fn(char) -> bool| !s.is_empty() && s.chars().all(ok);
    (plain(algorithm, |c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && plain(hex, |c| c.is_ascii_hexdigit()))
    .then(|| format!("{algorithm}-{hex}"))
}

/// The digest a [`digest_segment`] names, or `None` for another file name.
#[must_use]
pub fn segment_digest(segment: &str) -> Option<String> {
    let (algorithm, hex) = segment.split_once('-')?;
    let integrity = format!("{algorithm}:{hex}");
    (digest_segment(&integrity).as_deref() == Some(segment)).then_some(integrity)
}

/// The cache-root-relative directory holding every cached version of one
/// artifact. Listing it is how an offline resolution finds what is cached.
#[must_use]
pub fn registry_cache_dir_relative(
    registry_url: &str,
    coordinate: &str,
    world_segment: Option<&str>,
) -> Option<String> {
    let stripped = registry_url.strip_prefix("oci://")?.trim_matches('/');
    let (host, prefix) = match stripped.split_once('/') {
        Some((h, p)) => (h, p.trim_matches('/')),
        None => (stripped, ""),
    };
    let (namespace, name) = coordinate.split_once(':')?;

    let mut parts = vec![host];
    if !prefix.is_empty() {
        parts.push(prefix);
    }
    parts.push(namespace);
    parts.push(name);
    if let Some(segment) = world_segment {
        parts.push(segment);
    }
    Some(parts.join("/"))
}

/// The cache-root-relative path of a git dependency's canonical clone:
/// `{host}/{owner}/{repo}`. This is the ghq-compatible checkout that hosts the
/// shared object store; per-version worktrees nest under it (see
/// [`git_worktree_relative`]).
///
/// `url` is any git URL — `https://host/owner/repo(.git)`,
/// `git@host:owner/repo(.git)`, or `ssh://git@host/owner/repo` — normalized to
/// `host/owner/repo`. Returns `None` when the URL has no `host/owner/repo` shape.
#[must_use]
pub fn git_repo_relative(url: &str) -> Option<String> {
    parse_git_url(url)
}

/// The cache-root-relative path of a git dependency's per-version worktree:
/// `{host}/{owner}/{repo}/.worktrees/{version}-{short-ref}`. `short-ref` is the
/// first 8 hex of `resolved_ref` (or the whole ref when shorter). Nesting under
/// the canonical clone keeps `ghq list` to one entry per repo. Returns `None`
/// for an unparseable URL.
#[must_use]
pub fn git_worktree_relative(url: &str, version: &str, resolved_ref: &str) -> Option<String> {
    let repo = git_repo_relative(url)?;
    let short = &resolved_ref[..resolved_ref.len().min(8)];
    Some(format!("{repo}/.worktrees/{version}-{short}"))
}

/// Beside the worktree at `worktree_relative`, the marker written last once its
/// checkout is complete, submodules aside.
#[must_use]
pub fn git_checkout_ready_relative(worktree_relative: &str) -> String {
    format!("{worktree_relative}.ready")
}

/// Beside the worktree at `worktree_relative`, the directory holding one marker
/// per package of it: see [`git_package_ready_relative`].
#[must_use]
pub fn git_package_markers_relative(worktree_relative: &str) -> String {
    format!("{worktree_relative}.packages")
}

/// The marker written last once the package in `directory` of the worktree at
/// `worktree_relative` can be read: checked out, with the submodules inside it
/// and inside every package it reaches by `path`. `None` is the repository root.
#[must_use]
pub fn git_package_ready_relative(worktree_relative: &str, directory: Option<&str>) -> String {
    let markers = git_package_markers_relative(worktree_relative);
    match package_directory(directory) {
        Some(dir) => format!("{markers}/{dir}/.ready"),
        None => format!("{markers}/.ready"),
    }
}

/// A package's directory in its repository, `None` for the repository root,
/// each however it is spelled: `.` segments and repeated `/`s name nothing.
pub(crate) fn package_directory(directory: Option<&str>) -> Option<String> {
    let segments: Vec<&str> = directory?
        .split('/')
        .filter(|segment| !matches!(*segment, "" | "."))
        .collect();
    (!segments.is_empty()).then(|| segments.join("/"))
}

/// Normalize a git URL to `{host}/{owner}/{repo}`, stripping a scheme, an
/// optional `user@`, a trailing `.git`, and any trailing slash. Handles the
/// scp-like `git@host:owner/repo` form (colon after the host) as well as URL
/// forms. Returns `None` when the URL lacks a `host/owner/repo` shape.
fn parse_git_url(url: &str) -> Option<String> {
    // Strip a scheme (`https://`, `ssh://`, `git://`, …).
    let after_scheme = url.split_once("://").map(|(_, rest)| rest).unwrap_or(url);
    // Strip an optional `user@`.
    let after_user = after_scheme
        .rsplit_once('@')
        .map(|(_, rest)| rest)
        .unwrap_or(after_scheme);
    // The scp-like form uses `host:owner/repo`; URL forms use `host/owner/repo`.
    // A `:` before the first `/` is the scp separator, normalized to `/`.
    let normalized = match (after_user.find(':'), after_user.find('/')) {
        (Some(colon), slash) if slash.is_none_or(|s| colon < s) => {
            format!("{}/{}", &after_user[..colon], &after_user[colon + 1..])
        }
        _ => after_user.to_string(),
    };
    let trimmed = normalized.trim_end_matches('/').trim_suffix(".git");
    let segments: Vec<&str> = trimmed.split('/').filter(|s| !s.is_empty()).collect();
    // A `file://` URL or a bare absolute path (used for local repos and tests)
    // has no `host/owner/repo` prefix, so key it on the trailing three path
    // components. A remote URL keeps its full path so nested groups (GitLab
    // subgroups `host/group/sub/repo`) stay distinct; `host/owner/repo` is the
    // common three-segment case.
    let is_local = url.starts_with("file://") || after_scheme.starts_with('/');
    if is_local {
        match segments.as_slice() {
            [.., host, owner, repo] => Some(format!("{host}/{owner}/{repo}")),
            _ => None,
        }
    } else if segments.len() >= 3 {
        Some(segments.join("/"))
    } else {
        None
    }
}

/// The repository a git URL names, whichever way it is spelled: `host/path`
/// with the host lowercased, and no scheme, `user@`, trailing `.git` or
/// trailing slash, so `https://GitHub.com/o/r.git` and `git@github.com:o/r`
/// name one repository. The path keeps its case, which a host may tell apart.
/// A local repository (`file://` or an absolute path) keeps its whole path,
/// `.git` included: on disk `r` and `r.git` are two directories.
/// `None` for a URL with no `host/path` shape.
#[must_use]
pub fn git_identity(url: &str) -> Option<String> {
    let after_scheme = url.split_once("://").map_or(url, |(_, rest)| rest);
    if url.starts_with("file://") || after_scheme.starts_with('/') {
        let path: String = after_scheme
            .split('/')
            .filter(|segment| !matches!(*segment, "" | "."))
            .flat_map(|segment| ["/", segment])
            .collect();
        return Some(format!("file{path}"));
    }
    let relative = parse_git_url(url)?;
    let (host, path) = relative.split_once('/')?;
    Some(format!("{}/{path}", host.to_ascii_lowercase()))
}

#[cfg(test)]
mod tests {
    use super::{
        git_identity, git_repo_relative, git_worktree_relative, registry_cache_relative,
        segment_digest,
    };

    #[test]
    fn git_identity_is_one_across_spellings() {
        for url in [
            "https://github.com/user/router.git",
            "https://GitHub.com/user/router/",
            "git@github.com:user/router.git",
            "ssh://git@github.com/user/router",
        ] {
            assert_eq!(
                git_identity(url).as_deref(),
                Some("github.com/user/router"),
                "{url}"
            );
        }
        assert_eq!(
            git_identity("https://github.com/User/Router").as_deref(),
            Some("github.com/User/Router")
        );
        // A directory's name is all of it: `greet` and `greet.git` are two.
        // A `.` segment or a doubled `/` names the directory it stands in.
        for url in [
            "file:///tmp/t/acme/greet.git",
            "/tmp/t/acme/greet.git/",
            "/tmp/t/./acme//greet.git",
        ] {
            assert_eq!(
                git_identity(url).as_deref(),
                Some("file/tmp/t/acme/greet.git"),
                "{url}"
            );
        }
        assert_eq!(git_identity("not a url"), None);
    }

    #[test]
    fn library_component_layout() {
        assert_eq!(
            registry_cache_relative(
                "oci://ghcr.io",
                "wado-lang:cm-catalog",
                None,
                "0.1.0",
                "sha256:0a"
            ),
            Some("ghcr.io/wado-lang/cm-catalog/0.1.0/sha256-0a/component.wasm".to_string())
        );
    }

    #[test]
    fn registry_prefix_is_kept() {
        assert_eq!(
            registry_cache_relative("oci://ghcr.io/acme", "ns:pkg", None, "1.2.3", "sha256:0a"),
            Some("ghcr.io/acme/ns/pkg/1.2.3/sha256-0a/component.wasm".to_string())
        );
    }

    #[test]
    fn generator_world_subpath() {
        assert_eq!(
            registry_cache_relative(
                "oci://ghcr.io",
                "wado-lang:gale",
                Some("core-kiln-generator"),
                "0.0.9",
                "sha256:0a"
            ),
            Some(
                "ghcr.io/wado-lang/gale/core-kiln-generator/0.0.9/sha256-0a/component.wasm"
                    .to_string()
            )
        );
    }

    #[test]
    fn rejects_non_oci_url_bare_coordinate_and_other_digests() {
        for (url, coordinate, integrity) in [
            ("https://wa.dev", "ns:pkg", "sha256:0a"),
            ("oci://ghcr.io", "pkg", "sha256:0a"),
            ("oci://ghcr.io", "ns:pkg", "0a"),
            ("oci://ghcr.io", "ns:pkg", "sha256:../x"),
            ("oci://ghcr.io", "ns:pkg", "SHA:0a"),
        ] {
            assert!(
                registry_cache_relative(url, coordinate, None, "1.0.0", integrity).is_none(),
                "{url} {coordinate} {integrity}"
            );
        }
    }

    #[test]
    fn a_digest_segment_names_its_digest_back() {
        assert_eq!(segment_digest("sha256-0a").as_deref(), Some("sha256:0a"));
        for other in ["component.wasm", "sha256-", "-0a", "sha256-0a-1"] {
            assert_eq!(segment_digest(other), None, "{other}");
        }
    }

    #[test]
    fn git_repo_layout_across_url_forms() {
        for url in [
            "https://github.com/user/router.git",
            "https://github.com/user/router",
            "git@github.com:user/router.git",
            "ssh://git@github.com/user/router.git",
            "git://github.com/user/router.git/",
        ] {
            assert_eq!(
                git_repo_relative(url).as_deref(),
                Some("github.com/user/router"),
                "url {url:?}"
            );
        }
    }

    #[test]
    fn git_worktree_nests_under_the_repo_with_short_ref() {
        assert_eq!(
            git_worktree_relative(
                "https://github.com/user/router.git",
                "1.0.2",
                "abc1234def5678901234567890abcdef12345678"
            ),
            Some("github.com/user/router/.worktrees/1.0.2-abc1234d".to_string())
        );
    }

    #[test]
    fn git_short_ref_tolerates_a_short_sha() {
        assert_eq!(
            git_worktree_relative("https://x/o/r.git", "0.1.0", "abc"),
            Some("x/o/r/.worktrees/0.1.0-abc".to_string())
        );
    }

    #[test]
    fn git_rejects_remote_urls_without_owner_repo() {
        assert!(git_repo_relative("https://github.com/only-owner").is_none());
        assert!(git_repo_relative("not a url").is_none());
    }

    #[test]
    fn git_remote_url_keeps_nested_subgroup_path() {
        assert_eq!(
            git_repo_relative("https://gitlab.com/group/sub/repo.git").as_deref(),
            Some("gitlab.com/group/sub/repo")
        );
        assert_eq!(
            git_worktree_relative(
                "https://gitlab.com/group/sub/repo.git",
                "1.0.0",
                "abcd1234ef"
            )
            .as_deref(),
            Some("gitlab.com/group/sub/repo/.worktrees/1.0.0-abcd1234")
        );
    }

    #[test]
    fn git_local_and_file_urls_key_on_trailing_segments() {
        assert_eq!(
            git_repo_relative("file:///tmp/t/github.com/user/router").as_deref(),
            Some("github.com/user/router")
        );
        assert_eq!(
            git_repo_relative("/home/me/src/acme/widget").as_deref(),
            Some("src/acme/widget")
        );
    }
}
