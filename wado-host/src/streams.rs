//! What a host-produced `stream<u8>` writes into a read.

use wasmtime::component::Destination;
use wasmtime::{AsContextMut, Result};

/// How many bytes a host's read takes at most from a producer that could give
/// more: a host reader names no length of its own.
const HOST_READ: usize = 64 * 1024;

/// How many bytes the read `dst` takes now: what a guest's buffer has room for,
/// or [`HOST_READ`] for the host, which may read what a guest handed on.
pub fn read_capacity<B>(dst: &Destination<'_, u8, B>, store: impl AsContextMut) -> Result<usize> {
    Ok(dst.remaining(store)?.unwrap_or(HOST_READ))
}
