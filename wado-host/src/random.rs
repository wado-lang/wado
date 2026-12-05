//! The `wasi:random` a host gives a program whose result must be a function of
//! its input: a Kiln generator, a program `core:eval` runs, and a test.

use rand::SeedableRng;
use rand::rngs::ChaCha12Rng;
use wasmtime::component::Linker;
use wasmtime_wasi::WasiCtxBuilder;
use wasmtime_wasi::p3::bindings::random::{insecure, insecure_seed};
use wasmtime_wasi::random::{WasiRandom, WasiRandomView};

/// The interfaces [`add_to_linker`] links.
pub const INTERFACES: [&str; 2] = [
    "wasi:random/insecure@0.3.0",
    "wasi:random/insecure-seed@0.3.0",
];

/// Links `wasi:random/insecure` and `insecure-seed`. The store's context answers
/// them, so build it through [`fixed_seed`].
pub fn add_to_linker<T: WasiRandomView + 'static>(linker: &mut Linker<T>) -> wasmtime::Result<()> {
    insecure::add_to_linker::<_, WasiRandom>(linker, T::random)?;
    insecure_seed::add_to_linker::<_, WasiRandom>(linker, T::random)
}

/// Answers `wasi:random/insecure` and `insecure-seed` the same on every run,
/// which both permit: `insecure` places no requirement on its values, and
/// `insecure-seed` may be entirely deterministic. `insecure` still differs from
/// one draw to the next, so a caller that draws until it gets a new value ends.
/// `ChaCha12` is named rather than `StdRng`, whose output rand does not promise
/// to keep across versions.
pub fn fixed_seed(builder: &mut WasiCtxBuilder, seed: u64) -> &mut WasiCtxBuilder {
    let mut key = [0; 32];
    key[..8].copy_from_slice(&seed.to_le_bytes());
    builder
        .insecure_random(ChaCha12Rng::from_seed(key))
        .insecure_random_seed(u128::from(seed))
}

/// The seed of the `index`th worker a guest seeded with `parent` starts: a
/// function of the two alone, so a run draws the same wherever it runs, and
/// apart from `parent` and every sibling's. The finalizer of `SplitMix64` mixes
/// it.
#[must_use]
pub fn derived_seed(parent: u64, index: u64) -> u64 {
    fn mix(mut z: u64) -> u64 {
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    mix(parent ^ mix(index.wrapping_add(0x9e37_79b9_7f4a_7c15)))
}
