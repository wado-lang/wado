//! The `wado test` result cache: a file whose tests all passed, or that runs
//! none, is neither compiled nor run again while nothing it read has changed,
//! an [`OwnedCache`] entry.
//!
//! It is stored only for a file whose outcome those files decide: one whose
//! tests may call an effect
//! [`outcome_deciding_import`](wado_host::input_cache::outcome_deciding_import)
//! names receives what no compile recorded, and runs every time.

use std::fmt;
use std::path::Path;

use wado_host::fingerprint::Input;

use crate::compile::CompileFlags;
use crate::input_cache::OwnedCache;
use crate::knobs::RuntimeKnobs;

/// Why a file's outcome is not cached.
pub(crate) enum Uncached {
    /// Something its compile read was not recorded.
    Untracked,
    /// A test of it may call an import whose answers can change between runs.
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
    cache: OwnedCache,
    /// `--explain-cache`: say on stderr why each file missed or was not
    /// stored.
    explain: bool,
}

impl TestCache {
    pub(crate) fn new(flags: &CompileFlags, runtime_knobs: RuntimeKnobs, explain: bool) -> Self {
        let cache = OwnedCache::new("test", flags, runtime_knobs);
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
