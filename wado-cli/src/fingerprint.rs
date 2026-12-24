//! The compiler a cached outcome was produced by. What it read is
//! [`wado_host::fingerprint`]'s to say.

use sha2::{Digest, Sha256};
use wado_host::file_identity::running_binary;
#[cfg(not(feature = "dist"))]
use wado_host::fingerprint::hash_field;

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
