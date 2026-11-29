//! The wasmtime configuration every host of Wado's output shares, so a program
//! runs under the e2e harness and a runner as it does under `wado`.

#[cfg(feature = "cranelift")]
use wasmtime::OptLevel;
use wasmtime::{Collector, Config, Engine, Store};

#[cfg(feature = "cranelift")]
use crate::fuel::meter_fuel;

/// wado's default GC collector.
///
/// wasmtime's own default ([`Collector::Auto`]) still resolves to the deferred
/// reference-counting collector in this generation. We prefer the copying
/// collector: on allocation-heavy / small-live-set workloads it is several
/// times faster at the same resident set size, and it collects cycles.
pub const DEFAULT_COLLECTOR: Collector = Collector::Copying;

/// The GC heap every guest starts with, whatever its world. The copying
/// collector splits it in two, so a program allocates through half per cycle.
pub const DEFAULT_GC_HEAP_INITIAL_SIZE: u64 = 256 << 20;

/// The Wasm stack a guest may use, twice wasmtime's default. A recursive-descent
/// parser Gale generates takes a frame per rule, so wasmtime's 512 KiB ran out
/// near 300 nested templates in Wado.g4. Within the 2 MiB async stack, which
/// must hold it.
pub const MAX_WASM_STACK: usize = 1 << 20;

/// Enable the Wasm features what Wado emits may use.
fn enable_wasm_features(config: &mut Config) {
    config.wasm_component_model_gc(true);
    config.wasm_component_model_more_async_builtins(true);
    config.wasm_component_model_async_stackful(true);
    config.wasm_component_model_error_context(true);
    config.wasm_component_model_map(true);
    // config.wasm_stack_switching(true); // Not supported on macOS
    // Honor the `metadata.code.branch_hint` custom section so Cranelift can
    // lay out hinted branches (from `builtin::cold_path()`) for the
    // predicted-taken path.
    config.wasm_branch_hinting(true);
}

/// A configuration with every Wasm feature [`enable_wasm_features`] lists and
/// the default GC. It sets nothing only a compiler reads, so an engine without
/// Cranelift takes it to run code compiled ahead of time.
#[must_use]
pub fn runtime_config() -> Config {
    let mut config = Config::new();
    enable_wasm_features(&mut config);
    config.collector(DEFAULT_COLLECTOR);
    // wasmtime collects before it grows, so a heap starting at zero doubles its
    // way up to the working set and pays a full trace at every rung. The 4 GiB
    // of address space is reserved either way: this commits, it does not map.
    config.gc_heap_initial_size(DEFAULT_GC_HEAP_INITIAL_SIZE);
    config.max_wasm_stack(MAX_WASM_STACK);
    config
}

/// [`runtime_config`], compiling at `opt_level`.
#[cfg(feature = "cranelift")]
#[must_use]
pub fn default_config(opt_level: OptLevel) -> Config {
    let mut config = runtime_config();
    config.cranelift_opt_level(opt_level);
    config
}

/// A store for a guest, without the caps wasmtime sets against an untrusted
/// one: the guest is the user's own program. A device takes a model's weights
/// in one call, past the default cap on what a guest copies to the host, and
/// every in-flight `wado serve` handler holds a fiber, past the default 64.
#[must_use]
pub fn guest_store<T: 'static>(engine: &Engine, data: T) -> Store<T> {
    let mut store = Store::new(engine, data);
    store.set_hostcall_fuel(usize::MAX);
    store.set_max_fibers(u32::MAX);
    store
}

/// An engine on [`default_config`] that consumes fuel, for a guest run under a
/// budget: a Kiln generator, or a program `core:eval` evaluates. Without fuel
/// consumption the runtime rejects `Store::set_fuel`.
///
/// # Errors
///
/// Fails when wasmtime rejects the configuration.
#[cfg(feature = "cranelift")]
pub fn fuel_engine(opt_level: OptLevel) -> anyhow::Result<Engine> {
    let mut config = default_config(opt_level);
    meter_fuel(&mut config);
    Ok(Engine::new(&config)?)
}
