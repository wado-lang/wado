//! What one compile read, so that a later run can tell whether it would read
//! the same.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::{fs, io};

use indexmap::map::Entry;
use wado_compiler::hashmap::{IndexMap, IndexSet};
use wado_lsp::host::discovery::absolute;
use wado_lsp::host::is_absent;

use crate::fingerprint::{Input, InputKey};
use crate::sync::lock;

/// The reads of one compile, each file as it was first read. A file read twice
/// to different bytes leaves the log untracked: the compile saw two trees.
#[derive(Debug, Default)]
pub struct ReadLog {
    inputs: Mutex<IndexMap<InputKey, Input>>,
    /// The inputs read some other way than as a module of the program, such as
    /// for an `#include_str` or by a generator.
    beyond_modules: Mutex<IndexSet<InputKey>>,
    untracked: AtomicBool,
}

impl ReadLog {
    pub fn record(&self, input: Input) {
        lock(&self.beyond_modules).insert(input.key());
        self.record_module(input);
    }

    /// Record a read of a module of the program, which only what loads that
    /// module depends on.
    pub fn record_module(&self, input: Input) {
        let mut inputs = lock(&self.inputs);
        match inputs.entry(input.key()) {
            Entry::Occupied(first) if *first.get() != input => self.untrack(),
            Entry::Occupied(_) => {}
            Entry::Vacant(slot) => {
                slot.insert(input);
            }
        }
    }

    /// Whether every read of `key` was as a module of the program.
    #[must_use]
    pub fn is_only_module(&self, key: &InputKey) -> bool {
        !lock(&self.beyond_modules).contains(key)
    }

    /// Record that `path` holds `bytes`, written by the compile itself, in
    /// place of what it held when first read.
    pub fn wrote(&self, path: &Path, bytes: &[u8]) {
        let input = file_input(path, Some(bytes));
        lock(&self.beyond_modules).insert(input.key());
        lock(&self.inputs).insert(input.key(), input);
    }

    /// Record a read no input describes, so the log cannot vouch for the
    /// outcome.
    pub fn untrack(&self) {
        self.untracked.store(true, Ordering::Relaxed);
    }

    /// What was read, or `None` where something read is untracked.
    #[must_use]
    pub fn reads(&self) -> Option<Vec<Input>> {
        if self.untracked.load(Ordering::Relaxed) {
            return None;
        }
        Some(lock(&self.inputs).values().cloned().collect())
    }

    /// The text of the file at `path`, recorded as [`Self::read_bytes`] does.
    ///
    /// # Errors
    ///
    /// The file cannot be read, or is not UTF-8.
    pub fn read(&self, path: &Path) -> io::Result<String> {
        String::from_utf8(self.read_bytes(path)?)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    }

    /// The bytes of the file at `path`, recording what the read returned, or
    /// that it found none.
    ///
    /// # Errors
    ///
    /// The file cannot be read.
    pub fn read_bytes(&self, path: &Path) -> io::Result<Vec<u8>> {
        let path = &absolute(path);
        let read = fs::read(path);
        match &read {
            Ok(bytes) => self.record(file_input(path, Some(bytes))),
            Err(e) if is_absent(e) => self.record(file_input(path, None)),
            Err(_) => self.untrack(),
        }
        read
    }
}

/// `path` holding `bytes`, or no file, keyed as every read of it is.
#[must_use]
pub fn file_input(path: &Path, bytes: Option<&[u8]>) -> Input {
    Input::of(read_key(path), bytes)
}

/// `path` as a later check reads it again, folded as every read is.
#[must_use]
pub fn read_key(path: &Path) -> PathBuf {
    absolute(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, contents: &str) {
        fs::write(path, contents).expect("write");
    }

    #[test]
    fn a_file_read_twice_to_different_bytes_leaves_the_log_untracked() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("wado.toml");
        write(&file, "v1");
        let log = ReadLog::default();
        log.read(&file).unwrap();
        log.read(&file).unwrap();
        assert!(log.reads().is_some());
        write(&file, "v2");
        log.read(&file).unwrap();
        assert!(log.reads().is_none());
    }

    #[test]
    fn a_write_of_the_compile_s_own_replaces_what_it_first_read() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("wado.lock");
        let log = ReadLog::default();
        assert!(log.read(&file).is_err());
        write(&file, "pinned");
        log.wrote(&file, b"pinned");
        log.read(&file).unwrap();
        let reads = log.reads().expect("tracked");
        assert!(reads.iter().all(Input::unchanged));
        assert_eq!(reads, [Input::of(file, Some(b"pinned"))]);
    }

    #[test]
    fn bytes_that_are_not_text_are_recorded_as_they_are() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("wado.toml");
        fs::write(&file, [0xff]).unwrap();
        let log = ReadLog::default();
        assert_eq!(
            log.read(&file).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(
            log.reads().expect("tracked"),
            [Input::of(file, Some(&[0xff]))]
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_read_through_a_symlink_and_dot_dot_reads_what_its_spelling_names() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("real/sub");
        fs::create_dir_all(&sub).unwrap();
        symlink(&sub, dir.path().join("link")).unwrap();
        write(&dir.path().join("wado.toml"), "read");
        let log = ReadLog::default();
        assert_eq!(
            log.read(&dir.path().join("link/../wado.toml")).unwrap(),
            "read"
        );
        assert!(log.reads().expect("tracked").iter().all(Input::unchanged));
    }

    #[test]
    fn a_directory_is_recorded_as_no_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wado.toml");
        fs::create_dir(&path).unwrap();
        let log = ReadLog::default();
        assert!(log.read(&path).is_err());
        let reads = log.reads().expect("tracked");
        assert!(reads.iter().all(Input::unchanged));
        assert_eq!(reads, [Input::of(path, None)]);
    }
}
