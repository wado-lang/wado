//! `wado lean`: the named functions of a source file, and what they call, as
//! Lean definitions over `lean/Wado/Prelude.lean`.

use std::fmt::Write as FmtWrite;
use std::fs;
use std::path::Path;

use lexopt::Arg::Value;
use wado_lsp::host::discovery::Disk;

use crate::args::{self, CliExit};
use crate::compile::{Settled, build_load, load_nearest_manifest};
use crate::compiler_host::FilesystemCompilerHost;
use crate::knobs::{CompileKnobOpt, CompileKnobs};

pub struct LeanOptions {
    pub input: String,
    pub functions: Vec<String>,
    /// `-o <file>`; `None` writes to stdout.
    pub output: Option<String>,
    /// `--world <name>`; the test world where `None`, so a module of tests
    /// alone compiles.
    pub target_world: Option<String>,
    pub knobs: CompileKnobs,
}

#[derive(Clone, Copy)]
enum Opt {
    Output,
    World,
    Help,
}

impl Opt {
    const ALL: &[Self] = &[Self::Output, Self::World, Self::Help];

    const KNOBS: &[CompileKnobOpt] = &[
        CompileKnobOpt::LogLevel,
        CompileKnobOpt::NoCache,
        CompileKnobOpt::Feature,
    ];

    fn spec(self) -> args::OptSpec {
        match self {
            Self::Output => args::OptSpec {
                long: Some("output"),
                short: Some('o'),
                value: Some("<file>"),
                desc: "Write the Lean file here instead of to stdout",
            },
            Self::World => args::OptSpec {
                long: Some("world"),
                short: None,
                value: Some("<name>"),
                desc: "Compile for this world (default: test)",
            },
            Self::Help => args::HELP_SPEC,
        }
    }
}

fn format_usage() -> String {
    let mut buf = String::new();
    writeln!(buf, "Usage: wado lean [options] <file.wado> <function>...").unwrap();
    writeln!(buf).unwrap();
    writeln!(
        buf,
        "Translate the named functions of <file.wado>, and every function they\ncall, into Lean definitions that import Wado.Prelude (lean/Wado/)."
    )
    .unwrap();
    writeln!(buf).unwrap();
    writeln!(buf, "Options:").unwrap();
    write!(
        buf,
        "{}",
        args::OptsHelp::default()
            .add(Opt::ALL, |o| o.spec())
            .add(Opt::KNOBS, |o| o.spec())
            .render()
    )
    .unwrap();
    buf
}

pub fn parse_args(mut parser: lexopt::Parser) -> Result<LeanOptions, CliExit> {
    let usage = format_usage();
    let mut values: Vec<String> = Vec::new();
    let mut output = None;
    let mut target_world = None;
    let mut knobs = CompileKnobs::default();
    while let Some(arg) = args::next_arg(&mut parser)? {
        if let Some(k) = args::match_opt(&arg, Opt::KNOBS, |k| k.spec()) {
            knobs.apply(k, &mut parser)?;
        } else if let Some(opt) = args::match_opt(&arg, Opt::ALL, |o| o.spec()) {
            match opt {
                Opt::Output => output = Some(args::require_string(&mut parser)?),
                Opt::World => target_world = Some(args::require_string(&mut parser)?),
                Opt::Help => return Err(CliExit::help(usage)),
            }
        } else if let Value(val) = arg {
            values.push(val.to_string_lossy().into_owned());
        } else {
            return Err(args::unexpected_arg(arg, &usage));
        }
    }
    let mut values = values.into_iter();
    let Some(input) = values.next() else {
        return Err(CliExit::error_with_usage("missing <file.wado>", &usage));
    };
    let functions: Vec<String> = values.collect();
    if functions.is_empty() {
        return Err(CliExit::error_with_usage(
            "name at least one function",
            &usage,
        ));
    }
    Ok(LeanOptions {
        input,
        functions,
        output,
        target_world,
        knobs,
    })
}

pub async fn run(opts: LeanOptions) -> Result<(), CliExit> {
    let path = Path::new(&opts.input);
    let source = fs::read_to_string(path)
        .map_err(|e| CliExit::error(format!("reading '{}': {e}", path.display())))?;
    let base_path = path.parent().map(Path::to_path_buf).unwrap_or_default();
    let manifest_pair = load_nearest_manifest(path, &Disk).map_err(CliExit::error)?;
    let (host, invocations) = build_load(
        path,
        &source,
        manifest_pair,
        FilesystemCompilerHost::with_log_level(base_path, opts.knobs.log_level),
        opts.knobs.no_cache,
        "lean",
        &mut Settled::default(),
    )
    .await?;
    let mut options = wado_compiler::CompilerOptions {
        target_world: Some(opts.target_world.unwrap_or_else(|| "test".to_string())),
        invocations,
        lean_roots: opts.functions,
        ..opts.knobs.compiler_options()
    };
    // The test world checks the contract of a call marked `unchecked`; the
    // translation means the build that does not, unless `-f` says otherwise.
    options
        .codegen_flags
        .insert(0, "no-contract-checks".to_string());
    // Diagnostics are already emitted by the host; signal silently on failure.
    let result = wado_compiler::dump_with_options(&source, &host, Some(&opts.input), options, None)
        .await
        .map_err(|_bail| CliExit::silent_failure(1))?;
    let text = result
        .lean
        .expect("a compile past monomorphization translated the roots")
        .map_err(CliExit::error)?;
    match opts.output {
        Some(file) => {
            fs::write(&file, text).map_err(|e| CliExit::error(format!("writing '{file}': {e}")))
        }
        None => {
            print!("{text}");
            Ok(())
        }
    }
}
