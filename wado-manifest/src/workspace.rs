//! Which directories a workspace's `members` names.
//!
//! Pure path logic. Locating the governing workspace is a filesystem walk and
//! lives in `wado_lsp::host::discovery`.

use std::fmt;
use std::path::{Path, PathBuf};

pub const MANIFEST_FILENAME: &str = "wado.toml";

/// A workspace's file. It and a `wado.toml` never share a directory.
pub const WORKSPACE_FILENAME: &str = "wado-workspace.toml";

/// Why a `members` entry names no member directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InvalidMember {
    /// Empty, or `.` alone: the workspace's own directory, which holds no
    /// `wado.toml`.
    Empty,
    /// Absolute, reaching above the workspace with `..`, or holding a `\` or
    /// a `:`, which some host reads as a separator or a drive.
    OutsideWorkspace,
    /// A `*`: a member is named, never matched, so what the workspace holds
    /// does not depend on which other directories sit beside it.
    Wildcard,
}

impl fmt::Display for InvalidMember {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            InvalidMember::Empty => write!(f, "a member must name a directory below the workspace"),
            InvalidMember::OutsideWorkspace => {
                write!(f, "a member must be a relative path inside the workspace")
            }
            InvalidMember::Wildcard => {
                write!(f, "a member is a directory, not a pattern: list each one")
            }
        }
    }
}

impl std::error::Error for InvalidMember {}

/// The directory a `members` entry names, relative to the workspace's
/// directory, with any `.` component dropped. The entry is `/`-separated text
/// on every host.
///
/// # Errors
///
/// The entry names no directory below the workspace's.
pub fn member_dir(member: &str) -> Result<PathBuf, InvalidMember> {
    if member.contains('*') {
        return Err(InvalidMember::Wildcard);
    }
    if member.starts_with('/') || member.contains(['\\', ':']) {
        return Err(InvalidMember::OutsideWorkspace);
    }
    let mut dir = PathBuf::new();
    for name in member.split('/') {
        match name {
            "" | "." => {}
            ".." => return Err(InvalidMember::OutsideWorkspace),
            name => dir.push(name),
        }
    }
    if dir.as_os_str().is_empty() {
        return Err(InvalidMember::Empty);
    }
    Ok(dir)
}

/// Whether `member_dir_path` lies at one of `members`, each relative to
/// `root_dir`. No filesystem walk.
#[must_use]
pub fn workspace_governs(root_dir: &Path, members: &[PathBuf], member_dir_path: &Path) -> bool {
    member_dir_path
        .strip_prefix(root_dir)
        .is_ok_and(|rel| members.iter().any(|dir| dir == rel))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dirs(members: &[&str]) -> Vec<PathBuf> {
        members.iter().map(|m| member_dir(m).unwrap()).collect()
    }

    #[test]
    fn a_named_directory_is_governed() {
        let root = PathBuf::from("/ws");
        let members = dirs(&["member", "./packages/a"]);
        assert!(workspace_governs(&root, &members, &root.join("member")));
        assert!(workspace_governs(&root, &members, &root.join("packages/a")));
    }

    #[test]
    fn an_unnamed_directory_is_not_governed() {
        // A directory under the root but outside `members` inherits nothing,
        // nor does one below a member.
        let root = PathBuf::from("/ws");
        let members = dirs(&["member"]);
        assert!(!workspace_governs(&root, &members, &root.join("outsider")));
        assert!(!workspace_governs(
            &root,
            &members,
            &root.join("member/nested")
        ));
    }

    #[test]
    fn a_directory_outside_the_root_is_not_governed() {
        assert!(!workspace_governs(
            Path::new("/ws"),
            &dirs(&["member"]),
            Path::new("/elsewhere/member"),
        ));
    }

    #[test]
    fn an_entry_naming_no_directory_below_the_workspace_is_refused() {
        assert_eq!(member_dir("packages/*"), Err(InvalidMember::Wildcard));
        assert_eq!(member_dir("**"), Err(InvalidMember::Wildcard));
        assert_eq!(
            member_dir("../sibling"),
            Err(InvalidMember::OutsideWorkspace)
        );
        assert_eq!(member_dir("/abs"), Err(InvalidMember::OutsideWorkspace));
        assert_eq!(
            member_dir("a\\..\\..\\b"),
            Err(InvalidMember::OutsideWorkspace)
        );
        assert_eq!(member_dir("C:/a"), Err(InvalidMember::OutsideWorkspace));
        assert_eq!(member_dir("."), Err(InvalidMember::Empty));
        assert_eq!(member_dir(""), Err(InvalidMember::Empty));
        assert_eq!(member_dir("a/./b/"), Ok(PathBuf::from("a/b")));
    }
}
