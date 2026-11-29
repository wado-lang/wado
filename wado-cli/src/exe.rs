//! `wado build --exe`: the component precompiled for the runtime library, put
//! in an object file of its own, and linked with that library into one native
//! executable. See [WEP: Native Executables](../../docs/wep-2026-11-29-native-executables.md).

use std::path::{Path, PathBuf};
use std::process::Command;

use object::write::{Object, StandardSection, StandardSegment, Symbol, SymbolSection};
use object::{
    Architecture, BinaryFormat, Endianness, SectionKind, SymbolFlags, SymbolKind, SymbolScope,
};
use wado_host::exe::{COMPONENT_LEN_SYMBOL, COMPONENT_SYMBOL, precompile_config};
use wado_host::options::CliExit;
use wado_host::path_search::find_program;
use wasmtime::{Engine, OptLevel};

/// Where the runtime library and the C library objects it links with lie.
/// The release `wado` will carry them; until then `WADO_RUNTIME_DIR` names a
/// directory holding `libwado_runtime.a` and musl's self-contained objects.
fn runtime_dir() -> Result<PathBuf, CliExit> {
    std::env::var_os("WADO_RUNTIME_DIR")
        .map(PathBuf::from)
        .ok_or_else(|| CliExit::error("set WADO_RUNTIME_DIR to the runtime library's directory"))
}

/// The C compiler driver that links on this host.
fn driver() -> Result<PathBuf, CliExit> {
    const DRIVER: &str = "cc";
    find_program(DRIVER).ok_or_else(|| {
        CliExit::error(format!(
            "no C compiler driver found: `{DRIVER}` is not on PATH; \
             install a C toolchain that provides it, or a compatible one"
        ))
    })
}

/// The runtime directory's files ahead of the component object, in link order.
const STARTUP: [&str; 3] = ["crt1.o", "crti.o", "crtbegin.o"];
/// The libraries linked as one group with the component object.
const LIBRARIES: [&str; 3] = ["libwado_runtime.a", "libunwind.a", "libc.a"];
/// The runtime directory's files after the group.
const SHUTDOWN: [&str; 2] = ["crtend.o", "crtn.o"];

/// What links an executable on this host, found before anything is compiled so
/// a host that cannot link says so first.
pub struct Linker {
    runtime: PathBuf,
    driver: PathBuf,
}

impl Linker {
    pub fn find() -> Result<Self, CliExit> {
        if !cfg!(all(target_os = "linux", target_arch = "x86_64")) {
            return Err(CliExit::error("`--exe` links on x86_64 Linux only so far"));
        }
        let runtime = runtime_dir()?;
        if let Some(missing) = STARTUP
            .iter()
            .chain(&LIBRARIES)
            .chain(&SHUTDOWN)
            .map(|file| runtime.join(file))
            .find(|path| !path.is_file())
        {
            return Err(CliExit::error(format!(
                "the runtime directory holds no {}",
                missing.display()
            )));
        }
        Ok(Self {
            runtime,
            driver: driver()?,
        })
    }

    /// Links `wasm`, a `wasi:cli/command` component, into the executable
    /// `output`, its machine code compiled at `opt_level`.
    pub fn link(&self, wasm: &[u8], opt_level: OptLevel, output: &Path) -> Result<(), CliExit> {
        let Self { runtime, driver } = self;
        let scratch = tempfile::tempdir()
            .map_err(|e| CliExit::error(format!("--exe: a scratch directory: {e}")))?;
        let payload = scratch.path().join("component.o");
        write_component_object(wasm, opt_level, &payload)
            .map_err(|e| CliExit::error(format!("--exe: {e:#}")))?;

        let status = Command::new(driver)
            .args(["-static", "-nostdlib", "-o"])
            .arg(output)
            .args(STARTUP.map(|o| runtime.join(o)))
            .arg("-Wl,--start-group")
            .arg(&payload)
            .args(LIBRARIES.map(|o| runtime.join(o)))
            .arg("-Wl,--end-group")
            .args(SHUTDOWN.map(|o| runtime.join(o)))
            .status()
            .map_err(|e| CliExit::error(format!("running {}: {e}", driver.display())))?;
        if !status.success() {
            return Err(CliExit::error(format!(
                "{} could not link {}",
                driver.display(),
                output.display()
            )));
        }
        Ok(())
    }
}

/// `wasm` precompiled for the runtime at `opt_level`, written to `path` as an
/// object file.
fn write_component_object(wasm: &[u8], opt_level: OptLevel, path: &Path) -> anyhow::Result<()> {
    let engine = Engine::new(&precompile_config(opt_level)?)?;
    let cwasm = engine.precompile_component(wasm)?;
    std::fs::write(path, component_object(&cwasm))?;
    Ok(())
}

/// An object file holding `cwasm` under [`COMPONENT_SYMBOL`], in a section the
/// linker maps read-only and executable, and its length under
/// [`COMPONENT_LEN_SYMBOL`].
fn component_object(cwasm: &[u8]) -> Vec<u8> {
    const PAGE: u64 = 4096;
    let mut obj = Object::new(BinaryFormat::Elf, Architecture::X86_64, Endianness::Little);
    // Without it, the linker reads the object as asking for an executable stack.
    obj.add_section(Vec::new(), b".note.GNU-stack".to_vec(), SectionKind::Other);
    let text = obj.add_section(
        obj.segment_name(StandardSegment::Text).to_vec(),
        b".text.wado_exe_component".to_vec(),
        SectionKind::Text,
    );
    let offset = obj.append_section_data(text, cwasm, PAGE);
    obj.add_symbol(Symbol {
        name: COMPONENT_SYMBOL.as_bytes().to_vec(),
        value: offset,
        size: cwasm.len() as u64,
        kind: SymbolKind::Data,
        scope: SymbolScope::Linkage,
        weak: false,
        section: SymbolSection::Section(text),
        flags: SymbolFlags::None,
    });
    let rodata = obj.section_id(StandardSection::ReadOnlyData);
    let len = obj.append_section_data(rodata, &cwasm.len().to_le_bytes(), 8);
    obj.add_symbol(Symbol {
        name: COMPONENT_LEN_SYMBOL.as_bytes().to_vec(),
        value: len,
        size: 8,
        kind: SymbolKind::Data,
        scope: SymbolScope::Linkage,
        weak: false,
        section: SymbolSection::Section(rodata),
        flags: SymbolFlags::None,
    });
    obj.write().expect("an in-memory object always writes")
}
