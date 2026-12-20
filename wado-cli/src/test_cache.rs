//! The `wado test` result cache: a file whose tests all passed, or that runs
//! none, is neither compiled nor run again while nothing it read has changed,
//! an [`InputCache`] entry.
//!
//! It is stored only for a component whose outcome those files decide: one
//! whose tests import an effect beyond [`OUTCOME_NEUTRAL_IMPORTS`] receives
//! what no compile recorded, and runs every time.

use std::fmt;
use std::path::Path;

use crate::compile::CompileFlags;
use crate::fingerprint::Input;
use crate::input_cache::InputCache;
use crate::knobs::RuntimeKnobs;

/// The interfaces that hand a cached run nothing its key does not decide:
/// output, its types, exit, insecure randomness, which a test answers the same
/// on every run, and `core:fuel`, whose `spent` answers `None` since a metered
/// run is never cached. Every other import is an effect whose answer can change
/// between runs (a clock, secure randomness, a file, the network,
/// `core:eval`), so it decides the outcome as much as the compile's inputs do.
const OUTCOME_NEUTRAL_IMPORTS: &[&str] = &[
    "wasi:cli/types",
    "wasi:cli/stdout",
    "wasi:cli/stderr",
    "wasi:cli/exit",
    "wasi:random/insecure",
    "wasi:random/insecure-seed",
    "core:fuel/fuel-host",
];

/// The first of `imports` whose answers can change between runs, so a
/// component importing it cannot be cached; `None` where its tests depend on
/// nothing beyond what its compile read.
pub(crate) fn outcome_deciding_import<'a>(
    mut imports: impl Iterator<Item = &'a str>,
) -> Option<&'a str> {
    imports.find(|name| {
        let unversioned = name
            .split_once('@')
            .map_or(*name, |(interface, _)| interface);
        !OUTCOME_NEUTRAL_IMPORTS.contains(&unversioned)
    })
}

/// Why a file's outcome is not cached.
pub(crate) enum Uncached {
    /// Something its compile read was not recorded.
    Untracked,
    /// It imports an effect whose answers can change between runs.
    Imports(String),
    /// A test failed, or a `#[TODO]` one passed.
    Failed,
    CompileFailed,
    LoadFailed,
    /// A `#![TODO]` module whose expected compile error fired.
    TodoModule,
}

impl fmt::Display for Uncached {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Untracked => write!(f, "its compile read something no input records"),
            Self::Imports(name) => write!(f, "imports {name}"),
            Self::Failed => write!(f, "not every test passed"),
            Self::CompileFailed => write!(f, "it failed to compile"),
            Self::LoadFailed => write!(f, "it failed to load"),
            Self::TodoModule => write!(f, "a `#![TODO]` module's compile error is never cached"),
        }
    }
}

/// A cached file's tests, counted again on a hit.
#[derive(Clone, Copy, Default, serde::Serialize, serde::Deserialize)]
pub(crate) struct Tally {
    pub(crate) passed: u32,
    /// `#[TODO]` tests that trapped, as expected.
    pub(crate) todo_pending: u32,
}

impl Tally {
    /// What a report of a cached file says about it.
    pub(crate) fn describe(self) -> String {
        if self.passed == 0 && self.todo_pending == 0 {
            return "compiled before and ran no tests; nothing it read changed".to_string();
        }
        let mut text = format!("{} passed", self.passed);
        if self.todo_pending > 0 {
            text.push_str(&format!(", {} todo", self.todo_pending));
        }
        text.push_str(" before; nothing it read changed");
        text
    }
}

pub(crate) struct TestCache {
    cache: InputCache,
    /// `--explain-cache`: say on stderr why each file missed or was not
    /// stored.
    explain: bool,
}

impl TestCache {
    pub(crate) fn new(flags: &CompileFlags, runtime_knobs: RuntimeKnobs, explain: bool) -> Self {
        let cache = InputCache::new("test", flags, runtime_knobs);
        if explain {
            eprintln!("test cache: {}", cache.identity());
        }
        Self { cache, explain }
    }

    /// Take out of `files` each one whose tests passed, or that ran none, when
    /// it last ran and that nothing it read has changed since, with how they
    /// went.
    pub(crate) fn take_hits(&self, files: &mut Vec<String>) -> Vec<(String, Tally)> {
        let mut hits = Vec::new();
        files.retain(|file| match self.cache.check(Path::new(file)) {
            Ok(tally) => {
                hits.push((file.clone(), tally));
                false
            }
            Err(miss) => {
                if self.explain {
                    eprintln!("test cache: {file}: missed: {miss}");
                }
                true
            }
        });
        hits
    }

    /// Record that `file`, having read `inputs`, passed as `tally` says, or say
    /// why it is not recorded.
    pub(crate) fn store(&self, file: &str, outcome: Result<(Vec<Input>, Tally), Uncached>) {
        match outcome {
            Ok((inputs, tally)) => self.cache.store(Path::new(file), inputs, tally),
            Err(uncached) => {
                if self.explain {
                    eprintln!("test cache: {file}: not stored: {uncached}");
                }
            }
        }
    }
}
