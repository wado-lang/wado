//! The runtime a native executable links: it runs the `.cwasm` `wado exe`
//! linked beside it, as `wado run` runs a program given no flags but the network
//! grant's, which `wado exe` links in too.
//!
//! The component lies in a section the linker maps read-only and executable,
//! so it runs in place: no page is ever remapped from writable to executable.

use std::ffi::{CStr, c_char, c_int};
use std::ptr::NonNull;
use std::sync::Arc;

use wado_host::exe::{net_of, run_engine};
use wado_host::net::{GrantedBy, NetPolicy};
use wado_host::options::{CliExit, DirGrants};
use wado_host::runner::{guest_state, run_loaded};
use wasmtime::component::Component;
use wasmtime::{CustomCodeMemory, Engine};

unsafe extern "C" {
    static wado_exe_component: u8;
    static wado_exe_component_len: usize;
    static wado_exe_net: u8;
    static wado_exe_net_len: usize;
}

/// Code memory the linker mapped executable for the life of the process, so
/// publishing it changes nothing, and neither does unpublishing it when the
/// component drops.
struct LinkedCode;

impl CustomCodeMemory for LinkedCode {
    fn required_alignment(&self) -> usize {
        1
    }

    fn publish_executable(&self, _ptr: *const u8, _len: usize) -> wasmtime::Result<()> {
        Ok(())
    }

    fn unpublish_executable(&self, _ptr: *const u8, _len: usize) -> wasmtime::Result<()> {
        Ok(())
    }
}

fn linked_component(engine: &Engine) -> anyhow::Result<Component> {
    // SAFETY: `wado exe` linked these symbols around a `.cwasm` it
    // precompiled for this runtime's engine, and the image lives as long as
    // the process and is never written.
    unsafe {
        let start = (&raw const wado_exe_component).cast_mut();
        let memory = NonNull::new(start)
            .expect("a linked symbol is never null")
            .cast_slice(wado_exe_component_len);
        Ok(Component::deserialize_raw(engine, memory)?)
    }
}

/// The network grant `wado exe` was given.
fn linked_net() -> NetPolicy {
    // SAFETY: `wado exe` linked these symbols around a text it wrote, and the
    // image lives as long as the process and is never written.
    let text = unsafe { std::slice::from_raw_parts(&raw const wado_exe_net, wado_exe_net_len) };
    let text = std::str::from_utf8(text).expect("`wado exe` links a grant as text");
    NetPolicy::new(net_of(text), GrantedBy::Exe)
}

/// The arguments as the C runtime passed them. musl hands a static library's
/// `std::env::args` nothing, so Unix reads `argv`; Windows' `argv` is in the
/// ANSI code page, so it reads the UTF-16 command line instead.
fn arguments(argc: c_int, argv: *const *const c_char) -> Vec<String> {
    if cfg!(windows) {
        return std::env::args_os()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
    }
    (0..usize::try_from(argc).expect("argc is never negative"))
        // SAFETY: the C runtime passes `argc` valid C strings in `argv`.
        .map(|i| unsafe { CStr::from_ptr(*argv.add(i)) })
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect()
}

async fn run(args: Vec<String>) -> Result<(), CliExit> {
    let engine = run_engine();
    let Some((entry, program_args)) = args.split_first() else {
        return Err(CliExit::error("no program name in argv"));
    };
    let state = guest_state(
        entry,
        program_args,
        &DirGrants::default().finish(),
        engine.knobs.process.clone(),
        linked_net(),
    )?;
    run_loaded(
        entry,
        &engine,
        |config| {
            config.with_custom_code_memory(Some(Arc::new(LinkedCode)));
        },
        linked_component,
        state,
        |_, _, _| Ok(()),
    )
    .await
}

/// The executable's entry, called by the C runtime. No Rust `main` runs before
/// it, so it ignores `SIGPIPE` as Rust's startup does for `wado run`: a write
/// to a closed pipe then fails rather than killing the process.
#[unsafe(no_mangle)]
pub extern "C" fn main(argc: c_int, argv: *const *const c_char) -> c_int {
    // SAFETY: no other thread runs yet, and `SIG_IGN` installs no handler code.
    #[cfg(unix)]
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
    }
    let args = arguments(argc, argv);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("a tokio runtime starts");
    match runtime.block_on(run(args)) {
        Ok(()) => 0,
        Err(exit) => {
            eprint!("{}", exit.message);
            exit.exit_code
        }
    }
}
