//! Where `wado` keeps each [`InputCache`] entry: `wado test` a pass, `wado run`
//! a component.
//!
//! An entry is named by the options the run was given and the file's path. It
//! lives in the derived directory of the build's [`BuildOwner`].

use std::fmt::Debug;
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde::de::DeserializeOwned;
use sha2::{Digest, Sha256};
use wado_host::fingerprint::{Input, abbreviated, hash_field, hex32};
use wado_host::input_cache::{InputCache, Lookup, Miss, wado_env};
use wado_lsp::host::discovery::{Disk, absolute};

use crate::cache::BuildOwner;
use crate::compile::CompileFlags;
use crate::fingerprint::binary_digest;

pub(crate) struct OwnedCache {
    /// Names the [`BuildOwner::derived_dir`] entries go in.
    kind: &'static str,
    /// The run's options.
    options: [u8; 32],
    /// The package whose derived directory holds every entry, where not each
    /// file's own ([`CompileFlags::owner`]).
    owner: Option<BuildOwner>,
    entries: InputCache,
}

impl OwnedCache {
    /// `flags` and `context` render everything about the run beyond the
    /// compile's reads that can change an outcome.
    pub(crate) fn new(kind: &'static str, flags: &CompileFlags, context: impl Debug) -> Self {
        let mut keyed = flags.clone();
        // `--no-cache` only skips reading, so it is no part of the key.
        keyed.knobs.no_cache = false;
        let options = format!("{keyed:?} {context:?} {:?}", wado_env());
        let lookup = if flags.knobs.no_cache {
            Lookup::Skip
        } else {
            Lookup::Answer
        };
        Self {
            kind,
            options: Sha256::digest(options.as_bytes()).into(),
            owner: flags.owner.clone(),
            entries: InputCache::new(hex32(&binary_digest()), lookup),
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
        Some(Slot {
            entries: &self.entries,
            stem,
        })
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
            self.entries.binary(),
            abbreviated(&hex32(&self.options))
        )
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
    entries: &'a InputCache,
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
        self.entries.check(&self.path("json"))
    }

    pub(crate) fn store<T: Serialize>(&self, inputs: Vec<Input>, value: T) {
        self.entries.store(&self.path("json"), inputs, value);
    }
}
