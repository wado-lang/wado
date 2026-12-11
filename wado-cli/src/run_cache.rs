//! Per-run shared state: what one CLI invocation resolves once and then holds
//! fixed for its whole duration.
//!
//! A `wado test` run compiles thousands of files over minutes, and each fixture
//! used to re-resolve its generator from disk — so an edit mid-run split the
//! run between two generators, and the summary described a tree that never
//! existed. [`GeneratorCache`] pins the resolution; [`SourceWatch`] records
//! what the run read, so the run can say afterwards whether the tree moved.
//!
//! Attached by the run (`with_shared_run_cache`); without one a host or
//! provider keeps per-call semantics, which is what a single-file `wado
//! compile` wants.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::{fs, io};

use indexmap::map::Entry;
use sha2::{Digest, Sha256};
use wado_compiler::hashmap::IndexMap;
use wado_lsp::host::discovery::{LockRun, PackageFiles, RootLock, absolute, subdirs_of};
use wado_lsp::host::{is_absent, read_prefix};

use crate::fingerprint::{Input, InputKey};
use crate::manifest::hold_against_update;
use wado_host::kiln::component_cache::ComponentCache;
use wado_host::kiln::driver::ResolvedGenerator;
use wado_host::sync::lock;
use wado_manifest::LOCK_FILENAME;

/// Everything one CLI run shares across the files it processes.
pub struct RunCache {
    components: Arc<ComponentCache>,
    generators: Arc<GeneratorCache>,
    inputs: Arc<SourceWatch>,
    locks: LockRun,
    /// The hold against an update of each lock the run read, by its directory.
    lock_holds: Arc<Mutex<BTreeMap<PathBuf, Option<fs::File>>>>,
    /// What one compile read, in a view [`Self::scoped`] made for it.
    reads: Option<ReadLog>,
    /// The package every build of this run belongs to, where that is not each
    /// build's own: the one declaring the dependency `wado tool` builds. Its
    /// lock pins the run, and its `build/` holds what the run derives.
    home: Option<PathBuf>,
}

impl Default for RunCache {
    fn default() -> Self {
        let cache = Self {
            components: Arc::default(),
            generators: Arc::default(),
            inputs: Arc::default(),
            locks: LockRun::default(),
            lock_holds: Arc::default(),
            reads: None,
            home: None,
        };
        cache.inputs.observe_dev_stdlib();
        cache
    }
}

impl std::fmt::Debug for RunCache {
    /// Hash-keyed caches; dumping their contents helps no reader.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RunCache")
    }
}

impl RunCache {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// A run whose builds belong to the package at `home`, where one is given,
    /// and each to its own package otherwise.
    #[must_use]
    pub fn homed_at(home: Option<PathBuf>) -> Self {
        Self {
            home,
            ..Self::default()
        }
    }

    /// The package every build of this run belongs to, where not its own.
    #[must_use]
    pub fn home(&self) -> Option<&Path> {
        self.home.as_deref()
    }

    /// The package a build of the package at `manifest_dir` belongs to.
    #[must_use]
    pub fn home_of<'a>(&'a self, manifest_dir: &'a Path) -> &'a Path {
        self.home().unwrap_or(manifest_dir)
    }

    /// Where `path` is a `wado.lock`, hold it against a `wado update` of
    /// another process until the run ends, from the run's first read of it: a
    /// run writes back what it read, and an update's lock lacks what only its
    /// builds record again until they have.
    pub(crate) fn hold_read_lock(&self, path: &Path) -> io::Result<()> {
        if path.file_name() != Some(OsStr::new(LOCK_FILENAME)) {
            return Ok(());
        }
        let Some(dir) = path.parent().filter(|dir| dir.is_dir()) else {
            return Ok(());
        };
        let mut held = lock(&self.lock_holds);
        if !held.contains_key(dir) {
            let hold = hold_against_update(dir).map_err(io::Error::other)?;
            held.insert(dir.to_path_buf(), hold);
        }
        Ok(())
    }

    #[must_use]
    pub fn components(&self) -> &ComponentCache {
        &self.components
    }

    #[must_use]
    pub fn generators(&self) -> &GeneratorCache {
        &self.generators
    }

    #[must_use]
    pub fn inputs(&self) -> &SourceWatch {
        &self.inputs
    }

    /// A view sharing everything this run holds, which also records what is
    /// read through it, so one compile can learn what it depended on.
    #[must_use]
    pub fn scoped(&self) -> Arc<Self> {
        Arc::new(Self {
            components: Arc::clone(&self.components),
            generators: Arc::clone(&self.generators),
            inputs: Arc::clone(&self.inputs),
            locks: self.locks.clone(),
            lock_holds: Arc::clone(&self.lock_holds),
            reads: Some(ReadLog::default()),
            home: self.home.clone(),
        })
    }

    /// The lock pinning the package at `manifest_dir`, for a build of this
    /// run: [`RootLock::of_in_run`] of its [`Self::home_of`].
    #[must_use]
    pub fn root_lock(&self, manifest_dir: &Path) -> RootLock {
        RootLock::of_in_run(self.home_of(manifest_dir), self, &self.locks)
    }

    /// The lock pinning the package that holds `dir`, for a build of this run:
    /// [`RootLock::enclosing_in_run`], or the lock of the run's home.
    #[must_use]
    pub fn enclosing_lock(&self, dir: &Path) -> RootLock {
        match self.home() {
            Some(root) => RootLock::of_in_run(root, self, &self.locks),
            None => RootLock::enclosing_in_run(dir, self, &self.locks),
        }
    }

    /// Record that `path` held `bytes`, or began with them where they are its
    /// first `prefix` and nothing past them was read.
    pub fn observe(&self, path: &Path, prefix: Option<u64>, bytes: &[u8]) {
        let hash = self.inputs.observe(path, prefix, bytes);
        self.record(path, prefix, Some(hash));
    }

    /// Record that `path` was looked up and was not there: the outcome changes
    /// once it appears.
    pub fn observe_absent(&self, path: &Path) {
        self.record(path, None, None);
    }

    /// Record that what was read depends on `path`, which the run's watch
    /// already holds whole, as it does every stdlib file.
    pub fn depend_on_watched(&self, path: &Path) {
        if self.reads.is_none() {
            return;
        }
        let hash = self
            .inputs
            .hash_of(path)
            .unwrap_or_else(|| panic!("the run read {} whole", path.display()));
        self.record(path, None, Some(hash));
    }

    /// Record that the environment variable `name` held `value`.
    pub fn observe_env(&self, name: &str, value: Option<&str>) {
        self.record_input(Input::Env {
            env: name.to_owned(),
            value: value.map(str::to_owned),
        });
    }

    /// Record a read no input describes, such as a source that failed to load,
    /// so the scope's reads cannot vouch for its outcome.
    pub fn observe_untracked(&self) {
        if let Some(log) = &self.reads {
            log.untrack();
        }
    }

    /// Record that `path` holds `bytes`, which this run wrote there.
    pub fn observe_written(&self, path: &Path, bytes: &[u8]) {
        if let Some(log) = &self.reads {
            log.wrote(path, bytes);
        }
    }

    fn record(&self, path: &Path, prefix: Option<u64>, hash: Option<[u8; 32]>) {
        if self.reads.is_some() {
            self.record_input(Input::hashed(read_key(path), prefix, hash));
        }
    }

    fn record_input(&self, input: Input) {
        if let Some(log) = &self.reads {
            log.record(input);
        }
    }

    /// What was read through this view, or `None` where something it read is
    /// untracked, or the view is not [`Self::scoped`].
    #[must_use]
    pub(crate) fn reads(&self) -> Option<Vec<Input>> {
        self.reads.as_ref()?.reads()
    }

    /// Record `reads`, which another view made, as read through this one.
    pub(crate) fn replay(&self, reads: Option<&[Input]>) {
        if self.reads.is_none() {
            return;
        }
        let Some(reads) = reads else {
            self.observe_untracked();
            return;
        };
        for input in reads {
            self.record_input(input.clone());
        }
    }
}

/// A scoped view records the bytes each read returns. The run's watch leaves
/// package files out: it names moved sources, and a run writes the `wado.lock`
/// it reads.
impl PackageFiles for RunCache {
    fn read(&self, path: &Path) -> io::Result<String> {
        let path = &absolute(path);
        self.hold_read_lock(path)?;
        match &self.reads {
            Some(log) => log.read(path),
            None => fs::read_to_string(path),
        }
    }

    fn subdirs(&self, dir: &Path) -> io::Result<Vec<OsString>> {
        let dir = &absolute(dir);
        let listed = subdirs_of(dir);
        match &listed {
            Ok(names) => self.record_input(Input::subdirs(read_key(dir), Some(names))),
            Err(e) if is_absent(e) => self.record_input(Input::subdirs(read_key(dir), None)),
            Err(_) => self.observe_untracked(),
        }
        listed
    }
}

/// The reads of one compile, each file as it was first read. A file read twice
/// to different bytes leaves the log untracked: the compile saw two trees.
#[derive(Default)]
pub(crate) struct ReadLog {
    inputs: Mutex<IndexMap<InputKey, Input>>,
    untracked: AtomicBool,
}

impl ReadLog {
    fn record(&self, input: Input) {
        let mut inputs = lock(&self.inputs);
        match inputs.entry(input.key()) {
            Entry::Occupied(first) if *first.get() != input => self.untrack(),
            Entry::Occupied(_) => {}
            Entry::Vacant(slot) => {
                slot.insert(input);
            }
        }
    }

    /// Record that `path` holds `bytes`, written by the compile itself, in
    /// place of what it held when first read.
    fn wrote(&self, path: &Path, bytes: &[u8]) {
        let input = file_input(path, Some(bytes));
        lock(&self.inputs).insert(input.key(), input);
    }

    fn untrack(&self) {
        self.untracked.store(true, Ordering::Relaxed);
    }

    /// What was read, or `None` where something read is untracked.
    pub(crate) fn reads(&self) -> Option<Vec<Input>> {
        if self.untracked.load(Ordering::Relaxed) {
            return None;
        }
        Some(lock(&self.inputs).values().cloned().collect())
    }

    /// The text of the file at `path`, recorded as [`Self::read_bytes`] does.
    pub(crate) fn read(&self, path: &Path) -> io::Result<String> {
        String::from_utf8(self.read_bytes(path)?)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    }

    /// The bytes of the file at `path`, recording what the read returned, or
    /// that it found none.
    pub(crate) fn read_bytes(&self, path: &Path) -> io::Result<Vec<u8>> {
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
fn file_input(path: &Path, bytes: Option<&[u8]>) -> Input {
    Input::of(read_key(path), bytes)
}

/// `path` as a later check reads it again, folded as every read is.
fn read_key(path: &Path) -> PathBuf {
    absolute(path)
}

/// Generators resolved by this run, keyed by manifest root + module. The first
/// resolution wins for the rest of it, so an edit in flight cannot take effect
/// halfway through; [`SourceWatch`] is what reports that the edit happened.
///
/// Each keeps what resolving it read, which a later compile reusing it has
/// depended on as much as the first did.
#[derive(Default)]
pub struct GeneratorCache {
    resolved: Mutex<IndexMap<String, (ResolvedGenerator, Option<Vec<Input>>)>>,
}

impl GeneratorCache {
    /// The generator pinned under `key`, its reads replayed into `run`.
    #[must_use]
    pub fn get(&self, key: &str, run: &RunCache) -> Option<ResolvedGenerator> {
        let (resolved, reads) = lock(&self.resolved).get(key).cloned()?;
        run.replay(reads.as_deref());
        Some(resolved)
    }

    /// Store `resolved`, which reading through `resolution` produced, unless
    /// the run already pinned one, and return what is pinned — so racing
    /// resolutions all observe the same answer. Its reads replay into `run`.
    pub fn pin(
        &self,
        key: String,
        resolved: ResolvedGenerator,
        resolution: &RunCache,
        run: &RunCache,
    ) -> ResolvedGenerator {
        let (resolved, reads) = lock(&self.resolved)
            .entry(key)
            .or_insert_with(|| (resolved, resolution.reads()))
            .clone();
        run.replay(reads.as_deref());
        resolved
    }
}

/// What each watched file looked like when the run first read it.
#[derive(Clone, Debug)]
struct Stamp {
    len: u64,
    hash: [u8; 32],
    /// A later read returned different bytes. Sticky: an edit reverted before
    /// the run ends still means two fixtures compiled two different files,
    /// which the end-of-run comparison cannot see.
    diverged: bool,
}

/// The source files a run read, with what they contained at first read.
/// [`Self::changed`] answers "did anything move under us" by content, not
/// timestamp: a save rewriting identical bytes, and the run rewriting its own
/// deterministic output, are not changes.
#[derive(Default)]
pub struct SourceWatch {
    /// By path and the prefix read of it, `None` being the whole file: a file
    /// read both ways is two reads, neither of which says what the other saw.
    seen: Mutex<IndexMap<(PathBuf, Option<u64>), Stamp>>,
    /// Kiln output directories, whose files this run produces rather than
    /// reads. Applied at [`Self::changed`], not at [`Self::observe`]: the file
    /// declaring a directory may compile after one that read its output.
    generated_dirs: Mutex<Vec<PathBuf>>,
}

impl SourceWatch {
    /// Record `bytes` as what `path` held when the run first read it, its
    /// first `prefix` bytes where that is given; a later read is compared
    /// against that, never replaces it. Returns their hash.
    pub fn observe(&self, path: &Path, prefix: Option<u64>, bytes: &[u8]) -> [u8; 32] {
        // Hash outside the lock — every compile worker reads at once — then
        // insert-or-compare under one hold, so two workers reaching the same
        // path cannot each decide they are the first and drop the loser's hash.
        let hash: [u8; 32] = Sha256::digest(bytes).into();
        let key = (read_key(path), prefix);
        let mut seen = lock(&self.seen);
        match seen.get_mut(&key) {
            Some(stamp) => stamp.diverged |= stamp.hash != hash,
            None => {
                seen.insert(
                    key,
                    Stamp {
                        len: bytes.len() as u64,
                        hash,
                        diverged: false,
                    },
                );
            }
        }
        hash
    }

    /// Record the stdlib this process compiles against. A dev build takes it
    /// from disk once and pins it, so an edit afterwards leaves the run
    /// describing a tree that is no longer there — the same report every other
    /// source gets.
    #[cfg(not(feature = "dist"))]
    fn observe_dev_stdlib(&self) {
        use wado_compiler::stdlib::{DEV_STDLIB_ROOT, installed_dev_stdlib};

        // A run may be built before any host is, and there is nothing to
        // observe until the stdlib is installed.
        wado_lsp::host::install_dev_stdlib();
        let root = Path::new(DEV_STDLIB_ROOT);
        for (file, source) in installed_dev_stdlib() {
            self.observe(&root.join(file), None, source.as_bytes());
        }
    }

    /// A `dist` build embeds the stdlib, so no file backs it.
    #[cfg(feature = "dist")]
    fn observe_dev_stdlib(&self) {}

    /// The hash of what `path` held when the run first read it whole; `None`
    /// where it read only a prefix, or nothing.
    #[must_use]
    pub fn hash_of(&self, path: &Path) -> Option<[u8; 32]> {
        lock(&self.seen)
            .get(&(read_key(path), None))
            .map(|stamp| stamp.hash)
    }

    /// Whether this run has read `path`, so a later edit to it would be
    /// reported.
    #[must_use]
    pub fn is_watching(&self, path: &Path) -> bool {
        let path = read_key(path);
        lock(&self.seen).keys().any(|(seen, _)| *seen == path)
    }

    /// Declare `dir` a Kiln output directory, whose files this run writes.
    pub fn mark_generated_dir(&self, dir: PathBuf) {
        let dir = read_key(&dir);
        let mut dirs = lock(&self.generated_dirs);
        if !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }

    /// Watched files whose content no longer matches the run's first read of
    /// them, at a later read or on disk now, sorted for a stable report. A file
    /// that vanished counts: the run compiled something no longer there.
    #[must_use]
    pub fn changed(&self) -> Vec<PathBuf> {
        let generated = lock(&self.generated_dirs).clone();
        let seen = lock(&self.seen).clone();
        let mut changed: Vec<PathBuf> = seen
            .into_iter()
            .filter(|((path, _), _)| !generated.iter().any(|dir| path.starts_with(dir)))
            .filter(|((path, prefix), stamp)| stamp.diverged || moved(path, *prefix, stamp))
            .map(|((path, _), _)| path)
            .collect();
        changed.sort();
        changed.dedup();
        changed
    }
}

/// Whether `path`, or its first `prefix` bytes, differs from `stamp`. Length
/// is the only cheap filter used: the bytes reach [`SourceWatch`] already
/// read, so a write between that read and a stat would pair the old content
/// with a new timestamp and hide the change for the rest of the run.
/// Everything else re-reads.
fn moved(path: &Path, prefix: Option<u64>, stamp: &Stamp) -> bool {
    match std::fs::metadata(path) {
        Ok(meta) if prefix.is_none() && meta.len() != stamp.len => return true,
        Ok(_) => {}
        Err(_) => return true,
    }
    match read_prefix(path, prefix) {
        Ok(bytes) => <[u8; 32]>::from(Sha256::digest(&bytes)) != stamp.hash,
        Err(_) => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "wado-run-cache-{name}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    fn write(path: &Path, contents: &str) {
        std::fs::write(path, contents).expect("write");
    }

    /// The stdlib is an input like any other: a run that compiled against one
    /// version and finished after another landed describes neither tree.
    #[cfg(not(feature = "dist"))]
    #[test]
    fn a_run_watches_the_stdlib_it_compiles_against() {
        use wado_compiler::stdlib::{DEV_STDLIB_ROOT, dev_stdlib_files};

        let run = RunCache::default();
        let root = Path::new(DEV_STDLIB_ROOT);
        for file in dev_stdlib_files() {
            assert!(run.inputs().is_watching(&root.join(file)), "{file}");
        }
        assert_eq!(run.inputs().changed(), Vec::<PathBuf>::new());
    }

    #[test]
    fn an_unchanged_file_is_not_reported() {
        let dir = tmp_dir("unchanged");
        let file = dir.join("a.wado");
        write(&file, "fn a() {}");
        let watch = SourceWatch::default();
        watch.observe(&file, None, b"fn a() {}");
        assert_eq!(watch.changed(), Vec::<PathBuf>::new());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_file_edited_after_the_first_read_is_reported() {
        let dir = tmp_dir("edited");
        let file = dir.join("a.wado");
        write(&file, "fn a() {}");
        let watch = SourceWatch::default();
        watch.observe(&file, None, b"fn a() {}");
        write(&file, "fn a() { let x = 1; }");
        assert_eq!(watch.changed(), vec![file]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_rewrite_of_identical_bytes_is_not_a_change() {
        // An editor saving an untouched buffer, and the run rewriting its own
        // deterministic output, both land here.
        let dir = tmp_dir("identical");
        let file = dir.join("a.wado");
        write(&file, "fn a() {}");
        let watch = SourceWatch::default();
        watch.observe(&file, None, b"fn a() {}");
        write(&file, "fn a() {}");
        assert_eq!(watch.changed(), Vec::<PathBuf>::new());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_deleted_file_is_reported() {
        let dir = tmp_dir("deleted");
        let file = dir.join("a.wado");
        write(&file, "fn a() {}");
        let watch = SourceWatch::default();
        watch.observe(&file, None, b"fn a() {}");
        std::fs::remove_file(&file).expect("remove");
        assert_eq!(watch.changed(), vec![file]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_regenerated_kiln_output_is_not_a_changed_input() {
        let dir = tmp_dir("generated");
        let out_dir = dir.join("generated");
        std::fs::create_dir_all(&out_dir).expect("out dir");
        let file = out_dir.join("g.wado");
        write(&file, "// v1");
        let watch = SourceWatch::default();
        watch.observe(&file, None, b"// v1");
        // The declaring file compiles later than one that read the output.
        write(&file, "// v2");
        watch.mark_generated_dir(out_dir);
        assert_eq!(watch.changed(), Vec::<PathBuf>::new());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_edit_reverted_before_the_run_ends_is_still_reported() {
        // Two fixtures compiled two different files; that the tree looks
        // untouched afterwards does not put the run back together.
        let dir = tmp_dir("reverted");
        let file = dir.join("a.wado");
        write(&file, "v1");
        let watch = SourceWatch::default();
        watch.observe(&file, None, b"v1");
        watch.observe(&file, None, b"v2");
        write(&file, "v1");
        assert_eq!(watch.changed(), vec![file]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_write_racing_the_read_is_not_hidden_by_a_matching_size() {
        // The bytes reach the watch already read, so the file on disk can
        // already be the next version by the time the stamp is taken. Same
        // length, so only comparing content catches it.
        let dir = tmp_dir("read-race");
        let file = dir.join("a.wado");
        write(&file, "NEW");
        let watch = SourceWatch::default();
        watch.observe(&file, None, b"OLD");
        assert_eq!(watch.changed(), vec![file]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn concurrent_first_reads_of_different_bytes_diverge() {
        // Two compile workers reach the same path at once, on either side of an
        // edit. Whichever stamps it first, the other must be compared against
        // it rather than deciding it is also the first.
        let dir = tmp_dir("concurrent-first");
        let file = dir.join("a.wado");
        write(&file, "v1");
        let watch = SourceWatch::default();
        std::thread::scope(|scope| {
            for version in ["v1", "v2"] {
                scope.spawn(|| watch.observe(&file, None, version.as_bytes()));
            }
        });
        assert_eq!(watch.changed(), vec![file]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A Kiln input cut to its probe's extent depended on that prefix alone.
    #[test]
    fn an_edit_past_a_prefix_read_is_not_a_change() {
        let dir = tmp_dir("prefix-tail");
        let file = dir.join("a.bin");
        write(&file, "headpayload");
        let watch = SourceWatch::default();
        watch.observe(&file, Some(4), b"head");
        assert!(watch.is_watching(&file));
        write(&file, "headPAYLOAD and more");
        assert_eq!(watch.changed(), Vec::<PathBuf>::new());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_edit_within_a_prefix_read_is_reported() {
        let dir = tmp_dir("prefix-head");
        let file = dir.join("a.bin");
        write(&file, "headpayload");
        let watch = SourceWatch::default();
        watch.observe(&file, Some(4), b"head");
        write(&file, "HEADpayload");
        assert_eq!(watch.changed(), vec![file]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// One file read whole and as a prefix is two reads, and the prefix is
    /// no different version of the whole file.
    #[test]
    fn a_whole_read_and_a_prefix_read_of_one_file_do_not_diverge() {
        let dir = tmp_dir("prefix-and-whole");
        let file = dir.join("a.bin");
        write(&file, "headpayload");
        let watch = SourceWatch::default();
        watch.observe(&file, None, b"headpayload");
        watch.observe(&file, Some(4), b"head");
        assert_eq!(watch.changed(), Vec::<PathBuf>::new());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn repeated_reads_of_the_same_bytes_are_not_a_change() {
        let dir = tmp_dir("repeat-read");
        let file = dir.join("a.wado");
        write(&file, "v1");
        let watch = SourceWatch::default();
        watch.observe(&file, None, b"v1");
        watch.observe(&file, None, b"v1");
        assert_eq!(watch.changed(), Vec::<PathBuf>::new());
        let _ = std::fs::remove_dir_all(&dir);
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
        std::fs::write(&file, [0xff]).unwrap();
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
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("real/sub");
        std::fs::create_dir_all(&sub).unwrap();
        std::os::unix::fs::symlink(&sub, dir.path().join("link")).unwrap();
        write(&dir.path().join("wado.toml"), "read");
        let log = ReadLog::default();
        assert_eq!(
            log.read(&dir.path().join("link/../wado.toml")).unwrap(),
            "read"
        );
        assert!(log.reads().expect("tracked").iter().all(Input::unchanged));
    }

    // The watch keys a file by its folded path, so two spellings of one file
    // are one entry, and the check reads where the spelling names.
    #[cfg(unix)]
    #[test]
    fn the_watch_holds_a_file_by_its_folded_path() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("real/sub")).unwrap();
        std::os::unix::fs::symlink(dir.path().join("real/sub"), dir.path().join("link")).unwrap();
        write(&dir.path().join("f.wado"), "spelled");
        write(&dir.path().join("real/f.wado"), "real");
        let watch = SourceWatch::default();
        watch.observe(&dir.path().join("link/../f.wado"), None, b"spelled");
        watch.observe(&dir.path().join("f.wado"), None, b"spelled");
        assert!(watch.is_watching(&dir.path().join("./f.wado")));
        assert_eq!(watch.changed(), Vec::<PathBuf>::new());
    }

    #[test]
    fn a_directory_is_recorded_as_no_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wado.toml");
        std::fs::create_dir(&path).unwrap();
        let log = ReadLog::default();
        assert!(log.read(&path).is_err());
        let reads = log.reads().expect("tracked");
        assert!(reads.iter().all(Input::unchanged));
        assert_eq!(reads, [Input::of(path, None)]);
    }
}
