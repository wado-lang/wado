//! A directory of cases an oracle writes, which holds what its last run wrote
//! and the modules written by hand. Every `.onnx` and `.txt` in it is the
//! oracle's.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// How a generated module starts.
const MARK: &str = "#![generated(";

pub struct Generated {
    dir: PathBuf,
    written: BTreeSet<PathBuf>,
}

impl Generated {
    /// # Panics
    ///
    /// Where `dir` cannot be created.
    #[must_use]
    pub fn new(dir: PathBuf) -> Generated {
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display()));
        Generated {
            dir,
            written: BTreeSet::new(),
        }
    }

    /// Writes `contents` to `file` in the directory.
    ///
    /// # Panics
    ///
    /// Where this run wrote `file` before, since two cases of one name would
    /// leave the first untested, and where it cannot be written.
    pub fn write(&mut self, file: &str, contents: impl AsRef<[u8]>) {
        let path = self.dir.join(file);
        assert!(
            !self.written.contains(&path),
            "{}: two cases or families have this name",
            path.display()
        );
        std::fs::write(&path, contents).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        self.written.insert(path);
    }

    /// Removes what an earlier run wrote and this one did not.
    ///
    /// # Panics
    ///
    /// Where the directory cannot be read or a file in it removed.
    pub fn finish(self) {
        let entries =
            std::fs::read_dir(&self.dir).unwrap_or_else(|e| panic!("{}: {e}", self.dir.display()));
        for entry in entries {
            let path = entry.expect("a readable entry").path();
            if !self.written.contains(&path) && is_generated(&path) {
                std::fs::remove_file(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
            }
        }
    }
}

/// Whether an oracle wrote the file at `path`: a model, its expectations, or a
/// module marked as generated.
fn is_generated(path: &Path) -> bool {
    match path.extension().and_then(|e| e.to_str()) {
        Some("onnx" | "txt") => true,
        Some("wado") => std::fs::read_to_string(path)
            .unwrap_or_else(|e| panic!("{}: {e}", path.display()))
            .starts_with(MARK),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn empty_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("loam-oracle-{}-{name}", std::process::id()));
        std::fs::create_dir(&dir).expect("a new directory");
        dir
    }

    #[test]
    fn a_run_leaves_what_it_wrote_and_what_is_written_by_hand() {
        let dir = empty_dir("finish");
        for (file, text) in [
            ("Gone.onnx", ""),
            ("Gone.txt", ""),
            ("gone_pjrt_test.wado", "#![generated(by = \"x\")]\n"),
            ("hand_test.wado", "//! By hand.\n"),
        ] {
            std::fs::write(dir.join(file), text).expect("a writable file");
        }
        let mut cases = Generated::new(dir.clone());
        cases.write("Kept.onnx", "");
        cases.finish();
        let mut left: Vec<_> = std::fs::read_dir(&dir)
            .expect("the directory")
            .map(|entry| entry.expect("an entry").file_name())
            .collect();
        left.sort();
        std::fs::remove_dir_all(&dir).expect("the directory is this test's");
        assert_eq!(left, ["Kept.onnx", "hand_test.wado"]);
    }

    #[test]
    #[should_panic(expected = "two cases or families have this name")]
    fn a_run_writes_a_file_once() {
        let dir = empty_dir("once");
        let mut cases = Generated::new(dir.clone());
        cases.write("Pad.onnx", "");
        std::fs::remove_dir_all(&dir).expect("the directory is this test's");
        cases.write("Pad.onnx", "");
    }
}
