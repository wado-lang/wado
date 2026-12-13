//! A cache of what a compile of one file produced, valid while nothing the
//! compile read has changed. `wado test` keeps a pass in one, `wado run` a
//! component.
//!
//! An entry is named by the options the run was given and the file's path, and
//! holds the `wado` binary it was made by ([`binary_digest`]) and every file
//! and environment variable its compile read, the stdlib modules it took among
//! them. A rebuilt binary therefore replaces the entry rather than adding one
//! beside it. It lives in the derived directory of the build's [`BuildOwner`].

use std::ffi::OsString;
use std::fmt::{self, Debug};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::Serialize;
use serde::de::DeserializeOwned;
use sha2::{Digest, Sha256};
use wado_compiler::hashmap::IndexMap;
use wado_lsp::host::discovery::{Disk, absolute};
use wado_lsp::host::is_absent;

use crate::cache::BuildOwner;
use crate::compile::CompileFlags;
use crate::fingerprint::{Input, InputKey, binary_digest, hash_field, write_entry};
use crate::kiln_provider::hex32;
use wado_host::sync::lock;

/// The `WADO_*` environment, sorted. The compiler reads these itself
/// (`WADO_SKIP_PASS`, say) rather than through its host,
/// and they change what it emits.
fn wado_env() -> Vec<(OsString, OsString)> {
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

pub(crate) struct InputCache {
    /// Names the [`BuildOwner::derived_dir`] entries go in.
    kind: &'static str,
    /// The run's options.
    options: [u8; 32],
    binary: String,
    /// `--no-cache`: store, but never answer from, the cache.
    read: bool,
    /// The package whose derived directory holds every entry, where not each
    /// file's own ([`CompileFlags::owner`]).
    owner: Option<BuildOwner>,
    /// What each input holds now, read once per run however many entries list
    /// it.
    now: Mutex<IndexMap<InputKey, Option<Input>>>,
}

impl InputCache {
    /// `flags` and `context` render everything about the run beyond the
    /// compile's reads that can change an outcome.
    pub(crate) fn new(kind: &'static str, flags: &CompileFlags, context: impl Debug) -> Self {
        let mut keyed = flags.clone();
        // `--no-cache` only skips reading, so it is no part of the key.
        keyed.knobs.no_cache = false;
        let options = format!("{keyed:?} {context:?} {:?}", wado_env());
        Self {
            kind,
            options: Sha256::digest(options.as_bytes()).into(),
            binary: hex32(&binary_digest()),
            read: !flags.knobs.no_cache,
            owner: flags.owner.clone(),
            now: Mutex::default(),
        }
    }

    /// `file`'s entry; `None` where no directory can hold it.
    pub(crate) fn slot(&self, file: &Path) -> Option<Slot<'_>> {
        let file = absolute(file);
        let mut hasher = Sha256::new();
        hasher.update(self.options);
        hash_field(&mut hasher, file.as_os_str().as_encoded_bytes());
        let key: [u8; 32] = hasher.finalize().into();
        let owner = self
            .owner
            .clone()
            .unwrap_or_else(|| BuildOwner::of_entry(&file, &Disk));
        let stem = owner.derived_dir(self.kind)?.join(hex32(&key));
        Some(Slot { cache: self, stem })
    }

    /// What `file` produced when it last compiled, or why that cannot answer.
    pub(crate) fn check<T: DeserializeOwned>(&self, file: &Path) -> Result<T, Miss> {
        self.slot(file).ok_or(Miss::NoPlace)?.check()
    }

    /// What tells this run's entries from another's: the binary and the
    /// options, abbreviated.
    pub(crate) fn identity(&self) -> String {
        format!(
            "binary {} options {}",
            &self.binary[..12],
            &hex32(&self.options)[..12]
        )
    }

    /// What `key` names holds now, read once per run.
    fn now(&self, key: &InputKey) -> Option<Input> {
        lock(&self.now)
            .entry(key.clone())
            .or_insert_with(|| Input::now(key))
            .clone()
    }

    fn unchanged(&self, input: &Input) -> bool {
        self.now(&input.key()).as_ref() == Some(input)
    }

    /// Record that `file`, having read `inputs`, produced `value`.
    pub(crate) fn store<T: Serialize>(&self, file: &Path, inputs: Vec<Input>, value: T) {
        if let Some(slot) = self.slot(file) {
            slot.store(inputs, value);
        }
    }
}

/// Where one file's entry lives, found once for a lookup and a store.
pub(crate) struct Slot<'a> {
    cache: &'a InputCache,
    stem: PathBuf,
}

impl Slot<'_> {
    /// A file kept beside the entry, under `extension`.
    pub(crate) fn path(&self, extension: &str) -> PathBuf {
        self.stem.with_extension(extension)
    }

    pub(crate) fn lookup<T: DeserializeOwned>(&self) -> Option<T> {
        self.check().ok()
    }

    /// The entry's value, where nothing it read has changed since, or why it
    /// cannot answer.
    pub(crate) fn check<T: DeserializeOwned>(&self) -> Result<T, Miss> {
        if !self.cache.read {
            return Err(Miss::NotRead);
        }
        let bytes = std::fs::read(self.path("json")).map_err(|e| {
            if is_absent(&e) {
                Miss::NoEntry
            } else {
                Miss::Unreadable(e.to_string())
            }
        })?;
        let entry: Entry<T> =
            serde_json::from_slice(&bytes).map_err(|e| Miss::Unreadable(e.to_string()))?;
        if entry.binary != self.cache.binary {
            return Err(Miss::Binary {
                recorded: entry.binary,
            });
        }
        let mut changed = entry
            .inputs
            .into_iter()
            .filter(|input| !self.cache.unchanged(input));
        match changed.next() {
            None => Ok(entry.value),
            Some(recorded) => Err(Miss::Changed {
                subject: recorded.subject(),
                now: self
                    .cache
                    .now(&recorded.key())
                    .map_or_else(|| "unreadable".to_string(), |now| now.state()),
                recorded: recorded.state(),
                more: changed.count(),
            }),
        }
    }

    pub(crate) fn store<T: Serialize>(&self, inputs: Vec<Input>, value: T) {
        let binary = self.cache.binary.clone();
        write_entry(
            &self.path("json"),
            &Entry {
                binary,
                inputs,
                value,
            },
        );
    }
}

/// Why an entry did not answer a lookup.
pub(crate) enum Miss {
    /// `--no-cache`.
    NotRead,
    /// No directory can hold the file's entry.
    NoPlace,
    NoEntry,
    Unreadable(String),
    /// Another `wado` binary made the entry.
    Binary {
        recorded: String,
    },
    /// The first input that holds something else now, as [`Input::subject`]
    /// and [`Input::state`] describe it, and how many more do.
    Changed {
        subject: String,
        recorded: String,
        now: String,
        more: usize,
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
                write!(f, "made by binary {}", &recorded[..12])
            }
            Self::Changed {
                subject,
                recorded,
                now,
                more,
            } => {
                write!(f, "{subject} changed ({recorded} -> {now})")?;
                if *more > 0 {
                    write!(f, ", and {more} more input(s)")?;
                }
                Ok(())
            }
        }
    }
}
