//! `wado lean`: the named functions of a source file, and what they call, as
//! Lean definitions over `lean/Wado/Prelude.lean`.

use std::fmt::Write as FmtWrite;
use std::fs;
use std::path::Path;

use lexopt::Arg::Value;
use wado_lsp::host::discovery::Disk;

use crate::args::{self, CliExit};
use crate::compile::{Settled, entry_name, load_nearest_manifest, load_source};
use crate::knobs::{CompileKnobOpt, CompileKnobs, DeveloperKnobOpt, GraphKnobOpt, GraphKnobs};

pub struct LeanOptions {
    pub input: String,
    pub functions: Vec<String>,
    /// `--tests`: the entry module's test blocks are roots too.
    pub tests: bool,
    /// `-o <file>`; `None` writes to stdout.
    pub output: Option<String>,
    /// `--world <name>`; the test world where `None`, so a module of tests
    /// alone compiles.
    pub target_world: Option<String>,
    pub knobs: CompileKnobs,
    pub graph: GraphKnobs,
}

#[derive(Clone, Copy)]
enum Opt {
    Output,
    World,
    Tests,
    Help,
}

impl Opt {
    const ALL: &[Self] = &[Self::Output, Self::World, Self::Tests, Self::Help];

    const KNOBS: &[CompileKnobOpt] = &[
        CompileKnobOpt::LogLevel,
        CompileKnobOpt::NoCache,
        CompileKnobOpt::MaxGeneratorRounds,
        CompileKnobOpt::Feature,
        CompileKnobOpt::Allocator,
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
            Self::Tests => args::OptSpec {
                long: Some("tests"),
                short: None,
                value: None,
                desc: "Also translate every test block but a #[TODO] one, each with a #guard on how it ends",
            },
            Self::Help => args::HELP_SPEC,
        }
    }
}

fn format_usage() -> String {
    let mut buf = String::new();
    writeln!(
        buf,
        "Usage: wado lean [options] <file.wado> <function>...\n       wado lean [options] --tests <file.wado> [<function>...]"
    )
    .unwrap();
    writeln!(buf).unwrap();
    writeln!(
        buf,
        "Translate the named functions of <file.wado>, and every function they\ncall, into Lean definitions that import Wado.Prelude and Wado.StepAttr\n(lean/Wado/). The allocator translated is freelist, whatever the world,\nunless --allocator names another."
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
            .add(GraphKnobOpt::ALL, |o| o.spec())
            .with_developer_knobs()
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
    let mut tests = false;
    let mut knobs = CompileKnobs::default();
    let mut graph = GraphKnobs::default();
    while let Some(arg) = args::next_arg(&mut parser)? {
        if let Some(k) = args::match_opt(&arg, Opt::KNOBS, |k| k.spec()) {
            knobs.apply(k, &mut parser)?;
        } else if let Some(d) = args::match_opt(&arg, DeveloperKnobOpt::ALL, |d| d.spec()) {
            knobs.apply_developer(d, &mut parser)?;
        } else if let Some(g) = args::match_opt(&arg, GraphKnobOpt::ALL, |g| g.spec()) {
            graph.apply(g);
        } else if let Some(opt) = args::match_opt(&arg, Opt::ALL, |o| o.spec()) {
            match opt {
                Opt::Output => output = Some(args::require_string(&mut parser)?),
                Opt::World => target_world = Some(args::require_string(&mut parser)?),
                Opt::Tests => tests = true,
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
    if functions.is_empty() && !tests {
        return Err(CliExit::error_with_usage(
            "name at least one function, or give --tests",
            &usage,
        ));
    }
    Ok(LeanOptions {
        input,
        functions,
        tests,
        output,
        target_world,
        knobs,
        graph,
    })
}

pub async fn run(opts: LeanOptions) -> Result<(), CliExit> {
    let path = Path::new(&opts.input);
    let manifest_pair = load_nearest_manifest(path, &Disk).map_err(CliExit::error)?;
    let (source, host, invocations) = load_source(
        path,
        manifest_pair,
        &opts.knobs,
        "lean",
        &mut Settled::default(),
    )
    .await?;
    let knobs = opts.knobs.compiler_options();
    let mut options = wado_compiler::CompilerOptions {
        target_world: Some(opts.target_world.unwrap_or_else(|| "test".to_string())),
        invocations,
        lean_roots: opts.functions,
        lean_tests: opts.tests,
        // The test world would pick the debug allocator; the translation
        // means the build that ships unless `--allocator` says otherwise.
        allocator: Some(
            knobs
                .allocator
                .clone()
                .unwrap_or_else(|| "freelist".to_string()),
        ),
        ..knobs
    };
    // The test world checks the contract of a call marked `vouched`; the
    // translation means the build that does not, unless `-f` says otherwise.
    options
        .codegen_flags
        .insert(0, "no-contract-checks".to_string());
    // Diagnostics are already emitted by the host; signal silently on failure.
    let entry = entry_name(path).map_err(CliExit::error)?;
    let result = wado_compiler::dump_with_options(&source, &host, entry, options, None)
        .await
        .map_err(|_bail| CliExit::silent_failure(1))?;
    // A compile that stopped before monomorphization, or rejected the program
    // after it, has reported why.
    if result.rejected {
        return Err(CliExit::silent_failure(1));
    }
    let text = result
        .lean
        .ok_or(CliExit::silent_failure(1))?
        .map_err(CliExit::error)?;
    if let Some(file) = opts.output {
        let written = Path::new(&file)
            .parent()
            .map_or(Ok(()), fs::create_dir_all)
            .and_then(|()| fs::write(&file, text));
        written.map_err(|e| CliExit::error(format!("writing '{file}': {e}")))
    } else {
        print!("{text}");
        Ok(())
    }
}
