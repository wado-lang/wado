//! What a compile calls its entry module. The compiler resolves the entry's
//! imports by this name and prints it in diagnostics, so it takes a folded
//! [`WadoPath`] rather than text: a host's own spelling, `D:\a\main.wado`, has
//! no directory that a `/`-separated path is read from.

use std::path::Path;

use wado_path_pattern::WadoPath;
use wado_path_pattern::wado_path::PathError;

/// The name of an entry module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EntryName {
    /// The file it is read from.
    File(WadoPath),
    /// What identifies a document that is no file: `untitled:1`, `core:cli`.
    Opaque(String),
    /// None: a source handed over with nothing to call it.
    Unnamed,
}

impl EntryName {
    /// The entry read from `path`, a path the operating system gave.
    ///
    /// # Errors
    /// [`WadoPath::of_host`]'s refusal.
    pub fn of_host(path: &Path) -> Result<Self, PathError> {
        WadoPath::of_host(path).map(Self::File)
    }

    /// The name as diagnostics and the loader's identities spell it, a file's
    /// without its leading `./`. `None` for an unnamed entry.
    #[must_use]
    pub fn text(&self) -> Option<&str> {
        match self {
            Self::File(path) => Some(path.suffix()),
            Self::Opaque(name) => Some(name),
            Self::Unnamed => None,
        }
    }
}

impl From<WadoPath> for EntryName {
    fn from(path: WadoPath) -> Self {
        Self::File(path)
    }
}

/// A name written in the toolchain's own source is a Wado path. Text from
/// anywhere else is not `'static`, so it takes [`EntryName::of_host`] or a
/// [`WadoPath`].
impl From<Option<&'static str>> for EntryName {
    fn from(name: Option<&'static str>) -> Self {
        name.map_or(Self::Unnamed, |name| {
            Self::File(WadoPath::parse(name).expect("a literal entry name folds"))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_is_named_without_its_leading_dot() {
        for (path, name) in [
            ("src/main.wado", "src/main.wado"),
            ("./src/main.wado", "src/main.wado"),
            ("../a/./main.wado", "../a/main.wado"),
            ("/p/src/main.wado", "/p/src/main.wado"),
        ] {
            let entry = EntryName::of_host(Path::new(path)).unwrap();
            assert_eq!(entry.text(), Some(name));
        }
        assert_eq!(EntryName::from(None).text(), None);
    }
}
