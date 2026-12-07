//! `wado wit` — emit the WIT text for a Wado program's component contract.
//!
//! Renders WIT from the subset one compile retains
//! (`CompileResult::wit_emit_snapshot`) plus its world surface, so the text
//! matches what `wado compile` embeds (issue #1654). See WEP
//! `wep-2026-05-02-wit-interoperability.md`.

use std::fs;
use std::path::{Path, PathBuf};

use lexopt::Arg::Value;
use wado_compiler::CompilerOptions;
use wado_compiler::wit_emit::{self, WitEmitOptions, WitEmitSnapshot, WitScope};
use wado_lsp::host::discovery::Disk;

use crate::args::{self, CliExit, OptSpec};
use crate::compile::{
    attach_manifest_and_component_deps, load_nearest_manifest, maybe_run_pipeline,
};
use crate::compiler_host::FilesystemCompilerHost;
use crate::dep_component::Acquisition;
use crate::knobs::{GraphKnobOpt, GraphKnobs};
use crate::manifest::{self, EntryPointKind};
use wado_compiler::world_registry::WorldSurface;

const DEFAULT_WORLD: &str = "wasi:cli/command";

pub struct WitOptions {
    pub input: Option<String>,
    pub scope: WitScope,
    pub world: Option<String>,
    pub lib: bool,
    pub output: Option<String>,
    pub graph: GraphKnobs,
}

#[derive(Clone, Copy)]
enum Opt {
    Scope,
    World,
    Lib,
    Output,
    Help,
}

impl Opt {
    const ALL: &[Self] = &[
        Self::Scope,
        Self::World,
        Self::Lib,
        Self::Output,
        Self::Help,
    ];

    const fn spec(self) -> OptSpec {
        match self {
            Self::Scope => OptSpec {
                long: Some("scope"),
                short: None,
                value: Some("<full|local>"),
                desc: "Inlining scope for referenced interfaces (default: full)",
            },
            Self::World => args::WORLD_SPEC,
            Self::Lib => OptSpec {
                long: Some("lib"),
                short: None,
                value: None,
                desc: "Emit the library world (from [package].lib); excludes --world",
            },
            Self::Output => OptSpec {
                long: Some("output"),
                short: Some('o'),
                value: Some("<file>"),
                desc: "Write WIT to a file instead of stdout",
            },
            Self::Help => args::HELP_SPEC,
        }
    }
}

fn format_usage() -> String {
    use std::fmt::Write as _;
    let mut buf = String::new();
    writeln!(buf, "Usage: wado wit [options] [file.wado | dir]").unwrap();
    writeln!(buf).unwrap();
    writeln!(buf, "Options:").unwrap();
    write!(
        buf,
        "{}",
        args::OptsHelp::default()
            .add(Opt::ALL, |o| o.spec())
            .add(GraphKnobOpt::ALL, |o| o.spec())
            .render()
    )
    .unwrap();
    buf
}

pub fn parse_args(mut parser: lexopt::Parser) -> Result<WitOptions, CliExit> {
    let usage = format_usage();
    let mut inputs: Vec<String> = Vec::new();
    let mut scope = WitScope::Full;
    let mut world: Option<String> = None;
    let mut lib = false;
    let mut output: Option<String> = None;
    let mut graph = GraphKnobs::default();

    while let Some(arg) = args::next_arg(&mut parser)? {
        if let Some(g) = args::match_opt(&arg, GraphKnobOpt::ALL, |g| g.spec()) {
            graph.apply(g);
        } else if let Some(opt) = args::match_opt(&arg, Opt::ALL, |o| o.spec()) {
            match opt {
                Opt::Scope => {
                    let value = args::require_string(&mut parser)?;
                    scope = match value.as_str() {
                        "full" => WitScope::Full,
                        "local" => WitScope::Local,
                        other => {
                            return Err(CliExit::error(format!(
                                "unknown --scope value '{other}' (expected 'full' or 'local')"
                            )));
                        }
                    };
                }
                Opt::World => world = Some(args::require_string(&mut parser)?),
                Opt::Lib => lib = true,
                Opt::Output => output = Some(args::require_string(&mut parser)?),
                Opt::Help => return Err(CliExit::help(usage)),
            }
        } else if let Value(val) = arg {
            inputs.push(val.to_string_lossy().into_owned());
        } else {
            return Err(args::unexpected_arg(arg, &usage));
        }
    }

    if lib && world.is_some() {
        return Err(CliExit::error_with_usage(
            "`--lib` and `--world` are mutually exclusive",
            &usage,
        ));
    }
    if inputs.len() > 1 {
        return Err(CliExit::error_with_usage(
            "wado wit takes a single file or directory",
            &usage,
        ));
    }

    Ok(WitOptions {
        input: inputs.into_iter().next(),
        scope,
        world,
        lib,
        output,
        graph,
    })
}

pub async fn run(opts: WitOptions) -> Result<(), CliExit> {
    let usage = format_usage();
    let scope = opts.scope;
    let (snapshot, surface) = if opts.lib {
        lib_snapshot_and_surface(opts.input, &usage).await?
    } else {
        world_snapshot_and_surface(opts.input, opts.world, &usage).await?
    };

    let text = wit_emit::emit_wit_text_from(snapshot.input(), &WitEmitOptions { scope }, &surface)
        .map_err(|e| CliExit::error(format!("wado wit: {e}")))?;

    match opts.output {
        Some(file) => {
            fs::write(&file, &text)
                .map_err(|e| CliExit::error(format!("writing '{file}': {e}")))?;
        }
        None => print!("{text}"),
    }
    Ok(())
}

/// Compile `input` against a fixed WASI world (or the default), returning its
/// WIT subset and world surface.
async fn world_snapshot_and_surface(
    input: Option<String>,
    world: Option<String>,
    usage: &str,
) -> Result<(WitEmitSnapshot, WorldSurface), CliExit> {
    let input = manifest::resolve_input(input, EntryPointKind::Command, usage)?;
    let path = Path::new(&input);
    let source = fs::read_to_string(path)
        .map_err(|e| CliExit::error(format!("reading '{}': {e}", path.display())))?;
    let base_path = path.parent().map(Path::to_path_buf).unwrap_or_default();

    let manifest_pair = load_nearest_manifest(path, &Disk).map_err(CliExit::error)?;
    let interface_name = default_interface_name(&input, manifest_pair.as_ref());
    let host = analysis_host(&base_path, manifest_pair.as_ref()).await?;
    let invocations = run_generators(path, &host, manifest_pair).await?;

    let world_fq = world.clone().unwrap_or_else(|| DEFAULT_WORLD.to_string());
    let contract = wit_emit::wit_contract(Some(&world_fq), None, Some(&interface_name));
    let options = CompilerOptions {
        opt_level: wado_compiler::OptLevel::O2,
        target_world: world,
        invocations,
        retain_wir: true,
        unused_diagnostics: false,
        embed_wit_contract: Some(contract),
        ..Default::default()
    };
    compile_wit_snapshot(&source, &host, &input, options).await
}

/// The analysis host seeded with the same dependency index the main compile
/// uses.
async fn analysis_host(
    base_path: &Path,
    project: Option<&manifest::ProjectManifest>,
) -> Result<FilesystemCompilerHost, CliExit> {
    attach_manifest_and_component_deps(
        FilesystemCompilerHost::new(base_path.to_path_buf()),
        project,
        base_path,
        Acquisition::Build,
    )
    .await
    .map_err(CliExit::error)
}

async fn run_generators(
    entry_file: &Path,
    host: &FilesystemCompilerHost,
    manifest_pair: Option<manifest::ProjectManifest>,
) -> Result<wado_compiler::kiln::InvocationIndex, CliExit> {
    maybe_run_pipeline(entry_file, host, false, manifest_pair)
        .await
        .map(|outcome| outcome.invocations)
        .map_err(|e| CliExit::error(format!("wado wit: running kiln generators: {e}")))
}

/// Compile the `[package].lib` entry for the synthesized library world (the
/// anonymous `root`), returning its WIT subset and world surface.
async fn lib_snapshot_and_surface(
    input: Option<String>,
    usage: &str,
) -> Result<(WitEmitSnapshot, WorldSurface), CliExit> {
    let (project, target) = manifest::resolve_lib_project(input, usage)?;

    let entry_str = target.entry.to_string_lossy().into_owned();
    let source = fs::read_to_string(&target.entry)
        .map_err(|e| CliExit::error(format!("reading '{}': {e}", target.entry.display())))?;
    let base_path = target
        .entry
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_default();

    let host = analysis_host(&base_path, Some(&project)).await?;
    let invocations = run_generators(&target.entry, &host, Some(project)).await?;

    let contract = wit_emit::wit_contract(None, Some(&target.interface_fq), None);
    // Same `--lib` world as `wado build --lib`, so the import set and subset
    // match what that build embeds.
    let options = CompilerOptions {
        opt_level: wado_compiler::OptLevel::O2,
        lib_world: Some(target.interface_fq.clone()),
        invocations,
        retain_wir: true,
        unused_diagnostics: false,
        embed_wit_contract: Some(contract),
        ..Default::default()
    };
    compile_wit_snapshot(&source, &host, &entry_str, options).await
}

/// Run the compile and pull out the retained WIT subset and world surface.
async fn compile_wit_snapshot(
    source: &str,
    host: &FilesystemCompilerHost,
    input: &str,
    options: CompilerOptions,
) -> Result<(WitEmitSnapshot, WorldSurface), CliExit> {
    let result = wado_compiler::compile_with_options(source, host, Some(input), options)
        .await
        // Diagnostics are already on the loud host; exit quietly.
        .map_err(|_| CliExit::silent_failure(1))?;
    // Unreachable while `embed_wit_contract` is set; surface it loudly rather
    // than a silent exit-1 if that invariant ever breaks.
    let snapshot = result.wit_emit_snapshot.ok_or_else(|| {
        CliExit::error(
            "wado wit: compiler did not retain the WIT subset (internal error)".to_string(),
        )
    })?;
    Ok((snapshot, wir_surface(result.wir_package)))
}

/// The world surface of a compiled WIR plan, empty when absent.
fn wir_surface(wir_package: Option<wado_compiler::wir::WirPackage>) -> WorldSurface {
    wir_package.map(|pkg| pkg.world_surface).unwrap_or_default()
}

/// The default interface name: `[package].name` of the `project` governing
/// `input`, otherwise the entry file stem.
pub(crate) fn default_interface_name(
    input: &str,
    project: Option<&manifest::ProjectManifest>,
) -> String {
    if let Some(package) = project.and_then(|p| p.manifest.package.as_ref()) {
        return package.name.clone();
    }
    PathBuf::from(input)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "root".to_string())
}
