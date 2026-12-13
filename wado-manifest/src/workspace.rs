//! Which directories a workspace's `members` names.
//!
//! Pure path logic. Locating the governing workspace is a filesystem walk and
//! lives in `wado_lsp::host::discovery`.

use std::fmt;
use std::path::{Component, Path, PathBuf};

pub const MANIFEST_FILENAME: &str = "wado.toml";

/// A workspace's file. It and a `wado.toml` never share a directory.
pub const WORKSPACE_FILENAME: &str = "wado-workspace.toml";

/// Why a `members` entry names no member directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InvalidMember {
    /// Empty, or `.` alone: the workspace's own directory, which holds no
    /// `wado.toml`.
    Empty,
    /// Absolute, or reaching above the workspace with `..`.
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
/// directory, with any `.` component dropped.
///
/// # Errors
///
/// The entry names no directory below the workspace's.
pub fn member_dir(member: &str) -> Result<PathBuf, InvalidMember> {
    if member.contains('*') {
        return Err(InvalidMember::Wildcard);
    }
    let mut dir = PathBuf::new();
    for component in Path::new(member).components() {
        match component {
            Component::Normal(name) => dir.push(name),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(InvalidMember::OutsideWorkspace);
            }
        }
    }
    if dir.as_os_str().is_empty() {
        return Err(InvalidMember::Empty);
    }
    Ok(dir)
}

/// Whether `member_dir` is a directory `members` names. No filesystem walk. An
/// entry that names no directory governs nothing: `members` may come from a
/// lenient read of a workspace file that full parsing rejects.
#[must_use]
pub fn workspace_governs(root_dir: &Path, members: &[String], member_dir_path: &Path) -> bool {
    let Ok(rel) = member_dir_path.strip_prefix(root_dir) else {
        return false;
    };
    members
        .iter()
        .any(|member| member_dir(member).is_ok_and(|dir| dir == rel))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_named_directory_is_governed() {
        let root = PathBuf::from("/ws");
        let members = ["member".to_string(), "./packages/a".to_string()];
        assert!(workspace_governs(&root, &members, &root.join("member")));
        assert!(workspace_governs(&root, &members, &root.join("packages/a")));
    }

    #[test]
    fn an_unnamed_directory_is_not_governed() {
        // A directory under the root but outside `members` inherits nothing,
        // nor does one below a member.
        let root = PathBuf::from("/ws");
        let members = ["member".to_string()];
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
            &["member".to_string()],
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
        assert_eq!(member_dir("."), Err(InvalidMember::Empty));
        assert_eq!(member_dir(""), Err(InvalidMember::Empty));
        assert_eq!(member_dir("a/./b/"), Ok(PathBuf::from("a/b")));
    }
}
