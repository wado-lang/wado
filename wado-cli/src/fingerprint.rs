//! What a cached outcome is known by: the compiler that produced it, and the
//! files it read. Shared by the `core:eval` outcome cache and the
//! [`InputCache`](crate::input_cache) entries `wado test`, `run` and `serve`
//! keep.

use std::path::{Path, PathBuf};

use serde::Serialize;
use sha2::{Digest, Sha256};
use wado_host::atomic_write::write_atomic;
use wado_host::file_identity::running_binary;
use wado_lsp::host::{is_absent, read_prefix};

use crate::kiln_provider::hex32;

/// Writes a cache entry to `path`. Losing one is never an error, since the next
/// run computes it again, and an entry naming a path that is not UTF-8 is lost
/// that way: JSON cannot hold the path.
pub(crate) fn write_entry(path: &Path, entry: &impl Serialize) {
    if let Ok(bytes) = serde_json::to_vec(entry) {
        let _ = write_atomic(path, &bytes);
    }
}

/// What every outcome depends on beyond its own inputs: the running `wado`
/// binary, which links the compiler and wasmtime, and the stdlib it compiles
/// against, which a dev build reads from disk. Read it when the run starts, as
/// [`running_binary`] says.
pub(crate) fn compiler_digest() -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(binary_digest());
    hash_dev_stdlib(&mut hasher);
    hasher.finalize().into()
}

/// [`compiler_digest`] without the stdlib, for a cache that records the stdlib
/// modules each compile took as inputs of their own.
pub(crate) fn binary_digest() -> [u8; 32] {
    Sha256::digest(running_binary()).into()
}

#[cfg(not(feature = "dist"))]
fn hash_dev_stdlib(hasher: &mut Sha256) {
    wado_lsp::host::install_dev_stdlib();
    for (file, source) in wado_compiler::stdlib::installed_dev_stdlib() {
        hash_field(hasher, file.as_bytes());
        hash_field(hasher, source.as_bytes());
    }
}

/// A `dist` build embeds the stdlib, so rebuilding the binary is the only way
/// to change it.
#[cfg(feature = "dist")]
fn hash_dev_stdlib(_hasher: &mut Sha256) {}

/// Length-prefixed, so no two sequences of fields hash alike.
pub(crate) fn hash_field(hasher: &mut Sha256, bytes: &[u8]) {
    hasher.update((bytes.len() as u64).to_le_bytes());
    hasher.update(bytes);
}

/// The head of a hex digest, enough for a reader to tell two apart.
pub(crate) fn abbreviated(digest: &str) -> &str {
    &digest[..12]
}

/// Something a compile looked up, by what it found.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(untagged)]
pub(crate) enum Input {
    File(FileInput),
    /// An environment variable, as a `#[param(from_env = ...)]` reads one.
    /// `None` where it was unset.
    Env {
        env: String,
        value: Option<String>,
    },
}

/// A file, known by its contents, or by its absence.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct FileInput {
    path: PathBuf,
    /// How many leading bytes the compile depended on, as a Kiln input cut to
    /// its probe's extent; `None` is the whole file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    prefix: Option<u64>,
    /// `None` where the file was absent.
    sha256: Option<String>,
}

/// What an [`Input`] is of, whatever it held.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum InputKey {
    File(PathBuf, Option<u64>),
    Env(String),
}

impl Input {
    pub(crate) fn of(path: PathBuf, bytes: Option<&[u8]>) -> Self {
        Self::hashed(path, None, bytes.map(|bytes| Sha256::digest(bytes).into()))
    }

    /// An input whose bytes the caller has already hashed.
    pub(crate) fn hashed(path: PathBuf, prefix: Option<u64>, sha256: Option<[u8; 32]>) -> Self {
        Self::File(FileInput {
            path,
            prefix,
            sha256: sha256.map(|hash| hex32(&hash)),
        })
    }

    pub(crate) fn key(&self) -> InputKey {
        match self {
            Self::File(file) => InputKey::File(file.path.clone(), file.prefix),
            Self::Env { env, .. } => InputKey::Env(env.clone()),
        }
    }

    /// What the input is of, for a reader.
    pub(crate) fn subject(&self) -> String {
        match self {
            Self::File(FileInput {
                path, prefix: None, ..
            }) => path.display().to_string(),
            Self::File(FileInput {
                path,
                prefix: Some(prefix),
                ..
            }) => format!("{} (first {prefix} bytes)", path.display()),
            Self::Env { env, .. } => format!("${env}"),
        }
    }

    /// What the input held, for a reader. A variable's value is never shown:
    /// it may be a secret, and this reaches CI logs.
    pub(crate) fn state(&self) -> String {
        match self {
            Self::File(FileInput {
                sha256: Some(sha256),
                ..
            }) => format!("sha256 {}", abbreviated(sha256)),
            Self::File(FileInput { sha256: None, .. }) => "absent".to_string(),
            Self::Env {
                value: Some(value), ..
            } => format!(
                "set, sha256 {}",
                abbreviated(&hex32(&Sha256::digest(value.as_bytes()).into()))
            ),
            Self::Env { value: None, .. } => "unset".to_string(),
        }
    }

    pub(crate) fn is_file_named(&self, name: &str) -> bool {
        matches!(self, Self::File(file) if file.path.file_name().is_some_and(|n| n == name))
    }

    pub(crate) fn unchanged(&self) -> bool {
        Self::now(&self.key()).as_ref() == Some(self)
    }

    /// What `key` names holds now; `None` where it cannot be read, which
    /// matches no recorded input.
    pub(crate) fn now(key: &InputKey) -> Option<Self> {
        match key {
            InputKey::File(path, prefix) => Self::on_disk(path.clone(), *prefix),
            InputKey::Env(name) => Some(Self::Env {
                env: name.clone(),
                value: std::env::var(name).ok(),
            }),
        }
    }

    /// What `path` holds now, its first `prefix` bytes where that is given.
    pub(crate) fn on_disk(path: PathBuf, prefix: Option<u64>) -> Option<Self> {
        match read_prefix(&path, prefix) {
            Ok(bytes) => Some(Self::hashed(
                path,
                prefix,
                Some(Sha256::digest(bytes).into()),
            )),
            Err(e) if is_absent(&e) => Some(Self::hashed(path, prefix, None)),
            Err(_) => None,
        }
    }
}
