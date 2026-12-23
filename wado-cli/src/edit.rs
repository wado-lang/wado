//! `wado edit`: edits to source that follow what the source means, not its
//! text. Each feature prints what it would change and writes it only with
//! `--apply`.

use std::fmt::Write as _;
use std::fs;
use std::io::{self, Write as _};
#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};

use lexopt::Arg::Value;
use wado_compiler::symbol_notation::SymbolNotation;
use wado_host::atomic_write::staging_file_name;
use wado_lsp::host::discovery::{
    Disk, absolute, nearest_manifest_dir, resolves_within, write_target,
};
use wado_lsp::{Carry, NameChange, RenamePlan, RenameTarget, Uri, WireNames};

use crate::args::{self, CliExit};
use crate::discover::display_path;
use crate::init::current_dir;
use crate::knobs::{GraphKnobOpt, GraphKnobs};
use crate::marl;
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
        args::pick_named(Self::ALL, Self::name, name, "edit")
    }
}

pub struct EditOptions {
    feature: Feature,
    operands: Vec<String>,
    base: Option<String>,
    apply: bool,
    wire: WireNames,
    pub graph: GraphKnobs,
}

#[derive(Clone, Copy)]
enum Opt {
    Base,
    Apply,
    KeepWireName,
    Help,
}

impl Opt {
    const ALL: &[Self] = &[Self::Base, Self::Apply, Self::KeepWireName, Self::Help];

    const fn spec(self) -> args::OptSpec {
        match self {
            Self::Base => args::OptSpec {
                long: Some("base"),
                short: None,
                value: Some("<dir>"),
                desc: "The directory a MODULE is relative to; the edit reaches its package's .wado files, or its own outside a package (default: .)",
            },
            Self::Apply => args::OptSpec {
                long: Some("apply"),
                short: None,
                value: None,
                desc: "Write the edit; without it, print what it changes and write nothing",
            },
            Self::KeepWireName => args::OptSpec {
                long: Some("keep-wire-name"),
                short: None,
                value: None,
                desc: "rename: keep a field's or case's serialized name, adding #[wire(name = \"...\")]",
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
    let mut wire = WireNames::Follow;
    let mut graph = GraphKnobs::default();

    while let Some(arg) = args::next_arg(&mut parser)? {
        if let Some(g) = args::match_opt(&arg, GraphKnobOpt::ALL, |g| g.spec()) {
            graph.apply(g);
        } else if let Some(opt) = args::match_opt(&arg, Opt::ALL, |o| o.spec()) {
            match opt {
                Opt::Base => base = Some(args::require_string(&mut parser)?),
                Opt::Apply => apply = true,
                Opt::KeepWireName => wire = WireNames::Keep,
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
        wire,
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
            let (root, plan) = rename(base, locator, new_name, opts.wire).await?;
            print_rename(&plan, opts.wire)?;
            if opts.apply {
                write_rename(&root, &plan)?;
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
    Symbol(SymbolNotation),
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

/// `FILE:LINE:COLUMN`, or a symbol notation whose local module is relative to
/// `base`. Either names its module by a spec relative to `root`.
fn parse_locator(base: &Path, root: &Path, locator: &str) -> Result<Locator, CliExit> {
    // The module spec of `path` from `root`, which the rename reaches.
    let spec = |path: &Path, written: &str| {
        path.strip_prefix(root)
            .map(|relative| format!("./{}", display_path(relative)))
            .map_err(|_| {
                CliExit::error(format!(
                    "'{written}' is outside '{}', which the rename reaches",
                    root.display()
                ))
            })
    };
    // From the right, so a Windows drive letter stays in the file.
    let mut parts = locator.rsplitn(3, ':');
    if let (Some(column), Some(line), Some(file)) = (parts.next(), parts.next(), parts.next())
        && let (Ok(line), Ok(column)) = (line.parse::<usize>(), column.parse::<usize>())
    {
        return Ok(Locator::Position {
            module: spec(&absolute(Path::new(file)), file)?,
            line,
            column,
        });
    }
    if locator.contains('#') {
        let mut notation = parse_notation(locator)?;
        if notation.module.starts_with("./") || notation.module.starts_with("../") {
            notation.module = spec(&absolute(&base.join(&notation.module)), &notation.module)?;
        }
        return Ok(Locator::Symbol(notation));
    }
    Err(CliExit::error(format!(
        "'{locator}' is neither FILE:LINE:COLUMN nor MODULE#SYMBOL"
    )))
}

async fn rename(
    base: &str,
    locator: &str,
    new_name: &str,
    wire: WireNames,
) -> Result<(PathBuf, RenamePlan), CliExit> {
    let base_dir = absolute(Path::new(base));
    // A rename edits its whole package, so it reads from the package's root;
    // outside a package, from `base`.
    let root = nearest_manifest_dir(&base_dir, &Disk).unwrap_or_else(|| base_dir.clone());
    let locator = parse_locator(&base_dir, &root, locator)?;
    let (engine, host, uri, markdown) =
        open_package_for_edit(&root.to_string_lossy(), locator.module()).await?;
    let mut plan = engine
        .rename(&uri, &locator.target(), new_name, wire, &host)
        .await
        .map_err(|e| CliExit::error(e.to_string()))?;
    plan.carry_into_markdown(&markdown, &host, marl::fenced_blocks, Carry::Edit)
        .await;
    Ok((root, plan))
}

/// Each edit as ``file:line:column: `old` -> `new` ``, the position 1-based in
/// the file as it is, its column in bytes, and a line break in `new` as `\n`.
/// Then each name the rename changes outside the source, as a warning.
fn print_rename(plan: &RenamePlan, wire: WireNames) -> Result<(), CliExit> {
    let cwd = absolute(&current_dir()?);
    let mut count = 0;
    for file in &plan.files {
        let display = display_from(&cwd, &path_of(&file.uri));
        for edit in &file.edits {
            let before = &file.text[..edit.start];
            let line = before.matches('\n').count() + 1;
            let column = edit.start - before.rfind('\n').map_or(0, |i| i + 1) + 1;
            println!(
                "{display}:{line}:{column}: `{}` -> `{}`",
                &file.text[edit.start..edit.end],
                edit.new_text.replace('\n', "\\n")
            );
            count += 1;
        }
    }
    for notice in &plan.notices {
        eprintln!("warning: {notice}");
        if let (WireNames::Follow, NameChange::WireName { keepable: true, .. }) =
            (wire, &notice.change)
        {
            eprintln!("  --keep-wire-name keeps the old one");
        }
    }
    for notice in &plan.markdown {
        let display = display_from(&cwd, &path_of(&notice.uri));
        match notice.line() {
            Some(line) => eprintln!("warning: {display}:{line}: {notice}"),
            None => eprintln!("warning: {display}: {notice}"),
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
    Ok(())
}

/// Writes `plan`, all of it or none. Each edited file must resolve inside
/// `root`, the package the rename read, and be writable; it is staged beside
/// the file a write to it lands in. Then each must still read as the plan read
/// it, and only then does every staged file take its place. A symlink out of
/// the package, a read-only file, a file changed since, or one that cannot be
/// staged writes nothing, and a replacement that fails puts back the files
/// already replaced, rather than leaving a source and its quotation apart. Only
/// a process stopped between two replacements can.
fn write_rename(root: &Path, plan: &RenamePlan) -> Result<(), CliExit> {
    let failed =
        |path: &Path, e: io::Error| CliExit::error(format!("writing '{}': {e}", path.display()));
    let mut staged = Staged::default();
    for file in &plan.files {
        let path = path_of(&file.uri);
        if !resolves_within(root, &path).map_err(|e| failed(&path, e))? {
            return Err(CliExit::error(format!(
                "'{}' resolves outside the package at '{}', so nothing is written",
                path.display(),
                root.display()
            )));
        }
        let target = write_target(&path).map_err(|e| failed(&path, e))?;
        let read_only = fs::metadata(&target)
            .map_err(|e| failed(&path, e))?
            .permissions()
            .readonly();
        if read_only {
            return Err(CliExit::error(format!(
                "'{}' is read-only, so nothing is written",
                path.display()
            )));
        }
        fs::OpenOptions::new()
            .write(true)
            .open(&target)
            .map_err(|e| failed(&path, e))?;
        let staged_file =
            stage(&target, file.edited_text().as_bytes()).map_err(|e| failed(&path, e))?;
        staged.0.push((staged_file, target));
    }
    for file in &plan.files {
        let path = path_of(&file.uri);
        if fs::read_to_string(&path).map_err(|e| failed(&path, e))? != file.text {
            return Err(CliExit::error(format!(
                "'{}' changed since the rename read it, so nothing is written",
                path.display()
            )));
        }
    }
    let originals: Vec<&str> = plan.files.iter().map(|file| file.text.as_str()).collect();
    staged.commit(&originals).map_err(CliExit::error)
}

/// Writes `bytes` to a file beside `target` that this call creates with
/// `target`'s permissions, so neither a link planted at that name nor a looser
/// default mode reaches them.
fn stage(target: &Path, bytes: &[u8]) -> io::Result<PathBuf> {
    let name = target
        .file_name()
        .expect("a write target names a file")
        .to_string_lossy();
    let stage = target.with_file_name(staging_file_name(&name));
    let permissions = fs::metadata(target)?.permissions();
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(permissions.mode());
    let mut file = options.open(&stage)?;
    let written = file
        .write_all(bytes)
        .and_then(|()| file.set_permissions(permissions));
    if let Err(e) = written {
        let _ = fs::remove_file(&stage);
        return Err(e);
    }
    Ok(stage)
}

/// The staged files a write has not yet put in place, each beside its target;
/// dropped, they are removed.
#[derive(Default)]
struct Staged(Vec<(PathBuf, PathBuf)>);

impl Staged {
    /// Puts every staged file in its target's place. Where one fails, each
    /// target already replaced gets its text from `originals` back, in order,
    /// and the error names any that could not.
    fn commit(&mut self, originals: &[&str]) -> Result<(), String> {
        assert_eq!(
            originals.len(),
            self.0.len(),
            "one original per staged file"
        );
        for (i, (staged, target)) in self.0.iter().enumerate() {
            let Err(e) = fs::rename(staged, target) else {
                continue;
            };
            let mut message = format!("writing '{}': {e}", target.display());
            for ((_, replaced), original) in self.0[..i].iter().zip(originals) {
                let restored = stage(replaced, original.as_bytes()).and_then(|back| {
                    fs::rename(&back, replaced).inspect_err(|_| {
                        let _ = fs::remove_file(&back);
                    })
                });
                if let Err(e) = restored {
                    let _ = write!(
                        message,
                        "; '{}' keeps the rename, as putting it back failed: {e}",
                        replaced.display()
                    );
                }
            }
            self.0.drain(..i);
            return Err(message);
        }
        self.0.clear();
        Ok(())
    }
}

impl Drop for Staged {
    fn drop(&mut self) {
        for (stage, _) in &self.0 {
            let _ = fs::remove_file(stage);
        }
    }
}

fn path_of(uri: &str) -> PathBuf {
    PathBuf::from(Uri::new(uri).to_filename())
}

/// `path` relative to `cwd` where it lies under it.
fn display_from(cwd: &Path, path: &Path) -> String {
    display_path(path.strip_prefix(cwd).unwrap_or(path))
}

#[cfg(test)]
mod tests {
    use wado_lsp::{FileRename, RenameEdit};

    use super::*;

    fn renaming(dir: &Path, files: &[(&str, &str)]) -> RenamePlan {
        RenamePlan {
            old_name: "a".to_string(),
            new_name: "b".to_string(),
            files: files
                .iter()
                .map(|(name, text)| FileRename {
                    uri: Uri::from_file_path(&dir.join(name)).as_str().to_string(),
                    text: (*text).to_string(),
                    edits: vec![RenameEdit {
                        start: 0,
                        end: 1,
                        new_text: "b".to_string(),
                    }],
                })
                .collect(),
            notices: Vec::new(),
            markdown: Vec::new(),
        }
    }

    #[test]
    fn a_file_changed_since_the_plan_stops_every_write() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("x.wado"), "a x").unwrap();
        fs::write(dir.path().join("y.md"), "a y, edited since").unwrap();
        let plan = renaming(dir.path(), &[("x.wado", "a x"), ("y.md", "a y")]);
        let err = write_rename(dir.path(), &plan).unwrap_err();
        assert!(err.message.contains("y.md"), "{}", err.message);
        assert_eq!(
            fs::read_to_string(dir.path().join("x.wado")).unwrap(),
            "a x"
        );
        assert_eq!(
            fs::read_to_string(dir.path().join("y.md")).unwrap(),
            "a y, edited since"
        );
        // Nothing staged is left behind.
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[cfg(unix)]
    #[test]
    fn a_file_resolving_outside_the_package_stops_every_write() {
        use std::os::unix::fs::symlink;
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("y.md"), "a y").unwrap();
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("x.wado"), "a x").unwrap();
        fs::write(dir.path().join("inside.md"), "a i").unwrap();
        symlink(outside.path().join("y.md"), dir.path().join("y.md")).unwrap();
        symlink(dir.path().join("inside.md"), dir.path().join("link.md")).unwrap();
        let plan = renaming(dir.path(), &[("x.wado", "a x"), ("y.md", "a y")]);
        let err = write_rename(dir.path(), &plan).unwrap_err();
        assert!(err.message.contains("outside"), "{}", err.message);
        assert_eq!(
            fs::read_to_string(dir.path().join("x.wado")).unwrap(),
            "a x"
        );
        assert_eq!(
            fs::read_to_string(outside.path().join("y.md")).unwrap(),
            "a y"
        );
        // A link that stays inside the package is written through.
        write_rename(dir.path(), &renaming(dir.path(), &[("link.md", "a i")])).unwrap();
        assert_eq!(
            fs::read_to_string(dir.path().join("inside.md")).unwrap(),
            "b i"
        );
        assert!(
            fs::symlink_metadata(dir.path().join("link.md"))
                .unwrap()
                .is_symlink()
        );
    }

    #[test]
    fn a_plan_still_current_is_written() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("x.wado"), "a x").unwrap();
        write_rename(dir.path(), &renaming(dir.path(), &[("x.wado", "a x")])).unwrap();
        assert_eq!(
            fs::read_to_string(dir.path().join("x.wado")).unwrap(),
            "b x"
        );
    }

    #[test]
    fn a_read_only_file_stops_every_write() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("x.wado"), "a x").unwrap();
        fs::write(dir.path().join("y.md"), "a y").unwrap();
        let mut permissions = fs::metadata(dir.path().join("y.md")).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(dir.path().join("y.md"), permissions).unwrap();
        let plan = renaming(dir.path(), &[("x.wado", "a x"), ("y.md", "a y")]);
        let err = write_rename(dir.path(), &plan).unwrap_err();
        assert!(err.message.contains("read-only"), "{}", err.message);
        assert_eq!(
            fs::read_to_string(dir.path().join("x.wado")).unwrap(),
            "a x"
        );
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[test]
    fn a_replacement_that_fails_puts_back_the_ones_before_it() {
        let dir = tempfile::tempdir().unwrap();
        let [x, y] = ["x.wado", "y.md"].map(|name| dir.path().join(name));
        fs::write(&x, "a x").unwrap();
        fs::write(&y, "a y").unwrap();
        let mut staged = Staged(vec![
            (stage(&x, b"b x").unwrap(), x.clone()),
            (stage(&y, b"b y").unwrap(), y.clone()),
        ]);
        fs::remove_file(&staged.0[1].0).unwrap();
        let err = staged.commit(&["a x", "a y"]).unwrap_err();
        assert!(err.contains("y.md") && !err.contains("keeps"), "{err}");
        drop(staged);
        assert_eq!(fs::read_to_string(&x).unwrap(), "a x");
        assert_eq!(fs::read_to_string(&y).unwrap(), "a y");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[cfg(unix)]
    #[test]
    fn a_staged_file_takes_its_target_s_permissions() {
        let dir = tempfile::tempdir().unwrap();
        let x = dir.path().join("x.wado");
        fs::write(&x, "a x").unwrap();
        fs::set_permissions(&x, fs::Permissions::from_mode(0o600)).unwrap();
        let staged = stage(&x, b"b x").unwrap();
        assert_eq!(
            fs::metadata(&staged).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}
