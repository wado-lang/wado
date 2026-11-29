//! What `wado build --exe` and the runtime it links agree on: the symbols the
//! component is linked under, and the engine both build it for. wasmtime
//! refuses a `.cwasm` whose engine settings differ from the one loading it.

use std::sync::LazyLock;

#[cfg(feature = "cranelift")]
use wasmtime::{Config, OptLevel};

use crate::options::{ProfileMode, RuntimeKnobs};
use crate::runner::RunEngine;

/// The symbol at the first byte of the linked `.cwasm`.
pub const COMPONENT_SYMBOL: &str = "wado_exe_component";

/// The symbol of a `usize` holding the `.cwasm`'s length in bytes.
pub const COMPONENT_LEN_SYMBOL: &str = "wado_exe_component_len";

static KNOBS: LazyLock<RuntimeKnobs> = LazyLock::new(RuntimeKnobs::default);

/// The engine an executable runs on: `wado run`'s with no flags.
#[must_use]
pub fn run_engine() -> RunEngine<'static> {
    RunEngine {
        #[cfg(feature = "cranelift")]
        opt_level: OptLevel::Speed,
        profile: &ProfileMode::None,
        gc_log: false,
        knobs: &KNOBS,
    }
}

/// The triple the runtime library is built for on this host. wasmtime holds a
/// `.cwasm` to the loading engine's triple, and on Linux the runtime is built
/// for musl whatever libc `wado` itself links.
#[must_use]
pub fn runtime_triple() -> String {
    let arch = std::env::consts::ARCH;
    let rest = if cfg!(target_os = "linux") {
        "unknown-linux-musl"
    } else if cfg!(target_os = "macos") {
        "apple-darwin"
    } else if cfg!(target_os = "windows") {
        "pc-windows-msvc"
    } else {
        unimplemented!("native executables for {}", std::env::consts::OS)
    };
    format!("{arch}-{rest}")
}

/// The configuration the component is compiled under at `opt_level`, for the
/// runtime's triple with no CPU feature inferred from the build machine.
///
/// # Errors
///
/// Fails when wasmtime does not support the triple.
#[cfg(feature = "cranelift")]
pub fn precompile_config(opt_level: OptLevel) -> anyhow::Result<Config> {
    let mut config = RunEngine {
        opt_level,
        ..run_engine()
    }
    .config();
    config.target(&runtime_triple())?;
    Ok(config)
}
