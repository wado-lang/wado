//! What a cached outcome read: each file and environment variable, by what it
//! held.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use serde::Serialize;
use sha2::{Digest, Sha256};
use wado_lsp::host::{is_absent, read_prefix};

use crate::atomic_write::write_atomic;

/// `bytes` as lowercase hex.
#[must_use]
pub fn hex32(bytes: &[u8; 32]) -> String {
    let mut out = String::with_capacity(64);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// Writes a cache entry to `path`. Losing one is never an error, since the next
/// run computes it again, and an entry naming a path that is not UTF-8 is lost
/// that way: JSON cannot hold the path.
pub fn write_entry(path: &Path, entry: &impl Serialize) {
    if let Ok(bytes) = serde_json::to_vec(entry) {
        let _ = write_atomic(path, &bytes);
    }
}

/// Length-prefixed, so no two sequences of fields hash alike.
pub fn hash_field(hasher: &mut Sha256, bytes: &[u8]) {
    hasher.update((bytes.len() as u64).to_le_bytes());
    hasher.update(bytes);
}

/// The head of a hex digest, enough for a reader to tell two apart.
#[must_use]
pub fn abbreviated(digest: &str) -> &str {
    &digest[..12]
}

/// Something a compile looked up, by what it found.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(untagged)]
pub enum Input {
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
pub struct FileInput {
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
pub enum InputKey {
    File(PathBuf, Option<u64>),
    Env(String),
}

impl Input {
    #[must_use]
    pub fn of(path: PathBuf, bytes: Option<&[u8]>) -> Self {
        Self::hashed(path, None, bytes.map(|bytes| Sha256::digest(bytes).into()))
    }

    /// An input whose bytes the caller has already hashed.
    #[must_use]
    pub fn hashed(path: PathBuf, prefix: Option<u64>, sha256: Option<[u8; 32]>) -> Self {
        Self::File(FileInput {
            path,
            prefix,
            sha256: sha256.map(|hash| hex32(&hash)),
        })
    }

    #[must_use]
    pub fn key(&self) -> InputKey {
        match self {
            Self::File(file) => InputKey::File(file.path.clone(), file.prefix),
            Self::Env { env, .. } => InputKey::Env(env.clone()),
        }
    }

    /// What the input is of, for a reader.
    #[must_use]
    pub fn subject(&self) -> String {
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
    #[must_use]
    pub fn state(&self) -> String {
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

    #[must_use]
    pub fn is_file_named(&self, name: &str) -> bool {
        matches!(self, Self::File(file) if file.path.file_name().is_some_and(|n| n == name))
    }

    #[must_use]
    pub fn is_file_under(&self, dir: &Path) -> bool {
        matches!(self, Self::File(file) if file.path.starts_with(dir))
    }

    #[must_use]
    pub fn unchanged(&self) -> bool {
        Self::now(&self.key()).as_ref() == Some(self)
    }

    /// What `key` names holds now; `None` where it cannot be read, which
    /// matches no recorded input.
    #[must_use]
    pub fn now(key: &InputKey) -> Option<Self> {
        match key {
            InputKey::File(path, prefix) => Self::on_disk(path.clone(), *prefix),
            InputKey::Env(name) => Some(Self::Env {
                env: name.clone(),
                value: std::env::var(name).ok(),
            }),
        }
    }

    /// What `path` holds now, its first `prefix` bytes where that is given.
    #[must_use]
    pub fn on_disk(path: PathBuf, prefix: Option<u64>) -> Option<Self> {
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
