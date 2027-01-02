use std::fmt::Write as _;
use std::sync::Arc;

use wado_host::options::CliExit;
use wado_host::runner::{self, CompileOpt, OwnOption, Parsed, RunEngine, run_options_help};
use wado_manifest::DevDependencies;

use crate::args;
use crate::build::build_for_driver;
use crate::eval_host::{Caller, EvalHost, EvalSession};
use crate::knobs::{CompileKnobs, GraphKnobs, HostKnobs, RuntimeKnobs};
use crate::manifest;
use crate::runtime::{self, ProfileMode, WasiState};

pub struct RunOptions {
    pub input: String,
    pub knobs: CompileKnobs,
    pub host: HostKnobs,
    pub graph: GraphKnobs,
    pub profile: ProfileMode,
    pub gc_log: bool,
    /// `(host_path, guest_path)` pairs from `--dir host[::guest]`.
    pub preopened_dirs: Vec<(String, String)>,
    /// The guest's arguments, which `get-arguments` answers after the program name.
    pub program_args: Vec<String>,
    pub runtime: RuntimeKnobs,
}

fn format_usage() -> String {
    let mut buf = String::new();
    writeln!(buf, "Usage: wado run [options] <file.wado>").unwrap();
    writeln!(buf).unwrap();
    writeln!(
        buf,
        "Compile and run a Wado CLI program (wasi:cli/command world)."
    )
    .unwrap();
    writeln!(buf).unwrap();
    writeln!(buf, "Options:").unwrap();
    write!(buf, "{}", run_options_help(&[])).unwrap();
    writeln!(buf).unwrap();
    writeln!(
        buf,
        "By default, the current directory is preopened as '.' for WASI filesystem access."
    )
    .unwrap();
    writeln!(buf).unwrap();
    writeln!(buf, "Profiling examples:").unwrap();
    writeln!(buf, "  wado run --profile guest prog.wado").unwrap();
    writeln!(
        buf,
        "    => writes profile.json, view at https://profiler.firefox.com/"
    )
    .unwrap();
    writeln!(buf).unwrap();
    writeln!(buf, "  wado run --profile guest,output.json,5 prog.wado").unwrap();
    writeln!(buf, "    => custom output path and 5ms sampling interval").unwrap();
    writeln!(buf).unwrap();
    writeln!(
        buf,
        "  perf record -k mono wado run --profile jitdump prog.wado"
    )
    .unwrap();
    writeln!(
        buf,
        "  perf inject --jit --input perf.data --output perf.jit.data"
    )
    .unwrap();
    writeln!(buf, "  perf report --input perf.jit.data").unwrap();
    buf
}

pub fn parse_args(parser: lexopt::Parser) -> Result<RunOptions, CliExit> {
    parse_runner(parser, &format_usage(), |input, usage| {
        manifest::resolve_input(input, manifest::EntryPointKind::Command, usage)
    })
}

/// The options of a subcommand that runs a CLI program as `wado run` does,
/// `usage` its help and `input` what makes its input of the one it was given.
pub(crate) fn parse_runner(
    mut parser: lexopt::Parser,
    usage: &str,
    input: impl FnOnce(Option<String>, &str) -> Result<String, CliExit>,
) -> Result<RunOptions, CliExit> {
    let mut knobs = CompileKnobs::compile_and_run();
    let mut host = HostKnobs::default();
    let mut graph = GraphKnobs::default();

    let parsed = runner::parse_run_command(
        &mut parser,
        usage,
        |opt, parser| match opt {
            CompileOpt::Knob(knob) => knobs.apply(knob, parser),
            CompileOpt::Param(param) => args::apply_param_opt(&mut knobs.params, param, parser),
            CompileOpt::Developer(knob) => knobs.apply_developer(knob, parser),
            CompileOpt::Host(knob) => {
                host.apply(knob);
                Ok(())
            }
            CompileOpt::Graph(knob) => {
                graph.apply(knob);
                Ok(())
            }
        },
        |_, _| Ok(OwnOption::Unknown),
    )?;
    let Parsed::Run(command) = parsed else {
        return Err(CliExit::help(usage.to_owned()));
    };

    Ok(RunOptions {
        input: input(command.input, usage)?,
        knobs,
        host,
        graph,
        profile: command.profile,
        gc_log: command.gc_log,
        preopened_dirs: command.preopened_dirs,
        program_args: command.program_args,
        runtime: command.runtime,
    })
}

pub async fn run(opts: RunOptions) -> Result<(), CliExit> {
    // `run` is a driver on the build tier (like `cargo run`): a project's
    // declared entry builds the cli/command world through the shared build core
    // (metadata embedded, written to build/), then executes it; any other file
    // stays on the in-memory compile primitive.
    let wasm = Box::pin(build_for_driver(
        &opts.input,
        manifest::EntryPointKind::Command,
        opts.knobs.clone(),
        wado_compiler::WadoHost::Toolchain,
    ))
    .await?;
    let caller = Caller::of_entry(&opts.input, DevDependencies::Excluded);
    execute(&opts, &wasm, caller).await
}

/// Run the `wasi:cli/command` component `wasm` under `opts`, built for
/// `caller`, as a program it evaluates is built too.
pub(crate) async fn execute(opts: &RunOptions, wasm: &[u8], caller: Caller) -> Result<(), CliExit> {
    let opt_level = opts.knobs.opt_level.to_wasmtime();
    let eval_host = Arc::new(EvalHost::for_programs(&opts.knobs));
    let guest = runner::guest_state(
        &opts.input,
        &opts.program_args,
        &opts.preopened_dirs,
        opts.runtime.process.clone(),
        opts.runtime.net_policy(),
    )?;
    let engine = RunEngine {
        opt_level,
        profile: &opts.profile,
        gc_log: opts.gc_log,
        knobs: &opts.runtime,
    };
    let state = WasiState::with_eval(guest, EvalSession::for_program(eval_host, caller));
    runner::run("wado", wasm, &engine, state, |_, _, linker| {
        runtime::link_eval(linker)
    })
    .await
}
