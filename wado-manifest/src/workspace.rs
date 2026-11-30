//! Workspace-member matching rules.
//!
//! Pure path logic. Locating the governing workspace is a filesystem walk and
//! lives in `wado_lsp::host::discovery`.

use std::path::Path;

use crate::path_pattern::PathPattern;

pub const MANIFEST_FILENAME: &str = "wado.toml";

/// A workspace's file. It and a `wado.toml` never share a directory.
pub const WORKSPACE_FILENAME: &str = "wado-workspace.toml";

/// Whether `member_dir` matches any `members` pattern, evaluated against the
/// member path relative to the workspace root. No filesystem walk. A pattern
/// that does not parse governs nothing: `members` may come from a lenient read
/// of a workspace file that full parsing rejects.
#[must_use]
pub fn workspace_governs(root_dir: &Path, members: &[String], member_dir: &Path) -> bool {
    let Ok(rel) = member_dir.strip_prefix(root_dir) else {
        return false;
    };
    members
        .iter()
        .any(|pattern| PathPattern::parse(pattern).is_ok_and(|p| p.matches(rel)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn a_members_glob_covers_its_directory() {
        let root = PathBuf::from("/ws");
        let members = ["member".to_string(), "packages/*".to_string()];
        assert!(workspace_governs(&root, &members, &root.join("member")));
        assert!(workspace_governs(&root, &members, &root.join("packages/a")));
    }

    #[test]
    fn an_uncovered_directory_is_not_governed() {
        // A directory under the root but outside `members` inherits nothing.
        let root = PathBuf::from("/ws");
        let members = ["member".to_string()];
        assert!(!workspace_governs(&root, &members, &root.join("outsider")));
    }

    #[test]
    fn a_star_does_not_cross_directories() {
        let root = PathBuf::from("/ws");
        let members = ["packages/*".to_string()];
        assert!(!workspace_governs(
            &root,
            &members,
            &root.join("packages/a/nested")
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
}
