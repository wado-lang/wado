//! `wado exe`: the `wasi:cli/command` component `wado run` would run,
//! precompiled for the runtime library, put in an object file of its own, and
//! linked with that library into one native executable. See
//! [WEP: Native Executables](../../docs/wep-2026-11-29-native-executables.md).

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use lexopt::Arg::Value;
use object::write::{Object, SectionId, StandardSection, Symbol, SymbolSection};
use object::{
    Architecture, BinaryFormat, Endianness, SectionKind, SymbolFlags, SymbolKind, SymbolScope,
};
use wado_compiler::WadoHost;
use wado_host::atomic_write::write_atomic;
use wado_host::exe::{
    COMPONENT_LEN_SYMBOL, COMPONENT_SYMBOL, NET_LEN_SYMBOL, NET_SYMBOL, net_text, precompile_config,
};
use wado_host::net::NetGrant;
use wado_host::options::{CliExit, NetOpt};
use wasmtime::{Engine, OptLevel};

use crate::args;
use crate::build::{KNOBS, build_for_driver};
use crate::cache::user_cache_dir;
use crate::knobs::{
    CompileKnobs, DeveloperKnobOpt, GraphKnobOpt, GraphKnobs, HostKnobOpt, HostKnobs,
};
use crate::manifest::{self, EntryPointKind, ResolvedInput};

pub struct ExeOptions {
    input: Option<String>,
    output: Option<PathBuf>,
    knobs: CompileKnobs,
    /// What the executable may reach, which it has no option of its own for.
    net: NetGrant,
    pub host: HostKnobs,
    pub graph: GraphKnobs,
}

#[derive(Clone, Copy)]
enum Opt {
    Output,
    Help,
}

impl Opt {
    const ALL: &[Self] = &[Self::Output, Self::Help];

    const fn spec(self) -> args::OptSpec {
        match self {
            Self::Output => args::OptSpec {
                long: None,
                short: Some('o'),
                value: Some("<file>"),
                desc: "The executable to write (default: named after the package,\nor after the file given, in the current directory)",
            },
            Self::Help => args::HELP_SPEC,
        }
    }
}

fn format_usage() -> String {
    let mut buf = String::new();
    writeln!(buf, "Usage: wado exe [options] [file.wado]").unwrap();
    writeln!(buf).unwrap();
    writeln!(
        buf,
        "Link the wasi:cli/command program `wado run` would run into a native executable\n\
         for this host. Without a file, the package's command world is the program."
    )
    .unwrap();
    writeln!(buf).unwrap();
    writeln!(buf, "Options:").unwrap();
    write!(
        buf,
        "{}",
        args::OptsHelp::default()
            .add(Opt::ALL, |o| o.spec())
            .add(NetOpt::ALL, |o| o.spec())
            .add(KNOBS, |o| o.spec())
            .add(HostKnobOpt::ALL, |o| o.spec())
            .add(GraphKnobOpt::ALL, |o| o.spec())
            .add(args::ParamOpt::ALL, |o| o.spec())
            .with_developer_knobs()
            .render()
    )
    .unwrap();
    buf
}

pub fn parse_args(mut parser: lexopt::Parser) -> Result<ExeOptions, CliExit> {
    let usage = format_usage();
    let mut input: Option<String> = None;
    let mut output: Option<PathBuf> = None;
    let mut knobs = CompileKnobs::default();
    let mut net = None;
    let mut host = HostKnobs::default();
    let mut graph = GraphKnobs::default();

    while let Some(arg) = args::next_arg(&mut parser)? {
        if let Some(k) = args::match_opt(&arg, KNOBS, |k| k.spec()) {
            knobs.apply(k, &mut parser)?;
        } else if let Some(h) = args::match_opt(&arg, HostKnobOpt::ALL, |h| h.spec()) {
            host.apply(h);
        } else if let Some(d) = args::match_opt(&arg, DeveloperKnobOpt::ALL, |d| d.spec()) {
            knobs.apply_developer(d, &mut parser)?;
        } else if let Some(g) = args::match_opt(&arg, GraphKnobOpt::ALL, |g| g.spec()) {
            graph.apply(g);
        } else if let Some(p) = args::match_opt(&arg, args::ParamOpt::ALL, |p| p.spec()) {
            args::apply_param_opt(&mut knobs.params, p, &mut parser)?;
        } else if let Some(opt) = args::match_opt(&arg, NetOpt::ALL, |o| o.spec()) {
            opt.apply(&mut net, &mut parser)?;
        } else if let Some(opt) = args::match_opt(&arg, Opt::ALL, |o| o.spec()) {
            match opt {
                Opt::Output => output = Some(args::require_string(&mut parser)?.into()),
                Opt::Help => return Err(CliExit::help(usage)),
            }
        } else if let Value(val) = arg {
            args::reject_multiple_inputs(&input)?;
            input = Some(val.to_string_lossy().into_owned());
        } else {
            return Err(args::unexpected_arg(arg, &usage));
        }
    }

    if output.as_deref() == Some(Path::new("-")) {
        return Err(CliExit::error(
            "an executable is not written to stdout; `-o` takes a path",
        ));
    }
    Ok(ExeOptions {
        input,
        output,
        knobs,
        net: net.unwrap_or_default(),
        host,
        graph,
    })
}

pub async fn run(opts: ExeOptions) -> Result<(), CliExit> {
    let kind = EntryPointKind::Command;
    let linker = Linker::find()?;
    let resolved = manifest::resolve_input_with_project(opts.input, kind, &format_usage())?;
    let output = match opts.output {
        Some(output) => output,
        None => named_after_program(&resolved, Path::new("."))?,
    };
    let opt_level = opts.knobs.opt_level.to_wasmtime();
    let wasm = Box::pin(build_for_driver(
        &resolved.entry,
        kind,
        opts.knobs,
        WadoHost::Runtime,
    ))
    .await?;
    linker.link(&wasm, opt_level, &opts.net, &output)
}

/// The executable named after the program, to go in `dir`: after the package
/// when its manifest named the entry, else after the file, its `.wado`
/// dropped. A file without `.wado` names none, since the executable would
/// replace the source.
fn named_after_program(resolved: &ResolvedInput, dir: &Path) -> Result<PathBuf, CliExit> {
    let name = match &resolved.project {
        Some(project) => project.manifest.package.as_ref().map(|p| p.name.as_str()),
        None => Path::new(&resolved.entry)
            .file_name()
            .and_then(|name| name.to_str()?.strip_suffix(".wado"))
            .filter(|stem| !stem.is_empty()),
    };
    let Some(name) = name else {
        return Err(CliExit::error(format!(
            "`{}` gives the executable no name; name it with `-o`",
            resolved.entry
        )));
    };
    let output = PathBuf::from(format!("{name}{}", std::env::consts::EXE_SUFFIX));
    if dir.join(&output).is_dir() {
        return Err(CliExit::error(format!(
            "`{}` is a directory; name the executable with `-o`",
            output.display()
        )));
    }
    Ok(output)
}

/// The hosts `wado exe` links on.
const SUPPORTED: bool = cfg!(any(
    all(
        any(target_os = "linux", target_os = "macos"),
        any(target_arch = "x86_64", target_arch = "aarch64"),
    ),
    all(target_os = "windows", target_arch = "x86_64"),
));

const RUNTIME_LIB: &str = if cfg!(windows) {
    "wado_runtime.lib"
} else {
    "libwado_runtime.a"
};

/// The runtime directory's list of the native libraries the runtime library
/// needs, as `rustc --print native-static-libs` reports them.
const NATIVE_LIBS: &str = "native-static-libs.txt";

/// musl's objects ahead of the rest, in link order. Linux links with
/// `-nostdlib`, so the runtime directory carries them.
const MUSL_STARTUP: [&str; 3] = ["crt1.o", "crti.o", "crtbegin.o"];
/// musl's objects after the rest.
const MUSL_SHUTDOWN: [&str; 2] = ["crtend.o", "crtn.o"];

/// The runtime directory a release `wado` carries, which `build.rs` embeds.
mod embedded {
    include!(concat!(env!("OUT_DIR"), "/exe_runtime.rs"));
}

/// Where the runtime library and the files it links with lie: a directory
/// holding the library, its [`NATIVE_LIBS`], and on Linux musl's objects and
/// the archives that list names. `WADO_RUNTIME_DIR` names one; otherwise the
/// embedded one is written once into the user cache, keyed by its content.
fn runtime_dir() -> Result<PathBuf, CliExit> {
    if let Some(dir) = std::env::var_os("WADO_RUNTIME_DIR") {
        return Ok(PathBuf::from(dir));
    }
    if embedded::FILES.is_empty() {
        return Err(CliExit::error(
            "this `wado` carries no runtime library: set WADO_RUNTIME_DIR to the runtime library's directory",
        ));
    }
    let dir = user_cache_dir()
        .ok_or_else(|| {
            CliExit::error("no cache directory to write the runtime library into: set HOME")
        })?
        .join("exe-runtime")
        .join(embedded::DIGEST);
    for (name, bytes) in embedded::FILES {
        let path = dir.join(name);
        if !path.is_file() {
            write_atomic(&path, bytes)
                .map_err(|e| CliExit::error(format!("writing {}: {e}", path.display())))?;
        }
    }
    Ok(dir)
}

#[cfg(not(windows))]
type Driver = PathBuf;
#[cfg(windows)]
type Driver = cc::Tool;

/// The linker driver on this host: `cc`, or MSVC's `link.exe` from the Visual
/// Studio installation, which an ordinary shell has no `PATH` to.
fn driver() -> Result<Driver, CliExit> {
    #[cfg(not(windows))]
    let (found, missing) = (
        wado_host::path_search::find_program("cc"),
        "`cc` is not on PATH",
    );
    #[cfg(windows)]
    let (found, missing) = (
        cc::windows_registry::find_tool(&wado_host::exe::runtime_triple(), "link.exe"),
        "no Visual Studio installation holds `link.exe`",
    );
    found.ok_or_else(|| {
        CliExit::error(format!(
            "no linker found: {missing}; install a C toolchain that provides it, \
             or a compatible one"
        ))
    })
}

/// What links an executable on this host, found before anything is compiled so
/// a host that cannot link says so first.
struct Linker {
    runtime: PathBuf,
    native_libs: Vec<String>,
    driver: Driver,
}

impl Linker {
    fn find() -> Result<Self, CliExit> {
        if !SUPPORTED {
            return Err(CliExit::error(format!(
                "`wado exe` does not link on {} {} yet",
                std::env::consts::ARCH,
                std::env::consts::OS
            )));
        }
        let runtime = runtime_dir()?;
        let list = runtime.join(NATIVE_LIBS);
        let native_libs: Vec<_> = std::fs::read_to_string(&list)
            .map_err(|e| CliExit::error(format!("reading {}: {e}", list.display())))?
            .split_whitespace()
            .map(str::to_owned)
            .collect();
        // Linux searches the runtime directory for each `-l` library, and
        // would fall back to the host's own C library past it.
        let musl = MUSL_STARTUP
            .iter()
            .chain(&MUSL_SHUTDOWN)
            .map(|file| (*file).to_owned())
            .chain(
                native_libs
                    .iter()
                    .filter_map(|arg| arg.strip_prefix("-l"))
                    .map(|name| format!("lib{name}.a")),
            )
            .filter(|_| cfg!(target_os = "linux"));
        if let Some(missing) = std::iter::once(RUNTIME_LIB.to_owned())
            .chain(musl)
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
            native_libs,
            driver: driver()?,
        })
    }

    /// Links `wasm`, a `wasi:cli/command` component, into the executable
    /// `output`, its machine code compiled at `opt_level`, to reach `net`.
    fn link(
        &self,
        wasm: &[u8],
        opt_level: OptLevel,
        net: &NetGrant,
        output: &Path,
    ) -> Result<(), CliExit> {
        let scratch = tempfile::tempdir()
            .map_err(|e| CliExit::error(format!("creating a scratch directory: {e}")))?;
        // `link.exe` reads a file as an object by its extension.
        let payload = scratch.path().join(if cfg!(windows) {
            "component.obj"
        } else {
            "component.o"
        });
        write_program_object(wasm, opt_level, net, &payload)
            .map_err(|e| CliExit::error(format!("{e:#}")))?;

        let mut command = self.command(&payload, output);
        let status = command
            .status()
            .map_err(|e| CliExit::error(format!("running {command:?}: {e}")))?;
        if !status.success() {
            return Err(CliExit::error(format!(
                "the linker could not link {}",
                output.display()
            )));
        }
        Ok(())
    }

    /// On Linux the driver links statically and takes musl from the runtime
    /// directory rather than the host's C library, which may be another one.
    #[cfg(target_os = "linux")]
    fn command(&self, payload: &Path, output: &Path) -> Command {
        let runtime = &self.runtime;
        let mut command = Command::new(&self.driver);
        command
            .args(["-static", "-nostdlib", "-o"])
            .arg(output)
            .args(MUSL_STARTUP.map(|o| runtime.join(o)))
            .arg("-Wl,--start-group")
            .arg(payload)
            .arg(runtime.join(RUNTIME_LIB))
            .arg("-L")
            .arg(runtime)
            .args(&self.native_libs)
            .arg("-Wl,--end-group")
            .args(MUSL_SHUTDOWN.map(|o| runtime.join(o)));
        command
    }

    /// On macOS `libSystem` cannot link statically, and the driver supplies it.
    #[cfg(target_os = "macos")]
    fn command(&self, payload: &Path, output: &Path) -> Command {
        let mut command = Command::new(&self.driver);
        command
            .arg("-o")
            .arg(output)
            .arg(payload)
            .arg(self.runtime.join(RUNTIME_LIB))
            .args(&self.native_libs);
        command
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    fn command(&self, _payload: &Path, _output: &Path) -> Command {
        unreachable!("`Linker::find` refuses a host `SUPPORTED` leaves out")
    }

    #[cfg(windows)]
    fn command(&self, payload: &Path, output: &Path) -> Command {
        let mut command = self.driver.to_command();
        command
            .args(["/NOLOGO", "/SUBSYSTEM:CONSOLE"])
            .arg(format!("/OUT:{}", output.display()))
            .arg(payload)
            .arg(self.runtime.join(RUNTIME_LIB))
            .args(&self.native_libs);
        command
    }
}

/// `wasm` precompiled for the runtime at `opt_level`, and the grant of `net`,
/// written to `path` as an object file.
fn write_program_object(
    wasm: &[u8],
    opt_level: OptLevel,
    net: &NetGrant,
    path: &Path,
) -> anyhow::Result<()> {
    let engine = Engine::new(&precompile_config(opt_level)?)?;
    let cwasm = engine.precompile_component(wasm)?;
    std::fs::write(path, program_object(&cwasm, &net_text(net)))?;
    Ok(())
}

/// An object file for this host holding `cwasm` under [`COMPONENT_SYMBOL`], in
/// a page-aligned section the linker maps read-only and executable, `net` under
/// [`NET_SYMBOL`] as plain data, and the length of each under
/// [`COMPONENT_LEN_SYMBOL`] and [`NET_LEN_SYMBOL`]. [`Linker::find`] has refused
/// a host [`SUPPORTED`] leaves out.
fn program_object(cwasm: &[u8], net: &str) -> Vec<u8> {
    let architecture = if cfg!(target_arch = "aarch64") {
        Architecture::Aarch64
    } else {
        Architecture::X86_64
    };
    let (format, segment, section, page): (_, &[u8], &[u8], u64) = if cfg!(target_os = "macos") {
        // Apple's arm64 pages are 16 KiB.
        (BinaryFormat::MachO, b"__TEXT", b"__wado_exe", 16384)
    } else if cfg!(windows) {
        // The linker merges a `$` suffix into `.text`.
        (BinaryFormat::Coff, b"", b".text$wado_exe", 4096)
    } else {
        (BinaryFormat::Elf, b"", b".text.wado_exe_component", 4096)
    };
    let mut obj = Object::new(format, architecture, Endianness::Little);
    if format == BinaryFormat::MachO {
        obj.set_macho_build_version(macho_build_version(architecture));
    }
    if format == BinaryFormat::Elf {
        // Without it, the linker reads the object as asking for an executable
        // stack.
        obj.add_section(Vec::new(), b".note.GNU-stack".to_vec(), SectionKind::Other);
    }
    let text = obj.add_section(segment.to_vec(), section.to_vec(), SectionKind::Text);
    add_data(&mut obj, text, COMPONENT_SYMBOL, cwasm, page);
    let rodata = obj.section_id(StandardSection::ReadOnlyData);
    add_data(&mut obj, rodata, NET_SYMBOL, net.as_bytes(), 1);
    for (symbol, len) in [
        (COMPONENT_LEN_SYMBOL, cwasm.len()),
        (NET_LEN_SYMBOL, net.len()),
    ] {
        add_data(&mut obj, rodata, symbol, &len.to_le_bytes(), 8);
    }
    obj.write().expect("an in-memory object always writes")
}

/// Add `data` to `section` under `symbol`, aligned to `align`.
fn add_data(obj: &mut Object, section: SectionId, symbol: &str, data: &[u8], align: u64) {
    let value = obj.append_section_data(section, data, align);
    obj.add_symbol(Symbol {
        name: symbol.as_bytes().to_vec(),
        value,
        size: data.len() as u64,
        kind: SymbolKind::Data,
        scope: SymbolScope::Linkage,
        weak: false,
        section: SymbolSection::Section(section),
        flags: SymbolFlags::None,
    });
}

/// The macOS the object asks for: the oldest Rust's target for the
/// architecture supports, which the runtime library was built for.
fn macho_build_version(architecture: Architecture) -> object::write::MachOBuildVersion {
    use object::macho::{PLATFORM_MACOS, Version};
    let mut version = object::write::MachOBuildVersion::default();
    version.platform = PLATFORM_MACOS;
    version.minos = if architecture == Architecture::Aarch64 {
        Version::new(11, 0, 0)
    } else {
        Version::new(10, 12, 0)
    };
    version
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::named_after_program;
    use crate::manifest::{EntryPointKind, resolve_input_with_project};

    fn default_output(input: &str, dir: &Path) -> Result<PathBuf, String> {
        let resolved =
            resolve_input_with_project(Some(input.into()), EntryPointKind::Command, "").unwrap();
        named_after_program(&resolved, dir).map_err(|e| format!("{e:?}"))
    }

    fn exe(name: &str) -> PathBuf {
        PathBuf::from(format!("{name}{}", std::env::consts::EXE_SUFFIX))
    }

    /// A package named `app` in `<tmp>/<dir>`.
    fn package_in(tmp: &Path, dir: &str) -> String {
        let root = tmp.join(dir);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join("wado.toml"),
            "[package]\nnamespace = \"acme\"\nname = \"app\"\nversion = \"0.1.0\"\n\n\
             [world]\n\"wasi:cli/command\" = \"src/main.wado\"\n",
        )
        .unwrap();
        root.to_string_lossy().into_owned()
    }

    #[test]
    fn a_file_names_the_executable_after_itself_without_wado() {
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(default_output("a/hello.wado", tmp.path()), Ok(exe("hello")));
        assert_eq!(
            default_output("tool.v2.wado", tmp.path()),
            Ok(exe("tool.v2"))
        );
    }

    #[test]
    fn a_package_names_the_executable_after_itself() {
        let tmp = tempfile::tempdir().unwrap();
        let package = package_in(tmp.path(), "pkg");
        assert_eq!(default_output(&package, tmp.path()), Ok(exe("app")));
    }

    #[test]
    fn a_file_without_wado_names_no_executable() {
        let tmp = tempfile::tempdir().unwrap();
        for input in ["mytool", "app.wado.bak", ""] {
            assert!(default_output(input, tmp.path()).is_err(), "{input:?}");
        }
    }

    #[test]
    fn an_executable_never_replaces_a_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let package = package_in(tmp.path(), "pkg");
        std::fs::create_dir(tmp.path().join(exe("app"))).unwrap();
        assert!(default_output(&package, tmp.path()).is_err());
    }
}
