//! What runs a program `core:eval` compiled, on every host that runs one: the
//! interface's types, and a store with nothing but stdout, stderr, exit and a
//! fixed-seed insecure `wasi:random`, held under a ceiling and a fuel budget.
//!
//! See WEP 2026-09-26 (Eval).

use std::sync::OnceLock;

use wasmtime::component::{Component, HasSelf, Linker, ResourceTable};
use wasmtime::{Engine, GcHeapOutOfMemory, OptLevel, ResourceLimiter, Store, Trap};
use wasmtime_wasi::cli::{WasiCli, WasiCliView};
use wasmtime_wasi::p2::pipe::MemoryOutputPipe;
use wasmtime_wasi::p3::bindings::Command;
use wasmtime_wasi::p3::bindings::cli::{exit, stderr, stdout};
use wasmtime_wasi::{I32Exit, WasiCtx, WasiCtxView, WasiView};

use crate::engine::{DEFAULT_GC_HEAP_INITIAL_SIZE, fuel_engine};
use crate::guest::CAPTURED_STDIO_CAPACITY;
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

/// The `wasi:cli` interfaces the program is linked against, beside
/// [`random::INTERFACES`].
const CLI_INTERFACES: &[&str] = &[
    "wasi:cli/types@0.3.0",
    "wasi:cli/stdout@0.3.0",
    "wasi:cli/stderr@0.3.0",
    "wasi:cli/exit@0.3.0",
];

/// Whether the program's linker provides `interface`. A component importing
/// anything else is refused as `Unavailable` before it is instantiated.
fn is_linked(interface: &str) -> bool {
    CLI_INTERFACES.contains(&interface) || random::INTERFACES.contains(&interface)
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

/// Runs compiled programs on one engine, built at the first run.
pub struct ProgramRunner {
    opt_level: OptLevel,
    engine: OnceLock<(Engine, Linker<Program>)>,
}

impl ProgramRunner {
    /// A runner compiling each program to machine code at `opt_level`.
    #[must_use]
    pub fn new(opt_level: OptLevel) -> Self {
        Self {
            opt_level,
            engine: OnceLock::new(),
        }
    }

    /// Run `wasm` on `fuel`, blocking the thread: compiling it to machine code
    /// takes seconds. It drives a runtime of its own, so the caller is a
    /// blocking thread, as `spawn_blocking` gives one, and never a runtime's.
    #[must_use]
    pub fn run(&self, wasm: &[u8], fuel: u64) -> Outcome {
        let (engine, linker) = self.engine.get_or_init(|| {
            let engine = fuel_engine(self.opt_level).expect("building the eval engine");
            let linker = program_linker(&engine).expect("linking the eval host");
            (engine, linker)
        });
        current_thread_runtime().block_on(run(engine, linker, wasm, fuel))
    }
}

/// The store data of an evaluated program.
struct Program {
    ctx: WasiCtx,
    table: ResourceTable,
    ceiling: Ceiling,
}

impl WasiView for Program {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView {
            ctx: &mut self.ctx,
            table: &mut self.table,
        }
    }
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

fn program_linker(engine: &Engine) -> wasmtime::Result<Linker<Program>> {
    let mut linker = Linker::new(engine);
    stdout::add_to_linker::<_, WasiCli>(&mut linker, Program::cli)?;
    stderr::add_to_linker::<_, WasiCli>(&mut linker, Program::cli)?;
    exit::add_to_linker::<_, WasiCli>(&mut linker, Program::cli)?;
    random::add_to_linker(&mut linker)?;
    Ok(linker)
}

async fn run(engine: &Engine, linker: &Linker<Program>, wasm: &[u8], fuel: u64) -> Outcome {
    let component = Component::new(engine, wasm)
        .unwrap_or_else(|e| panic!("wasmtime rejected the compiler's output: {e:#}"));
    if let Some((name, _)) = component
        .component_type()
        .imports(engine)
        .find(|(name, _)| !is_linked(name))
    {
        return Outcome::Unavailable(name.to_string());
    }

    let stdout = MemoryOutputPipe::new(CAPTURED_STDIO_CAPACITY);
    let stderr = MemoryOutputPipe::new(CAPTURED_STDIO_CAPACITY);
    let mut builder = WasiCtx::builder();
    random::fixed_seed(&mut builder, 0);
    builder.stdout(stdout.clone());
    builder.stderr(stderr.clone());
    let mut store = Store::new(
        engine,
        Program {
            ctx: builder.build(),
            table: ResourceTable::new(),
            ceiling: Ceiling,
        },
    );
    store.limiter(|program| &mut program.ceiling);
    store.set_fuel(fuel).expect("the eval engine consumes fuel");

    let status = match Command::instantiate_async(&mut store, &component, linker).await {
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
        Component, ComponentImportSection, ComponentTypeRef, ComponentTypeSection, InstanceType,
    };
    use wasmtime::OptLevel;

    use super::{Outcome, ProgramRunner};

    /// A component whose one import is an empty instance named `interface`.
    fn importing(interface: &str) -> Vec<u8> {
        let mut types = ComponentTypeSection::new();
        types.instance(&InstanceType::new());
        let mut imports = ComponentImportSection::new();
        imports.import(interface, ComponentTypeRef::Instance(0));
        let mut component = Component::new();
        component.section(&types).section(&imports);
        component.finish()
    }

    #[test]
    fn an_import_the_host_does_not_link_is_unavailable() {
        let outcome = ProgramRunner::new(OptLevel::None).run(&importing("acme:absent/iface"), 1);
        assert!(matches!(outcome, Outcome::Unavailable(name) if name == "acme:absent/iface"));
    }
}
