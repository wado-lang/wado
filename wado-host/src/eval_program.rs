//! What runs a program `core:eval` compiled, on every host that runs one: the
//! interface's types, and a store with nothing but stdout, stderr, exit, a
//! fixed-seed insecure `wasi:random` and what a runner's device serves, held
//! under a ceiling and a fuel budget.
//!
//! See WEP 2026-09-26 (Eval).

use std::sync::{Arc, OnceLock};

use wasmtime::component::{Component, HasSelf, Linker};
use wasmtime::{Engine, GcHeapOutOfMemory, ResourceLimiter, Store, Trap};
use wasmtime_wasi::I32Exit;
use wasmtime_wasi::cli::{WasiCli, WasiCliView};
use wasmtime_wasi::p3::bindings::Command;
use wasmtime_wasi::p3::bindings::cli::{exit, stderr, stdout};

use crate::engine::{DEFAULT_GC_HEAP_INITIAL_SIZE, fuel_engine};
use crate::guest::{Guest, GuestState};
use crate::options::OptLevel;
use crate::random;
use crate::sync::current_thread_runtime;

wasmtime::component::bindgen!({
    inline: "package wado:eval-runner; world runner { import core:eval/eval-host@0.1.0; }",
    path: "../wado-compiler/lib/core/eval",
    world: "wado:eval-runner/runner",
    imports: { default: async },
    additional_derives: [serde::Serialize, serde::Deserialize],
});

pub use self::core::eval::eval_host::{self, CompileFailure, Outcome, Ran, Status, TrapKind};

/// The most any one memory of an evaluated program may grow to, in bytes.
pub const MEMORY_CEILING: usize = 1 << 30;

/// The most elements any one table may grow to: as many pointers as fit under
/// [`MEMORY_CEILING`]. Derived from it, so a cache key covering that covers it.
const TABLE_CEILING: usize = MEMORY_CEILING / size_of::<usize>();

// The GC heap grows through the same limiter, so it has to start below the
// ceiling or no program could allocate at all.
const _: () = assert!(MEMORY_CEILING as u64 > DEFAULT_GC_HEAP_INITIAL_SIZE);

/// The level an evaluated program compiles at: the test's, but no higher than
/// `-O1`. A test evaluates a program per case, so the compile is most of its
/// cost, and `-O2` compiles a generated Gale parser in 1.5 times what `-O1`
/// takes.
#[must_use]
pub const fn eval_opt_level(test: OptLevel) -> OptLevel {
    match test {
        OptLevel::O0 => OptLevel::O0,
        OptLevel::O1 | OptLevel::O2 | OptLevel::O3 | OptLevel::Os => OptLevel::O1,
    }
}

/// Link `core:eval` into a guest's linker, reaching each store's host through
/// `session`.
///
/// # Errors
///
/// Returns an error if the linker already defines the interface.
pub fn add_to_linker<T: Send + 'static, S: eval_host::Host + Send + 'static>(
    linker: &mut Linker<T>,
    session: fn(&mut T) -> &mut S,
) -> wasmtime::Result<()> {
    eval_host::add_to_linker::<T, HasSelf<S>>(linker, session)
}

/// Adds to a component's linker what a host serves beyond every guest's
/// imports.
pub type Link<T> = fn(&Engine, &Component, &mut Linker<T>) -> anyhow::Result<()>;

/// Runs compiled programs on one engine, built at the first run, each with a
/// store data of its own.
pub struct ProgramRunner<T: 'static> {
    opt_level: OptLevel,
    engine: OnceLock<Engine>,
    make: Arc<dyn Fn(GuestState) -> T + Send + Sync>,
    link: Link<T>,
}

impl ProgramRunner<GuestState> {
    /// A runner serving nothing beyond what every evaluated program reaches,
    /// for the programs of tests compiled at `test`.
    #[must_use]
    pub fn new(test: OptLevel) -> Self {
        Self::serving(test, Arc::new(|guest| guest), |_, _, _| Ok(()))
    }
}

impl<T: Guest> ProgramRunner<T> {
    /// A runner whose programs also reach what `link` adds, over the store
    /// data `make` builds.
    #[must_use]
    pub fn serving(
        test: OptLevel,
        make: Arc<dyn Fn(GuestState) -> T + Send + Sync>,
        link: Link<T>,
    ) -> Self {
        Self {
            opt_level: eval_opt_level(test),
            engine: OnceLock::new(),
            make,
            link,
        }
    }

    /// Run `wasm` on `fuel`, blocking the thread: compiling it to machine code
    /// takes seconds. It drives a runtime of its own, so the caller is a
    /// blocking thread, as `spawn_blocking` gives one, and never a runtime's.
    #[must_use]
    pub fn run(&self, wasm: &[u8], fuel: u64) -> Outcome {
        let engine = self.engine.get_or_init(|| {
            fuel_engine(self.opt_level.to_wasmtime()).expect("building the eval engine")
        });
        let component = Component::new(engine, wasm)
            .unwrap_or_else(|e| panic!("wasmtime rejected the compiler's output: {e:#}"));
        let linker = self
            .linker(engine, &component)
            .expect("linking the eval host");
        if let Err(e) = linker.instantiate_pre(&component) {
            return Outcome::Unavailable(unlinked(engine, &component, &e));
        }
        current_thread_runtime().block_on(run(
            engine,
            &linker,
            &component,
            self.make.as_ref(),
            fuel,
        ))
    }

    fn linker(&self, engine: &Engine, component: &Component) -> anyhow::Result<Linker<T>> {
        let mut linker = Linker::new(engine);
        stdout::add_to_linker::<_, WasiCli>(&mut linker, T::cli)?;
        stderr::add_to_linker::<_, WasiCli>(&mut linker, T::cli)?;
        exit::add_to_linker::<_, WasiCli>(&mut linker, T::cli)?;
        random::add_to_linker(&mut linker)?;
        (self.link)(engine, component, &mut linker)?;
        Ok(linker)
    }
}

/// The import of `component` that `refused` says the linker does not provide.
/// wasmtime names it only in the message.
fn unlinked(engine: &Engine, component: &Component, refused: &wasmtime::Error) -> String {
    let message = format!("{refused:#}");
    component
        .component_type()
        .imports(engine)
        .map(|(name, _)| name)
        .find(|name| message.contains(&format!("`{name}`")))
        .unwrap_or_else(|| panic!("the linker refused no import: {message}"))
        .to_string()
}

/// Stops a program that would grow a memory past [`MEMORY_CEILING`] or a table
/// past [`TABLE_CEILING`]. It fails the growth rather than denying it, so the
/// program stops on an error that [`stopped`] can name.
struct Ceiling;

#[derive(Debug)]
struct CeilingReached;

impl std::fmt::Display for CeilingReached {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("grew past the eval ceiling")
    }
}

impl std::error::Error for CeilingReached {}

fn within(desired: usize, ceiling: usize) -> wasmtime::Result<bool> {
    if desired > ceiling {
        return Err(CeilingReached.into());
    }
    Ok(true)
}

impl ResourceLimiter for Ceiling {
    fn memory_growing(
        &mut self,
        _current: usize,
        desired: usize,
        _maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        within(desired, MEMORY_CEILING)
    }

    fn table_growing(
        &mut self,
        _current: usize,
        desired: usize,
        _maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        within(desired, TABLE_CEILING)
    }
}

async fn run<T: Guest>(
    engine: &Engine,
    linker: &Linker<T>,
    component: &Component,
    make: &(dyn Fn(GuestState) -> T + Send + Sync),
    fuel: u64,
) -> Outcome {
    let (guest, stdout, stderr) = GuestState::evaluated();
    // Not a `guest_store`: a device takes a model's weights in one call, but the
    // cap on fibers stays, whose stacks the ceiling does not count.
    let mut store = Store::new(engine, make(guest));
    store.set_hostcall_fuel(usize::MAX);
    // A box of a type without a size allocates nothing, so none leaks.
    store.limiter(|_| Box::leak(Box::new(Ceiling)));
    store.set_fuel(fuel).expect("the eval engine consumes fuel");

    let status = match Command::instantiate_async(&mut store, component, linker).await {
        Ok(command) => {
            let ran = store
                .run_concurrent(async |accessor| command.wasi_cli_run().call_run(accessor).await)
                .await;
            match ran {
                Ok(Ok(Ok(()))) => Status::Exited(0),
                // How a command reports failure without calling exit; wasmtime's
                // own CLI exits with 1 on it.
                Ok(Ok(Err(()))) => Status::Exited(1),
                Ok(Err(e)) | Err(e) => stopped(&e),
            }
        }
        Err(e) => stopped(&e),
    };
    Outcome::Ran(Ran {
        stdout: stdout.contents().to_vec(),
        stderr: stderr.contents().to_vec(),
        status,
    })
}

/// How a program that did not return from `run` stopped.
fn stopped(error: &wasmtime::Error) -> Status {
    if let Some(I32Exit(code)) = error.downcast_ref::<I32Exit>() {
        return Status::Exited(*code);
    }
    // The GC heap swallows a failed growth and reports the allocation instead.
    if error.is::<CeilingReached>() || error.is::<GcHeapOutOfMemory<()>>() {
        return Status::OutOfMemory;
    }
    match error.downcast_ref::<Trap>() {
        Some(Trap::OutOfFuel) => Status::OutOfFuel,
        Some(trap) => Status::Trapped(trap_kind(*trap)),
        None => Status::Trapped(TrapKind::Other),
    }
}

fn trap_kind(trap: Trap) -> TrapKind {
    match trap {
        Trap::UnreachableCodeReached => TrapKind::Unreachable,
        Trap::StackOverflow => TrapKind::StackOverflow,
        Trap::MemoryOutOfBounds => TrapKind::MemoryOutOfBounds,
        Trap::TableOutOfBounds => TrapKind::TableOutOfBounds,
        Trap::IndirectCallToNull => TrapKind::IndirectCallToNull,
        Trap::BadSignature => TrapKind::BadSignature,
        Trap::IntegerOverflow => TrapKind::IntegerOverflow,
        Trap::IntegerDivisionByZero => TrapKind::IntegerDivisionByZero,
        Trap::BadConversionToInteger => TrapKind::BadConversionToInteger,
        Trap::NullReference => TrapKind::NullReference,
        Trap::ArrayOutOfBounds => TrapKind::ArrayOutOfBounds,
        Trap::AllocationTooLarge => TrapKind::AllocationTooLarge,
        Trap::CastFailure => TrapKind::CastFailure,
        _ => TrapKind::Other,
    }
}

#[cfg(test)]
mod tests {
    use wasm_encoder::{
        Component, ComponentImportSection, ComponentTypeRef, ComponentTypeSection,
        ComponentValType, InstanceType,
    };

    use super::{Outcome, ProgramRunner};
    use crate::options::OptLevel;

    /// A component whose one import is an instance of one function, named
    /// `interface`.
    fn importing(interface: &str) -> Vec<u8> {
        let mut instance = InstanceType::new();
        instance
            .ty()
            .function()
            .params::<_, ComponentValType>([])
            .result(None);
        instance.export("f", ComponentTypeRef::Func(0));
        let mut types = ComponentTypeSection::new();
        types.instance(&instance);
        let mut imports = ComponentImportSection::new();
        imports.import(interface, ComponentTypeRef::Instance(0));
        let mut component = Component::new();
        component.section(&types).section(&imports);
        component.finish()
    }

    #[test]
    fn an_import_the_host_does_not_link_is_unavailable() {
        let outcome = ProgramRunner::new(OptLevel::O0).run(&importing("acme:absent/iface"), 1);
        assert!(matches!(outcome, Outcome::Unavailable(name) if name == "acme:absent/iface"));
    }
}
