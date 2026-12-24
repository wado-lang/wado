//! A cache of outcomes, each valid while nothing its compile read has changed.
//! `wado` keeps passes and components in one, the e2e harness its passes.
//!
//! An entry holds the binary it was made by and every file and environment
//! variable its compile read, the stdlib modules it took among them. The
//! caller names the file it lives in, so another binary's outcome replaces the
//! entry rather than adding one beside it.

use std::ffi::OsString;
use std::fmt;
use std::path::Path;
use std::sync::Mutex;

use serde::Serialize;
use serde::de::DeserializeOwned;
use wado_compiler::hashmap::IndexMap;
use wado_lsp::host::is_absent;
use wasmparser::{Parser, Payload};

use crate::fingerprint::{Input, InputKey, abbreviated, write_entry};
use crate::sync::lock;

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
pub fn outcome_deciding_import<'a>(mut imports: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    imports.find(|name| {
        let unversioned = name
            .split_once('@')
            .map_or(*name, |(interface, _)| interface);
        !OUTCOME_NEUTRAL_IMPORTS.contains(&unversioned)
    })
}

/// The names `component` itself imports, not what a component inside it does.
///
/// # Panics
///
/// `component` is not a well-formed component.
#[must_use]
pub fn component_imports(component: &[u8]) -> Vec<String> {
    let mut depth = 0;
    let mut names = Vec::new();
    for payload in Parser::new(0).parse_all(component) {
        match payload.expect("a compiled component parses") {
            Payload::ModuleSection { .. } | Payload::ComponentSection { .. } => depth += 1,
            Payload::End(_) => depth -= 1,
            Payload::ComponentImportSection(section) if depth == 0 => {
                for import in section {
                    let import = import.expect("a compiled component's imports parse");
                    names.push(import.name.name.to_string());
                }
            }
            _ => {}
        }
    }
    names
}

/// The `WADO_*` environment, sorted. The compiler reads these itself
/// (`WADO_SKIP_PASS`, say) rather than through its host,
/// and they change what it emits.
#[must_use]
pub fn wado_env() -> Vec<(OsString, OsString)> {
    let mut vars: Vec<_> = std::env::vars_os()
        .filter(|(name, _)| name.as_encoded_bytes().starts_with(b"WADO_"))
        .collect();
    vars.sort();
    vars
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Entry<T> {
    binary: String,
    inputs: Vec<Input>,
    value: T,
}

/// Whether a run answers from the entries it finds. It stores either way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lookup {
    Answer,
    Skip,
}

/// The entries of one run.
pub struct InputCache {
    /// The digest of the binary running, in hex.
    binary: String,
    lookup: Lookup,
    /// What each input holds now, read once per run however many entries list
    /// it.
    now: Mutex<IndexMap<InputKey, Option<Input>>>,
}

impl InputCache {
    #[must_use]
    pub fn new(binary: String, lookup: Lookup) -> Self {
        Self {
            binary,
            lookup,
            now: Mutex::default(),
        }
    }

    /// The binary, abbreviated, for a reader.
    #[must_use]
    pub fn binary(&self) -> &str {
        abbreviated(&self.binary)
    }

    /// Whether what `input` names holds what it recorded, read once per run.
    fn unchanged(&self, input: &Input) -> bool {
        let key = input.key();
        lock(&self.now)
            .entry(key.clone())
            .or_insert_with(|| Input::now(&key))
            .as_ref()
            == Some(input)
    }

    /// What [`Self::unchanged`] read for `input`, for a reader.
    fn state_now(&self, input: &Input) -> String {
        lock(&self.now)
            .get(&input.key())
            .expect("`unchanged` read the input")
            .as_ref()
            .map_or_else(|| "unreadable".to_string(), Input::state)
    }

    /// The value of the entry at `path`, where nothing it read has changed
    /// since, or why it cannot answer.
    ///
    /// # Errors
    ///
    /// Why the entry cannot answer.
    pub fn check<T: DeserializeOwned>(&self, path: &Path) -> Result<T, Miss> {
        if self.lookup == Lookup::Skip {
            return Err(Miss::NotRead);
        }
        let bytes = std::fs::read(path).map_err(|e| {
            if is_absent(&e) {
                Miss::NoEntry
            } else {
                Miss::Unreadable(e.to_string())
            }
        })?;
        let entry: Entry<T> =
            serde_json::from_slice(&bytes).map_err(|e| Miss::Unreadable(e.to_string()))?;
        if entry.binary != self.binary {
            return Err(Miss::Binary {
                recorded: entry.binary,
            });
        }
        match entry.inputs.iter().find(|input| !self.unchanged(input)) {
            None => Ok(entry.value),
            Some(recorded) => Err(Miss::Changed {
                subject: recorded.subject(),
                recorded: recorded.state(),
                now: self.state_now(recorded),
            }),
        }
    }

    /// Record at `path` that a compile that read `inputs` produced `value`.
    pub fn store<T: Serialize>(&self, path: &Path, inputs: Vec<Input>, value: T) {
        let binary = self.binary.clone();
        write_entry(
            path,
            &Entry {
                binary,
                inputs,
                value,
            },
        );
    }
}

/// Why an entry did not answer a lookup.
pub enum Miss {
    /// [`Lookup::Skip`].
    NotRead,
    /// No directory can hold the file's entry.
    NoPlace,
    NoEntry,
    Unreadable(String),
    /// Another binary made the entry.
    Binary {
        recorded: String,
    },
    /// The first input that holds something else now, as [`Input::subject`]
    /// and [`Input::state`] describe it. The lookup stops there, so no miss
    /// reads more than a hit would.
    Changed {
        subject: String,
        recorded: String,
        now: String,
    },
}

impl fmt::Display for Miss {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotRead => write!(f, "--no-cache"),
            Self::NoPlace => write!(f, "no directory can hold its entry"),
            Self::NoEntry => write!(f, "no entry"),
            Self::Unreadable(reason) => write!(f, "entry unreadable: {reason}"),
            Self::Binary { recorded } => {
                write!(f, "made by binary {}", abbreviated(recorded))
            }
            Self::Changed {
                subject,
                recorded,
                now,
            } => write!(f, "{subject} changed ({recorded} -> {now})"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::read_log::ReadLog;

    fn cache(binary: &str) -> InputCache {
        InputCache::new(binary.repeat(64), Lookup::Answer)
    }

    /// Each kind of change to what an outcome read leaves its entry silent.
    #[test]
    fn an_entry_answers_until_something_it_read_changes() {
        let dir = tempfile::tempdir().unwrap();
        let read = dir.path().join("read.wado");
        let absent = dir.path().join("absent.wado");
        let written = dir.path().join("golden");
        let entry = dir.path().join("cache/entry.json");
        std::fs::write(&read, "v1").unwrap();
        std::fs::write(&written, "new").unwrap();
        let log = ReadLog::default();
        log.read(&read).unwrap();
        assert!(log.read(&absent).is_err());
        log.wrote(&written, b"new");
        cache("a").store(&entry, log.reads().unwrap(), 7);

        let answer = |binary: &str| cache(binary).check::<i32>(&entry).ok();
        assert_eq!(answer("a"), Some(7));
        assert_eq!(answer("b"), None);

        std::fs::write(&read, "v2").unwrap();
        assert_eq!(answer("a"), None);
        std::fs::write(&read, "v1").unwrap();
        assert_eq!(answer("a"), Some(7));

        std::fs::write(&absent, "").unwrap();
        assert_eq!(answer("a"), None);
        std::fs::remove_file(&absent).unwrap();

        std::fs::write(&written, "old").unwrap();
        assert_eq!(answer("a"), None);
        std::fs::remove_file(&written).unwrap();
        assert_eq!(answer("a"), None);
    }

    #[test]
    fn a_run_that_skips_its_lookups_still_stores() {
        let dir = tempfile::tempdir().unwrap();
        let entry = dir.path().join("entry.json");
        let skipping = InputCache::new("a".repeat(64), Lookup::Skip);
        skipping.store(&entry, Vec::new(), 1);
        assert!(skipping.check::<i32>(&entry).is_err());
        assert_eq!(cache("a").check::<i32>(&entry).ok(), Some(1));
    }

    #[test]
    fn an_import_that_can_answer_otherwise_decides_the_outcome() {
        let decides = |names: &[&'static str]| outcome_deciding_import(names.iter().copied());
        assert_eq!(decides(&["wasi:cli/stdout@0.3.0", "wasi:cli/types"]), None);
        assert_eq!(
            decides(&["wasi:cli/stdout@0.3.0", "wasi:clocks/system-clock@0.3.0"]),
            Some("wasi:clocks/system-clock@0.3.0")
        );
    }
}
