//! A path folded by its text alone, as `docs/spec-paths.md` states. It never
//! asks the filesystem, so it is the same on every host and builds for
//! `wasm32-unknown-unknown`. `core:fs` folds by the same rules, and both read
//! the cases they must agree on from `wado-compiler/lib/core/fs/paths.json`.

use std::fmt;

/// Why a text names no path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathError {
    /// `C:a`: relative to the drive's current directory, which only the host
    /// knows.
    DriveRelative,
    /// `//server` with no share name after it.
    IncompleteShare,
}

impl fmt::Display for PathError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PathError::DriveRelative => write!(
                f,
                "a drive must be followed by `/`: `C:x` is relative to the drive's current directory"
            ),
            PathError::IncompleteShare => {
                write!(f, "a share must be written `//server/share`")
            }
        }
    }
}

impl std::error::Error for PathError {}

/// A folded path: an empty or `.` component dropped, and `name/..` cancelled.
/// A relative path keeps a leading `..`, a rooted one drops it, and the base
/// is `.`. A relative path that starts with a name starts with `./`, so its
/// text is also the specifier a `use` writes for it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct WadoPath(String);

impl WadoPath {
    /// `text` folded.
    pub fn parse(text: &str) -> Result<Self, PathError> {
        let (root, rest) = split_root(text)?;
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
            return Err(PathError::DriveRelative);
        }
        Ok(Self(match root {
            Some(root) => format!("{root}/{}", names.join("/")),
            None => relative_text(&names),
        }))
    }

    /// `path` folded, a path the operating system gave: the one entry from the
    /// host's paths into Wado paths. Elsewhere its text is folded as it is. On
    /// Windows `\` separates too, a verbatim `\\?\C:\x` is `C:/x` and
    /// `\\?\UNC\server\share\x` is `//server/share/x`, and a drive-relative
    /// path is made absolute first, since the host alone knows the drive's
    /// current directory.
    ///
    /// # Errors
    /// The fold's refusal: on a host other than Windows, a relative path whose
    /// first name starts as a drive does (a file named `C:x`).
    pub fn of_host(path: &std::path::Path) -> Result<Self, PathError> {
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
            Self::parse(&windows_text(&path.to_string_lossy()))
        }
        #[cfg(not(windows))]
        Self::parse(&path.to_string_lossy())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn into_string(self) -> String {
        self.0
    }

    /// The text, for a path written after a prefix that anchors it, such as a
    /// URI's scheme or a package's coordinate: no `./` before its first name,
    /// since the prefix stands where `.` would.
    pub fn suffix(&self) -> &str {
        self.0.strip_prefix("./").unwrap_or(&self.0)
    }

    /// `path` read from this directory, folded. A rooted `path` names itself.
    pub fn join(&self, path: &str) -> Result<Self, PathError> {
        match split_root(path)? {
            // A bare root ends in its `/`, which must not double into `//`.
            (None, _) => Self::parse(&format!(
                "{}/{path}",
                self.0.strip_suffix('/').unwrap_or(&self.0)
            )),
            (Some(_), _) => Self::parse(path),
        }
    }

    /// The relative path that names this one when read from the directory
    /// `base`. `None` where no path does: the two under different roots, or
    /// `base` past a `..` that this path does not climb, which would need the
    /// names of the directories it climbed out of.
    pub fn relative_to(&self, base: &WadoPath) -> Option<WadoPath> {
        let (base_root, base_names) = base.root_and_names();
        let (root, names) = self.root_and_names();
        if base_root != root {
            return None;
        }
        let common = base_names
            .iter()
            .zip(&names)
            .take_while(|(a, b)| a == b)
            .count();
        if base_names[common..].contains(&"..") {
            return None;
        }
        let mut out: Vec<&str> = vec![".."; base_names.len() - common];
        out.extend(&names[common..]);
        Some(Self(relative_text(&out)))
    }

    /// This path read from the directory `base`, where it is `base` or lies
    /// below it.
    pub fn subpath_of(&self, base: &WadoPath) -> Option<Subpath> {
        Subpath::try_from(self.relative_to(base)?).ok()
    }

    /// Whether `path` is this directory or lies below it.
    pub fn contains(&self, path: &WadoPath) -> bool {
        path.subpath_of(self).is_some()
    }

    /// The root without its closing `/`, or `None` for a relative path; and
    /// the names after it, a leading `..` included.
    fn root_and_names(&self) -> (Option<&str>, Vec<&str>) {
        let (root, rest) = split_root(&self.0).expect("a folded path splits");
        let names = rest.split('/').filter(|name| !matches!(*name, "" | "."));
        (root, names.collect())
    }
}

impl fmt::Display for WadoPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Why a path is no [`Subpath`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubpathError {
    /// The text names no path.
    Path(PathError),
    /// `/a` or `C:/a`: it names its own root rather than a place below a base.
    Rooted,
    /// `../a`: it climbs out of its base.
    Outside,
}

impl fmt::Display for SubpathError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SubpathError::Path(reason) => reason.fmt(f),
            SubpathError::Rooted => write!(f, "a path below a base must not be rooted"),
            SubpathError::Outside => write!(f, "a path below a base must not climb out of it"),
        }
    }
}

impl std::error::Error for SubpathError {}

impl From<PathError> for SubpathError {
    fn from(reason: PathError) -> Self {
        SubpathError::Path(reason)
    }
}

/// A folded path that is its base or lies below it: neither rooted nor
/// starting with `..`. It is what a path pattern is matched against, and what
/// `core:fs`'s `Path` is under its preopen.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Subpath(WadoPath);

impl Subpath {
    /// `text` folded, refused where the fold leaves it rooted or climbing.
    pub fn parse(text: &str) -> Result<Self, SubpathError> {
        Self::try_from(WadoPath::parse(text)?)
    }

    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }

    /// The names below the base, in order; none for the base itself.
    pub fn names(&self) -> Vec<&str> {
        self.0.root_and_names().1
    }
}

impl TryFrom<WadoPath> for Subpath {
    type Error = SubpathError;

    fn try_from(path: WadoPath) -> Result<Self, SubpathError> {
        match path.root_and_names() {
            (Some(_), _) => Err(SubpathError::Rooted),
            (None, names) if names.first() == Some(&"..") => Err(SubpathError::Outside),
            (None, _) => Ok(Self(path)),
        }
    }
}

impl fmt::Display for Subpath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// The relative path made of `names`: `.` for none, `./` before a leading name.
fn relative_text(names: &[&str]) -> String {
    match names.first() {
        None => ".".to_string(),
        Some(&"..") => names.join("/"),
        Some(_) => format!("./{}", names.join("/")),
    }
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

/// Whether `path` starts as a root does: `/`, or a drive's letter and `:`.
pub fn is_rooted(path: &str) -> bool {
    path.starts_with('/') || reads_as_drive(path)
}

/// `path`'s root without its closing `/` (empty for `/`, `C:`, or
/// `//server/share`), or `None` for a relative path; and what follows it.
pub fn split_root(path: &str) -> Result<(Option<&str>, &str), PathError> {
    if let Some(after) = path.strip_prefix("//")
        && !after.starts_with('/')
    {
        let mut parts = after.splitn(3, '/');
        let server = parts.next().unwrap_or_default();
        let share = parts.next().unwrap_or_default();
        if server.is_empty() || share.is_empty() {
            return Err(PathError::IncompleteShare);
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
            Some(_) | None => Err(PathError::DriveRelative),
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

    fn fold(text: &str) -> Result<String, PathError> {
        WadoPath::parse(text).map(WadoPath::into_string)
    }

    fn path(text: &str) -> WadoPath {
        WadoPath::parse(text).expect("a test path folds")
    }

    #[derive(serde::Deserialize)]
    struct Cases {
        folds: Vec<Case>,
    }

    #[derive(serde::Deserialize)]
    struct Case {
        path: String,
        fs: Option<String>,
        toolchain: Option<String>,
    }

    /// A `WadoPath` folds as the toolchain column says, and a `Subpath` as
    /// `core:fs`'s `Path` does.
    #[test]
    fn the_shared_cases_fold_as_written() {
        let cases: Cases =
            serde_json::from_str(include_str!("../../wado-compiler/lib/core/fs/paths.json"))
                .expect("the shared cases must parse");
        for case in cases.folds {
            assert_eq!(fold(&case.path).ok(), case.toolchain, "{:?}", case.path);
            let subpath = Subpath::parse(&case.path).ok();
            assert_eq!(
                subpath.as_ref().map(Subpath::as_str),
                case.fs.as_deref(),
                "{:?}",
                case.path
            );
        }
    }

    #[test]
    fn a_subpath_says_why_it_is_refused() {
        assert_eq!(Subpath::parse("/a"), Err(SubpathError::Rooted));
        assert_eq!(Subpath::parse("C:/a"), Err(SubpathError::Rooted));
        assert_eq!(Subpath::parse("a/../.."), Err(SubpathError::Outside));
        assert_eq!(
            Subpath::parse("C:a"),
            Err(SubpathError::Path(PathError::DriveRelative))
        );
    }

    #[test]
    fn a_path_joins_onto_its_base_unless_rooted() {
        for (base, joined_path, joined) in [
            ("pkgs/a", "../b", Some("./pkgs/b")),
            (".", "./a", Some("./a")),
            ("", "./a", Some("./a")),
            ("", "..", Some("..")),
            ("a", "../../b", Some("../b")),
            ("/repo/app", "../b", Some("/repo/b")),
            ("/repo", "/other/x", Some("/other/x")),
            ("C:/repo", "D:/x/../y", Some("D:/y")),
            ("//srv/share/a", "../../x", Some("//srv/share/x")),
            ("/", "a", Some("/a")),
            ("/", "../a", Some("/a")),
            ("C:/", "a", Some("C:/a")),
            ("x", r"..\b", Some(r"./x/..\b")),
            ("x", "C:a", None),
            ("..", "C:a", None),
        ] {
            assert_eq!(
                path(base)
                    .join(joined_path)
                    .ok()
                    .map(WadoPath::into_string)
                    .as_deref(),
                joined,
                "{base:?} + {joined_path:?}"
            );
        }
    }

    #[test]
    fn a_windows_path_reads_with_slashes_and_no_verbatim_prefix() {
        for (text, folded) in [
            (r"C:\a\b", "C:/a/b"),
            (r"\\?\D:\a\gen.wado", "D:/a/gen.wado"),
            (r"\\?\c:\p", "C:/p"),
            (r"\\?\UNC\srv\share\x", "//srv/share/x"),
            (r"\\srv\share\x", "//srv/share/x"),
            (r"a\..\b", "./b"),
        ] {
            assert_eq!(fold(&windows_text(text)).as_deref(), Ok(folded), "{text:?}");
        }
    }

    #[test]
    fn a_host_path_folds_by_its_text() {
        let host = std::path::Path::new("/a/./b/../c");
        assert_eq!(WadoPath::of_host(host), Ok(path("/a/c")));
    }

    #[test]
    fn a_rooted_path_starts_as_a_root_does() {
        for text in ["/", "/a", "//srv/share", "C:/a", "C:a", "c:"] {
            assert!(is_rooted(text), "{text:?}");
        }
        for text in ["a", "./a", "../a", r"\a", "ab:c", "a/C:b", ""] {
            assert!(!is_rooted(text), "{text:?}");
        }
    }

    #[test]
    fn a_relative_path_rejoins_with_its_base() {
        for (base, target, expected) in [
            ("/p/src", "/p/src/gen/x.wado", Some("./gen/x.wado")),
            ("/p/src", "/p/shared/h.wado", Some("../shared/h.wado")),
            ("/p/a/b", "/p/x.wado", Some("../../x.wado")),
            ("/p/src", "/p/src", Some(".")),
            (".", "./x.wado", Some("./x.wado")),
            (".", "../../x.wado", Some("../../x.wado")),
            ("src", "shared/h.wado", Some("../shared/h.wado")),
            ("../a", "../a/x.wado", Some("./x.wado")),
            ("../a", "../b.wado", Some("../b.wado")),
            ("..", "../../b.wado", Some("../b.wado")),
            ("C:/p", "C:/p/x", Some("./x")),
            ("//srv/share/p", "//srv/share/x", Some("../x")),
            ("../lib", "src/x.wado", None),
            ("/p/src", "rel/x.wado", None),
            ("C:/p", "D:/p", None),
            ("C:/p", "/p", None),
            ("//srv/share", "//srv/other", None),
        ] {
            let (base, target) = (path(base), path(target));
            let relative = target.relative_to(&base);
            assert_eq!(
                relative.as_ref().map(WadoPath::as_str),
                expected,
                "{target} from {base}"
            );
            if let Some(relative) = relative {
                assert_eq!(
                    base.join(relative.as_str()),
                    Ok(target.clone()),
                    "{target} from {base}"
                );
            }
        }
    }

    #[test]
    fn a_directory_contains_itself_and_what_lies_below_it() {
        for (dir, below, expected) in [
            ("./a", "./a", true),
            ("./a", "./a/b.wado", true),
            (".", "./a/b.wado", true),
            ("/p", "/p/a", true),
            ("./a", "./ab/c", false),
            ("./a", "./b", false),
            (".", "../a", false),
            ("/p", "./p/a", false),
        ] {
            assert_eq!(
                path(dir).contains(&path(below)),
                expected,
                "{below:?} in {dir:?}"
            );
        }
    }

    #[test]
    fn a_suffix_has_no_leading_dot() {
        for (text, expected) in [
            ("src/./x.wado", "src/x.wado"),
            ("./x.wado", "x.wado"),
            ("../x.wado", "../x.wado"),
            (".", "."),
        ] {
            assert_eq!(path(text).suffix(), expected, "{text:?}");
        }
    }
}
