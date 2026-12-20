//! `wado edit`: edits to source that follow what the source means, not its
//! text. Each feature prints what it would change and writes it only with
//! `--apply`.

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use lexopt::Arg::Value;
use wado_lsp::host::discovery::absolute;
use wado_lsp::{RenamePlan, RenameTarget, Uri};

use crate::args::{self, CliExit};
use crate::knobs::{GraphKnobOpt, GraphKnobs};
use crate::query_adapter::{open_package_for_edit, parse_notation};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Feature {
    Rename,
}

impl Feature {
    /// Every feature, in the order the help lists them.
    const ALL: &[Self] = &[Self::Rename];

    const fn name(self) -> &'static str {
        match self {
            Self::Rename => "rename",
        }
    }

    const fn args(self) -> &'static str {
        match self {
            Self::Rename => "<FILE:LINE:COLUMN | MODULE#SYMBOL> <NEW_NAME>",
        }
    }

    const fn desc(self) -> &'static str {
        match self {
            Self::Rename => "Rename a declaration and every name that refers to it",
        }
    }

    fn parse(name: &str) -> Result<Self, CliExit> {
        Self::ALL
            .iter()
            .find(|f| f.name() == name)
            .copied()
            .ok_or_else(|| {
                let available: Vec<&str> = Self::ALL.iter().map(|f| f.name()).collect();
                CliExit::error(format!(
                    "unknown edit '{name}'. Available: {}",
                    available.join(", ")
                ))
            })
    }
}

pub struct EditOptions {
    feature: Feature,
    operands: Vec<String>,
    base: Option<String>,
    apply: bool,
    pub graph: GraphKnobs,
}

#[derive(Clone, Copy)]
enum Opt {
    Base,
    Apply,
    Help,
}

impl Opt {
    const ALL: &[Self] = &[Self::Base, Self::Apply, Self::Help];

    const fn spec(self) -> args::OptSpec {
        match self {
            Self::Base => args::OptSpec {
                long: Some("base"),
                short: None,
                value: Some("<dir>"),
                desc: "The directory whose .wado files the edit reaches, and that a MODULE is relative to (default: .)",
            },
            Self::Apply => args::OptSpec {
                long: Some("apply"),
                short: None,
                value: None,
                desc: "Write the edit; without it, print what it changes and write nothing",
            },
            Self::Help => args::HELP_SPEC,
        }
    }
}

fn format_usage() -> String {
    let mut buf = String::new();
    writeln!(buf, "Usage: wado edit <feature> [options] <operands>").unwrap();
    writeln!(buf).unwrap();
    writeln!(
        buf,
        "Edit source by what it means. Nothing is written without --apply."
    )
    .unwrap();
    writeln!(buf).unwrap();
    writeln!(buf, "Features:").unwrap();
    for feature in Feature::ALL {
        writeln!(buf, "  {} {}", feature.name(), feature.args()).unwrap();
        writeln!(buf, "      {}", feature.desc()).unwrap();
    }
    writeln!(buf).unwrap();
    writeln!(
        buf,
        "A position is 1-based, its column in bytes as `rg --column` prints it."
    )
    .unwrap();
    writeln!(
        buf,
        "A symbol is a notation as `wado query --symbol` takes it (./a.wado#Point::x)."
    )
    .unwrap();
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

pub fn parse_args(mut parser: lexopt::Parser) -> Result<EditOptions, CliExit> {
    let usage = format_usage();
    let mut feature: Option<Feature> = None;
    let mut operands = Vec::new();
    let mut base: Option<String> = None;
    let mut apply = false;
    let mut graph = GraphKnobs::default();

    while let Some(arg) = args::next_arg(&mut parser)? {
        if let Some(g) = args::match_opt(&arg, GraphKnobOpt::ALL, |g| g.spec()) {
            graph.apply(g);
        } else if let Some(opt) = args::match_opt(&arg, Opt::ALL, |o| o.spec()) {
            match opt {
                Opt::Base => base = Some(args::require_string(&mut parser)?),
                Opt::Apply => apply = true,
                Opt::Help => return Err(CliExit::help(usage)),
            }
        } else if let Value(val) = arg {
            let val = val.to_string_lossy().into_owned();
            if feature.is_none() {
                feature = Some(Feature::parse(&val)?);
            } else {
                operands.push(val);
            }
        } else {
            return Err(args::unexpected_arg(arg, &usage));
        }
    }

    let feature =
        feature.ok_or_else(|| CliExit::error_with_usage("missing edit feature", &usage))?;
    match feature {
        Feature::Rename => {
            if operands.len() != 2 {
                return Err(CliExit::error_with_usage(
                    format!("`rename` takes {}", feature.args()),
                    &usage,
                ));
            }
        }
    }
    Ok(EditOptions {
        feature,
        operands,
        base,
        apply,
        graph,
    })
}

pub async fn run(opts: EditOptions) -> Result<(), CliExit> {
    match opts.feature {
        Feature::Rename => {
            let [locator, new_name] = &opts.operands[..] else {
                unreachable!("parse_args checks a rename's operands");
            };
            let base = opts.base.as_deref().unwrap_or(".");
            let plan = rename(base, locator, new_name).await?;
            print_rename(&plan);
            if opts.apply {
                write_rename(&plan)?;
            }
            Ok(())
        }
    }
}

/// What a rename's locator names.
enum Locator {
    Position {
        module: String,
        line: usize,
        column: usize,
    },
    Symbol(wado_compiler::symbol_notation::SymbolNotation),
}

impl Locator {
    fn module(&self) -> &str {
        match self {
            Self::Position { module, .. } => module,
            Self::Symbol(notation) => &notation.module,
        }
    }

    fn target(&self) -> RenameTarget<'_> {
        match self {
            Self::Position {
                module,
                line,
                column,
            } => RenameTarget::Position {
                module,
                line: *line,
                column: *column,
            },
            Self::Symbol(notation) => RenameTarget::Symbol(notation),
        }
    }
}

/// `FILE:LINE:COLUMN`, its file named by a module spec relative to `base`, or
/// a symbol notation.
fn parse_locator(base: &Path, locator: &str) -> Result<Locator, CliExit> {
    let mut parts = locator.rsplitn(3, ':');
    if let (Some(column), Some(line), Some(file)) = (parts.next(), parts.next(), parts.next())
        && let (Ok(line), Ok(column)) = (line.parse::<usize>(), column.parse::<usize>())
    {
        let path = absolute(Path::new(file));
        let relative = path.strip_prefix(base).map_err(|_| {
            CliExit::error(format!(
                "'{file}' is outside '{}', which the rename reaches; pass --base",
                base.display()
            ))
        })?;
        let module = format!("./{}", relative.to_string_lossy().replace('\\', "/"));
        return Ok(Locator::Position {
            module,
            line,
            column,
        });
    }
    if locator.contains('#') {
        return Ok(Locator::Symbol(parse_notation(locator)?));
    }
    Err(CliExit::error(format!(
        "'{locator}' is neither FILE:LINE:COLUMN nor MODULE#SYMBOL"
    )))
}

async fn rename(base: &str, locator: &str, new_name: &str) -> Result<RenamePlan, CliExit> {
    let base_dir = absolute(Path::new(base));
    let locator = parse_locator(&base_dir, locator)?;
    let (engine, host, uri) = open_package_for_edit(base, locator.module()).await?;
    engine
        .rename(&uri, &locator.target(), new_name, &host)
        .await
        .map_err(|e| CliExit::error(e.to_string()))
}

/// Each edit as ``file:line:column: `old` -> `new` ``, the position 1-based in
/// the file as it is, its column in bytes.
fn print_rename(plan: &RenamePlan) {
    let mut count = 0;
    for file in &plan.files {
        let display = display_path(&path_of(&file.uri));
        for edit in &file.edits {
            let before = &file.text[..edit.start];
            let line = before.matches('\n').count() + 1;
            let column = edit.start - before.rfind('\n').map_or(0, |i| i + 1) + 1;
            println!(
                "{display}:{line}:{column}: `{}` -> `{}`",
                &file.text[edit.start..edit.end],
                edit.new_text
            );
            count += 1;
        }
    }
    let files = plan.files.len();
    eprintln!(
        "{count} {} in {files} {}: `{}` -> `{}`",
        if count == 1 { "edit" } else { "edits" },
        if files == 1 { "file" } else { "files" },
        plan.old_name,
        plan.new_name
    );
}

fn write_rename(plan: &RenamePlan) -> Result<(), CliExit> {
    for file in &plan.files {
        let path = path_of(&file.uri);
        fs::write(&path, file.edited_text())
            .map_err(|e| CliExit::error(format!("writing '{}': {e}", path.display())))?;
    }
    Ok(())
}

fn path_of(uri: &str) -> PathBuf {
    PathBuf::from(Uri::new(uri).to_filename())
}

/// `path` relative to the working directory where it lies under it.
fn display_path(path: &Path) -> String {
    std::env::current_dir()
        .ok()
        .and_then(|cwd| {
            path.strip_prefix(absolute(&cwd))
                .ok()
                .map(Path::to_path_buf)
        })
        .unwrap_or_else(|| path.to_path_buf())
        .to_string_lossy()
        .into_owned()
}
