//! `wado workspace init | new | add`: the commands that edit
//! `wado-workspace.toml` itself, and the `members` entry `wado init` adds.
//! `wado workspace affected` prints the packages a change reaches.

use std::fmt::Write as _;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use lexopt::Arg::Value;
use serde::Deserialize;
use toml::Spanned;

use wado_lsp::host::discovery::{Disk, PackageFiles, nearest_workspace, slash_separated};
use wado_manifest::workspace::{member_dir as member_dir_of, workspace_governs};
use wado_manifest::{
    MANIFEST_FILENAME, WORKSPACE_FILENAME, WorkspaceManifest, read_workspace_members,
    resolve_member,
};

use crate::affected::Affected;
use crate::args::{self, CliExit};
use crate::discover::discover_tree;
use crate::init::{self, ABSOLUTE_IS_UTF8, Scaffold, toml_string, write_scaffold};
use crate::test::test_filters;

#[derive(Debug)]
pub enum WorkspaceCommand {
    Init(WorkspaceInitOptions),
    New(PathBuf, WorkspaceInitOptions),
    Add(PathBuf),
    /// Print the packages a change since the given git revision reaches.
    Affected(String),
}

#[derive(Debug)]
pub struct WorkspaceInitOptions {
    pub namespace: Option<String>,
}

#[derive(Clone, Copy)]
enum Opt {
    Namespace,
    Help,
}

impl Opt {
    const INIT: &[Self] = &[Self::Namespace, Self::Help];
    const HELP: &[Self] = &[Self::Help];

    const fn spec(self) -> args::OptSpec {
        match self {
            Self::Namespace => args::OptSpec {
                long: Some("namespace"),
                short: None,
                value: Some("<ns>"),
                desc: "The namespace every member inherits",
            },
            Self::Help => args::HELP_SPEC,
        }
    }
}

#[derive(Clone, Copy)]
enum AffectedOpt {
    Since,
    Help,
}

impl AffectedOpt {
    const ALL: &[Self] = &[Self::Since, Self::Help];

    const fn spec(self) -> args::OptSpec {
        match self {
            Self::Since => args::OptSpec {
                long: Some("since"),
                short: None,
                value: Some("<revision>"),
                desc: "The git revision the change starts from: where the branch parted from it",
            },
            Self::Help => args::HELP_SPEC,
        }
    }
}

fn format_usage() -> String {
    let mut buf = String::new();
    writeln!(buf, "Usage: wado workspace <command> [options]").unwrap();
    writeln!(buf).unwrap();
    writeln!(
        buf,
        "Edit wado-workspace.toml, or ask what a change to the workspace reaches."
    )
    .unwrap();
    writeln!(buf).unwrap();
    writeln!(buf, "Commands:").unwrap();
    writeln!(
        buf,
        "  init [options]        Create a workspace in the current directory"
    )
    .unwrap();
    writeln!(
        buf,
        "  new <dir> [options]   Create <dir> and a workspace in it"
    )
    .unwrap();
    writeln!(
        buf,
        "  add <dir>             Add the package in <dir> to `members`"
    )
    .unwrap();
    writeln!(
        buf,
        "  affected [options]    Print the packages a change reaches"
    )
    .unwrap();
    writeln!(buf).unwrap();
    writeln!(
        buf,
        "`wado new <dir>` under a workspace adds the new package to `members` itself."
    )
    .unwrap();
    buf
}

fn format_init_usage(command: &str, operand: &str) -> String {
    let mut buf = String::new();
    writeln!(buf, "Usage: wado workspace {command} {operand}[options]").unwrap();
    writeln!(buf).unwrap();
    writeln!(
        buf,
        "Write wado-workspace.toml with no members, and AGENTS.md."
    )
    .unwrap();
    writeln!(buf).unwrap();
    writeln!(buf, "Options:").unwrap();
    write!(buf, "{}", args::format_opts_help(Opt::INIT, |o| o.spec())).unwrap();
    buf
}

fn format_add_usage() -> String {
    let mut buf = String::new();
    writeln!(buf, "Usage: wado workspace add <dir>").unwrap();
    writeln!(buf).unwrap();
    writeln!(
        buf,
        "Add the package in <dir> to `members` of the workspace above it."
    )
    .unwrap();
    writeln!(buf).unwrap();
    writeln!(buf, "Options:").unwrap();
    write!(buf, "{}", args::format_opts_help(Opt::HELP, |o| o.spec())).unwrap();
    buf
}

fn format_affected_usage() -> String {
    let mut buf = String::new();
    writeln!(buf, "Usage: wado workspace affected --since <revision>").unwrap();
    writeln!(buf).unwrap();
    writeln!(
        buf,
        "Print the directory of each package under the workspace that holds a changed\n\
         file, or that depends by path on one that does, directly or through others."
    )
    .unwrap();
    writeln!(buf).unwrap();
    writeln!(buf, "Options:").unwrap();
    write!(
        buf,
        "{}",
        args::format_opts_help(AffectedOpt::ALL, |o| o.spec())
    )
    .unwrap();
    buf
}

pub fn parse_args(mut parser: lexopt::Parser) -> Result<WorkspaceCommand, CliExit> {
    let usage = format_usage();
    let Some(arg) = args::next_arg(&mut parser)? else {
        return Err(CliExit::error_with_usage("missing command", &usage));
    };
    let command = match arg {
        Value(command) => command.to_string_lossy().into_owned(),
        arg if args::match_opt(&arg, Opt::HELP, |o| o.spec()).is_some() => {
            return Err(CliExit::help(usage));
        }
        arg => return Err(args::unexpected_arg(arg, &usage)),
    };
    match command.as_str() {
        "init" => {
            let usage = format_init_usage("init", "");
            let (opts, dir) = parse_init_args(parser, &usage)?;
            if dir.is_some() {
                return Err(CliExit::error_with_usage(
                    "unexpected positional argument",
                    &usage,
                ));
            }
            Ok(WorkspaceCommand::Init(opts))
        }
        "new" => {
            let usage = format_init_usage("new", "<dir> ");
            let (opts, dir) = parse_init_args(parser, &usage)?;
            let dir = dir.ok_or_else(|| CliExit::error_with_usage("missing <dir>", &usage))?;
            Ok(WorkspaceCommand::New(dir, opts))
        }
        "add" => parse_add_args(parser).map(WorkspaceCommand::Add),
        "affected" => parse_affected_args(parser).map(WorkspaceCommand::Affected),
        other => Err(CliExit::error_with_usage(
            format!("unknown command '{other}'"),
            &usage,
        )),
    }
}

fn parse_init_args(
    mut parser: lexopt::Parser,
    usage: &str,
) -> Result<(WorkspaceInitOptions, Option<PathBuf>), CliExit> {
    let mut namespace = None;
    let mut dir = None;
    while let Some(arg) = args::next_arg(&mut parser)? {
        if let Some(opt) = args::match_opt(&arg, Opt::INIT, |o| o.spec()) {
            match opt {
                Opt::Namespace => namespace = Some(args::require_string(&mut parser)?),
                Opt::Help => return Err(CliExit::help(usage.to_owned())),
            }
        } else {
            args::take_dir_operand(arg, &mut dir, usage)?;
        }
    }
    Ok((WorkspaceInitOptions { namespace }, dir))
}

fn parse_add_args(mut parser: lexopt::Parser) -> Result<PathBuf, CliExit> {
    let usage = format_add_usage();
    let mut dir = None;
    while let Some(arg) = args::next_arg(&mut parser)? {
        if args::match_opt(&arg, Opt::HELP, |o| o.spec()).is_some() {
            return Err(CliExit::help(usage));
        }
        args::take_dir_operand(arg, &mut dir, &usage)?;
    }
    dir.ok_or_else(|| CliExit::error_with_usage("missing <dir>", &usage))
}

fn parse_affected_args(mut parser: lexopt::Parser) -> Result<String, CliExit> {
    let usage = format_affected_usage();
    let mut since = None;
    while let Some(arg) = args::next_arg(&mut parser)? {
        match args::match_opt(&arg, AffectedOpt::ALL, |o| o.spec()) {
            Some(AffectedOpt::Since) => since = Some(args::require_string(&mut parser)?),
            Some(AffectedOpt::Help) => return Err(CliExit::help(usage)),
            None => return Err(args::unexpected_arg(arg, &usage)),
        }
    }
    since.ok_or_else(|| CliExit::error_with_usage("missing --since", &usage))
}

pub fn run(command: WorkspaceCommand) -> Result<(), CliExit> {
    let cwd = init::current_dir()?;
    match command {
        WorkspaceCommand::Init(opts) => init_workspace(&init::absolute_utf8(&cwd)?, &opts),
        WorkspaceCommand::New(dir, opts) => {
            init::in_new_dir(&cwd.join(dir), |dir| init_workspace(dir, &opts))
        }
        WorkspaceCommand::Add(dir) => add(&cwd.join(dir)),
        WorkspaceCommand::Affected(revision) => print_affected(&revision),
    }
}

/// The packages are those `wado test` runs from the workspace's directory,
/// members or not.
fn print_affected(revision: &str) -> Result<(), CliExit> {
    let mut affected = Affected::since(revision)?;
    let workspace = affected.workspace.clone();
    let mut reached = Vec::new();
    for package in discover_tree(&workspace, &test_filters)? {
        // The walk starts at the workspace, which is no package.
        if package.root != workspace && affected.reaches(&package.root)? {
            let below = package.root.strip_prefix(&workspace);
            reached.push(slash_separated(
                below.expect("the walk stays under its root"),
            ));
        }
    }
    reached.sort();
    for package in reached {
        println!("{package}");
    }
    Ok(())
}

fn init_workspace(dir: &Path, opts: &WorkspaceInitOptions) -> Result<(), CliExit> {
    let workspace_path = dir.join(WORKSPACE_FILENAME);
    if workspace_path.exists() {
        return Err(CliExit::error(format!(
            "{WORKSPACE_FILENAME} already exists in {}",
            dir.display()
        )));
    }
    if dir.join(MANIFEST_FILENAME).exists() {
        return Err(CliExit::error(format!(
            "{} holds a package's {MANIFEST_FILENAME}; a workspace's directory holds none",
            dir.display()
        )));
    }

    let mut text = String::from("[workspace]\nmembers = []\n");
    if let Some(namespace) = &opts.namespace {
        writeln!(
            text,
            "\n[workspace.package]\nnamespace = {}",
            toml_string(namespace)
        )
        .unwrap();
    }
    text.parse::<WorkspaceManifest>()
        .map_err(|e| CliExit::error(format!("the workspace would not be valid: {e}")))?;
    fs::write(&workspace_path, &text)
        .map_err(|e| CliExit::error(format!("writing {WORKSPACE_FILENAME}: {e}")))?;
    eprintln!("Created {WORKSPACE_FILENAME}");

    write_scaffold(dir, Scaffold::Workspace, &init::directory_name(dir)?)
}

/// The workspace text with `member_dir` in `members`, or `None` where
/// `members` already names it. A `members` that cannot be read governs
/// everything under it, as `governing_workspace` reads it.
pub(crate) fn with_member(
    root: &Path,
    text: &str,
    member_dir: &Path,
) -> Result<Option<String>, CliExit> {
    let governed = read_workspace_members(text)
        .is_none_or(|members| workspace_governs(root, &members, member_dir));
    if governed {
        return Ok(None);
    }
    let member = member_entry(root, member_dir)?;
    insert_member(text, &member).map(Some)
}

/// `member_dir` relative to `root`, `/`-separated: the `members` entry naming
/// it.
pub(crate) fn member_entry(root: &Path, member_dir: &Path) -> Result<String, CliExit> {
    let relative = member_dir
        .strip_prefix(root)
        .expect("a member lies under its workspace root");
    let entry = relative
        .components()
        .map(|c| c.as_os_str().to_str().expect(ABSOLUTE_IS_UTF8))
        .collect::<Vec<_>>()
        .join("/");
    member_dir_of(&entry).map_err(|e| {
        CliExit::error(format!(
            "{} cannot be a workspace member: {e}",
            member_dir.display()
        ))
    })?;
    Ok(entry)
}

#[derive(Deserialize)]
struct MembersDoc {
    workspace: MembersTable,
}

#[derive(Deserialize)]
struct MembersTable {
    members: Spanned<Vec<String>>,
}

/// `text` with `member` inserted into `[workspace].members` before the first
/// entry that sorts after it, so a sorted list stays sorted. The array is
/// written afresh, one entry per line; the rest of the file stays as written.
fn insert_member(text: &str, member: &str) -> Result<String, CliExit> {
    let doc: MembersDoc =
        toml::from_str(text).map_err(|e| CliExit::error(format!("{WORKSPACE_FILENAME}: {e}")))?;
    let span = doc.workspace.members.span();
    let mut members = doc.workspace.members.into_inner();
    let at = members
        .iter()
        .position(|entry| entry.as_str() > member)
        .unwrap_or(members.len());
    members.insert(at, member.to_owned());

    let mut out = String::with_capacity(text.len() + member.len() + 8);
    out.push_str(&text[..span.start]);
    out.push_str("[\n");
    for entry in &members {
        writeln!(out, "    {},", toml_string(entry)).unwrap();
    }
    out.push(']');
    out.push_str(&text[span.end..]);
    Ok(out)
}

fn add(dir: &Path) -> Result<(), CliExit> {
    let manifest_path = dir.join(MANIFEST_FILENAME);
    let manifest = match Disk.read(&manifest_path) {
        Ok(manifest) => manifest,
        Err(e) if e.kind() == ErrorKind::NotFound => {
            return Err(CliExit::error(format!(
                "no {MANIFEST_FILENAME} in {}; `wado new <dir>` creates a package",
                dir.display()
            )));
        }
        Err(e) => {
            return Err(CliExit::error(format!(
                "reading {}: {e}",
                manifest_path.display()
            )));
        }
    };
    let dir = init::absolute_utf8(dir)?;
    let Some((root, text)) = nearest_workspace(&dir, &Disk) else {
        return Err(CliExit::error(format!(
            "no {WORKSPACE_FILENAME} above {}",
            dir.display()
        )));
    };
    let text = text.map_err(CliExit::error)?;
    let entry = member_entry(&root, &dir)?;
    let updated = with_member(&root, &text, &dir)?;
    resolve_member(&manifest, updated.as_deref().unwrap_or(&text)).map_err(|e| {
        CliExit::error(format!(
            "{} cannot join the workspace: {e}",
            manifest_path.display()
        ))
    })?;
    let Some(updated) = updated else {
        eprintln!("{entry} is already a member");
        return Ok(());
    };
    write_workspace(&root, &updated, &entry)
}

pub(crate) fn write_workspace(root: &Path, text: &str, entry: &str) -> Result<(), CliExit> {
    let path = root.join(WORKSPACE_FILENAME);
    fs::write(&path, text)
        .map_err(|e| CliExit::error(format!("writing {}: {e}", path.display())))?;
    eprintln!("Added {entry} to members in {}", path.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn insert_rewrites_only_the_members_array() {
        let text = "# tools\n[workspace]\nmembers = [\n    \"a\", # first\n    \"c\",\n]\n\n[registries]\ndefault = \"oci://x\"\n";
        assert_eq!(
            insert_member(text, "b").unwrap(),
            "# tools\n[workspace]\nmembers = [\n    \"a\",\n    \"b\",\n    \"c\",\n]\n\n[registries]\ndefault = \"oci://x\"\n"
        );
    }

    #[test]
    fn insert_writes_one_entry_per_line() {
        let text = "[workspace]\nmembers = [\"b\"]\n";
        assert_eq!(
            insert_member(text, "a").unwrap(),
            "[workspace]\nmembers = [\n    \"a\",\n    \"b\",\n]\n"
        );
        assert_eq!(
            insert_member(text, "c").unwrap(),
            "[workspace]\nmembers = [\n    \"b\",\n    \"c\",\n]\n"
        );
        assert_eq!(
            insert_member("[workspace]\nmembers = []\n", "a").unwrap(),
            "[workspace]\nmembers = [\n    \"a\",\n]\n"
        );
    }

    #[test]
    fn a_bracket_in_a_member_entry_is_literal() {
        assert_eq!(
            member_entry(Path::new("/ws"), Path::new("/ws/pkgs/[x]")).unwrap(),
            "pkgs/[x]"
        );
    }

    #[test]
    fn a_member_whose_name_holds_a_star_is_refused() {
        assert!(member_entry(Path::new("/ws"), Path::new("/ws/pkgs/a*b")).is_err());
    }
}
