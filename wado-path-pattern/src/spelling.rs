//! A path folded by its spelling alone, as `docs/spec-paths.md` states. It never
//! asks the filesystem, so it is the same on every host and builds for
//! `wasm32-unknown-unknown`. `core:fs` folds by the same rules, and both read
//! the cases they must agree on from `wado-compiler/lib/core/fs/paths.json`.

use std::fmt;

/// Why a spelling names no path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpellingError {
    /// `C:a`: relative to the drive's current directory, which only the host
    /// knows.
    DriveRelative,
    /// `//server` with no share name after it.
    IncompleteShare,
}

impl fmt::Display for SpellingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SpellingError::DriveRelative => write!(
                f,
                "a drive must be followed by `/`: `C:x` is relative to the drive's current directory"
            ),
            SpellingError::IncompleteShare => {
                write!(f, "a share must be spelled `//server/share`")
            }
        }
    }
}

impl std::error::Error for SpellingError {}

/// `path` folded: an empty or `.` component dropped, and `name/..` cancelled.
/// A relative path keeps a leading `..`, a rooted one drops it, and the base
/// is `.`.
pub fn fold(path: &str) -> Result<String, SpellingError> {
    let (root, rest) = split_root(path)?;
    let mut names: Vec<&str> = Vec::new();
    for name in rest.split('/') {
        match name {
            "" | "." => {}
            ".." => match names.last() {
                Some(&last) if last != ".." => {
                    names.pop();
                }
                Some(_) | None => {
                    if root.is_none() {
                        names.push("..");
                    }
                }
            },
            name => names.push(name),
        }
    }
    // Judged again after folding: `./C:a` folds to `C:a`, and `a/../C:/x` to
    // what reads as the root `C:/x`.
    if root.is_none() && names.first().is_some_and(|first| reads_as_drive(first)) {
        return Err(SpellingError::DriveRelative);
    }
    let body = names.join("/");
    Ok(match root {
        Some(root) => format!("{root}/{body}"),
        None if body.is_empty() => ".".to_string(),
        None => body,
    })
}

/// The folded spelling of `path`, a path the operating system gave: the one
/// entry from the host's paths into spellings. Elsewhere its text is its
/// spelling. On Windows `\` separates too, a verbatim `\\?\C:\x` is `C:/x` and
/// `\\?\UNC\server\share\x` is `//server/share/x`, and a drive-relative path
/// is made absolute first, since the host alone knows the drive's current
/// directory.
///
/// # Errors
/// The spelling's refusal: on a host other than Windows, a relative path whose
/// first name starts as a drive does (a file named `C:x`).
pub fn of_host(path: &std::path::Path) -> Result<String, SpellingError> {
    #[cfg(windows)]
    {
        use std::path::Component;
        let drive_relative =
            matches!(path.components().next(), Some(Component::Prefix(_))) && !path.has_root();
        let absolute;
        let path = if drive_relative {
            absolute = std::path::absolute(path).expect("a drive-relative path is not empty");
            absolute.as_path()
        } else {
            path
        };
        fold(&windows_text(&path.to_string_lossy()))
    }
    #[cfg(not(windows))]
    fold(&path.to_string_lossy())
}

/// A Windows path's text with `/` separating, its verbatim prefix taken off,
/// and its drive's letter in upper case: `c:` and `C:` are one drive.
#[cfg_attr(not(windows), allow(dead_code))]
fn windows_text(text: &str) -> String {
    let text = match (text.strip_prefix(r"\\?\UNC\"), text.strip_prefix(r"\\?\")) {
        (Some(share), _) => format!(r"\\{share}"),
        (None, Some(path)) => path.to_string(),
        (None, None) => text.to_string(),
    };
    let mut text = text.replace('\\', "/");
    if reads_as_drive(&text) {
        text[..1].make_ascii_uppercase();
    }
    text
}

/// `path` read from the directory `base`, folded. A rooted `path` names itself,
/// and an empty `base` is `.`, as `fold` spells it.
pub fn join(base: &str, path: &str) -> Result<String, SpellingError> {
    match split_root(path)? {
        (None, _) if !base.is_empty() => fold(&format!("{base}/{path}")),
        _ => fold(path),
    }
}

/// Whether `path` starts as a root does: `/`, or a drive's letter and `:`.
pub fn is_rooted(path: &str) -> bool {
    path.starts_with('/') || reads_as_drive(path)
}

/// The spelling that names `target` when read from the directory `base`, both
/// folded first. `None` where no spelling does: either refused, the two under
/// different roots, or `base` past a `..` that `target` does not climb, which
/// would need the names of the directories it climbed out of.
pub fn relative(base: &str, target: &str) -> Option<String> {
    let (base, target) = (fold(base).ok()?, fold(target).ok()?);
    let (base_root, base_rest) = split_root(&base).ok()?;
    let (target_root, target_rest) = split_root(&target).ok()?;
    if base_root != target_root {
        return None;
    }
    let base_names: Vec<&str> = base_rest.split('/').filter(|name| !is_base(name)).collect();
    let target_names: Vec<&str> = target_rest
        .split('/')
        .filter(|name| !is_base(name))
        .collect();
    let common = base_names
        .iter()
        .zip(&target_names)
        .take_while(|(a, b)| a == b)
        .count();
    if base_names[common..].contains(&"..") {
        return None;
    }
    let mut out: Vec<&str> = vec![".."; base_names.len() - common];
    out.extend(&target_names[common..]);
    Some(if out.is_empty() {
        ".".to_string()
    } else {
        out.join("/")
    })
}

/// Whether a component of a folded spelling is the base itself, which only a
/// relative path or a bare root spells.
fn is_base(name: &str) -> bool {
    name.is_empty() || name == "."
}

/// `path`'s root without its closing `/` (empty for `/`, `C:`, or
/// `//server/share`), or `None` for a relative path; and what follows it.
fn split_root(path: &str) -> Result<(Option<&str>, &str), SpellingError> {
    if let Some(after) = path.strip_prefix("//")
        && !after.starts_with('/')
    {
        let mut parts = after.splitn(3, '/');
        let server = parts.next().unwrap_or_default();
        let share = parts.next().unwrap_or_default();
        if server.is_empty() || share.is_empty() {
            return Err(SpellingError::IncompleteShare);
        }
        let end = "//".len() + server.len() + "/".len() + share.len();
        return Ok((Some(&path[..end]), parts.next().unwrap_or_default()));
    }
    if let Some(rest) = path.strip_prefix('/') {
        return Ok((Some(""), rest));
    }
    if reads_as_drive(path) {
        return match path.as_bytes().get(2) {
            Some(b'/') => Ok((Some(&path[..2]), &path[3..])),
            Some(_) | None => Err(SpellingError::DriveRelative),
        };
    }
    Ok((None, path))
}

/// Whether `name` starts as a drive does: one ASCII letter, then `:`.
fn reads_as_drive(name: &str) -> bool {
    let bytes = name.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(serde::Deserialize)]
    struct Cases {
        spellings: Vec<Case>,
    }

    #[derive(serde::Deserialize)]
    struct Case {
        path: String,
        toolchain: Option<String>,
    }

    #[test]
    fn the_shared_cases_fold_as_written() {
        let cases: Cases =
            serde_json::from_str(include_str!("../../wado-compiler/lib/core/fs/paths.json"))
                .expect("the shared cases must parse");
        for case in cases.spellings {
            assert_eq!(fold(&case.path).ok(), case.toolchain, "{:?}", case.path);
        }
    }

    #[test]
    fn a_path_joins_onto_its_base_unless_rooted() {
        for (base, path, joined) in [
            ("pkgs/a", "../b", Some("pkgs/b")),
            (".", "./a", Some("a")),
            ("", "./a", Some("a")),
            ("", "..", Some("..")),
            ("a", "../../b", Some("../b")),
            ("/repo/app", "../b", Some("/repo/b")),
            ("/repo", "/other/x", Some("/other/x")),
            ("C:/repo", "D:/x/../y", Some("D:/y")),
            ("//srv/share/a", "../../x", Some("//srv/share/x")),
            ("x", r"..\b", Some(r"x/..\b")),
            ("x", "C:a", None),
            ("..", "C:a", None),
        ] {
            assert_eq!(
                join(base, path).ok().as_deref(),
                joined,
                "{base:?} + {path:?}"
            );
        }
    }

    #[test]
    fn a_windows_path_reads_with_slashes_and_no_verbatim_prefix() {
        for (text, spelled) in [
            (r"C:\a\b", "C:/a/b"),
            (r"\\?\D:\a\gen.wado", "D:/a/gen.wado"),
            (r"\\?\c:\p", "C:/p"),
            (r"\\?\UNC\srv\share\x", "//srv/share/x"),
            (r"\\srv\share\x", "//srv/share/x"),
            (r"a\..\b", "b"),
        ] {
            assert_eq!(
                fold(&windows_text(text)).as_deref(),
                Ok(spelled),
                "{text:?}"
            );
        }
    }

    #[test]
    fn a_host_path_is_its_spelling() {
        let path = std::path::Path::new("/a/./b/../c");
        assert_eq!(of_host(path).as_deref(), Ok("/a/c"));
    }

    #[test]
    fn a_rooted_path_starts_as_a_root_does() {
        for path in ["/", "/a", "//srv/share", "C:/a", "C:a", "c:"] {
            assert!(is_rooted(path), "{path:?}");
        }
        for path in ["a", "./a", "../a", r"\a", "ab:c", "a/C:b", ""] {
            assert!(!is_rooted(path), "{path:?}");
        }
    }

    #[test]
    fn a_relative_spelling_rejoins_with_its_base() {
        for (base, target, expected) in [
            ("/p/src", "/p/src/gen/x.wado", Some("gen/x.wado")),
            ("/p/src", "/p/shared/h.wado", Some("../shared/h.wado")),
            ("/p/a/b", "/p/x.wado", Some("../../x.wado")),
            ("/p/src", "/p/src", Some(".")),
            (".", "./x.wado", Some("x.wado")),
            (".", "../../x.wado", Some("../../x.wado")),
            ("src", "shared/h.wado", Some("../shared/h.wado")),
            ("../a", "../a/x.wado", Some("x.wado")),
            ("../a", "../b.wado", Some("../b.wado")),
            ("..", "../../b.wado", Some("../b.wado")),
            ("C:/p", "C:/p/x", Some("x")),
            ("//srv/share/p", "//srv/share/x", Some("../x")),
            ("../lib", "src/x.wado", None),
            ("/p/src", "rel/x.wado", None),
            ("C:/p", "D:/p", None),
            ("C:/p", "/p", None),
            ("//srv/share", "//srv/other", None),
            ("a", "C:a", None),
        ] {
            let relative = relative(base, target);
            assert_eq!(relative.as_deref(), expected, "{target:?} from {base:?}");
            if let Some(relative) = relative {
                assert_eq!(
                    join(base, &relative),
                    fold(target),
                    "{target:?} from {base:?}"
                );
            }
        }
    }
}
