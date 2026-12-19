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
}
