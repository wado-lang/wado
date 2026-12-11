//! `wado tool` — run a source dependency's `wasi:cli/command` at its locked version,
//! or a file of the package with its `[dev-dependencies]` imported.

use std::env;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use wado_host::options::CliExit;
use wado_host::runner::run_options_help;
use wado_lsp::host::discovery::{DependencyLocation, Disk, SourcePackage, locate_all};
use wado_manifest::{DependencySource, DevDependencies, MANIFEST_FILENAME, Manifest};

use crate::build::build_tool;
use crate::cache::BuildOwner;
use crate::compile::{EntryPackage, attach_manifest_and_component_deps};
use crate::dep_component::Acquisition;
use crate::eval_host::Caller;
use crate::knobs::CompileKnobs;
use crate::manifest::{self, EntryPointKind, ProjectManifest};
use crate::run::{self, RunOptions};

/// What `wado tool` was asked to run.
enum Tool<'a> {
    /// A file, which imports the package's dev-dependencies.
    File(&'a str),
    /// A `[dependencies]` or `[dev-dependencies]` key.
    Dependency(&'a str),
}

impl<'a> Tool<'a> {
    /// An argument naming an existing file is that file. Otherwise one with a
    /// `:` is a dependency key, as every key holds one.
    fn of(input: &'a str) -> Result<Self, CliExit> {
        if Path::new(input).is_file() {
            Ok(Self::File(input))
        } else if input.contains(':') {
            Ok(Self::Dependency(input))
        } else {
            Err(CliExit::error(format!(
                "'{input}' is neither a file nor a dependency key"
            )))
        }
    }
}

fn format_usage() -> String {
    let mut buf = String::new();
    writeln!(
        buf,
        "Usage: wado tool [options] <dependency | file.wado> [-- args]"
    )
    .unwrap();
    writeln!(buf).unwrap();
    writeln!(
        buf,
        "Run the wasi:cli/command entry of a path or git dependency the package\n\
         declares in [dependencies] or [dev-dependencies], at the version wado.lock\n\
         pins, or run a file as `wado run` does, with the package's dev-dependencies imported."
    )
    .unwrap();
    writeln!(buf).unwrap();
    writeln!(buf, "Options:").unwrap();
    write!(buf, "{}", run_options_help(&[])).unwrap();
    buf
}

pub fn parse_args(parser: lexopt::Parser) -> Result<RunOptions, CliExit> {
    run::parse_runner(parser, &format_usage(), |input, usage| {
        input.ok_or_else(|| CliExit::error_with_usage("no tool named", usage))
    })
}

pub async fn run(opts: RunOptions) -> Result<(), CliExit> {
    let knobs = opts.knobs.clone();
    let (wasm, caller) = match Tool::of(&opts.input)? {
        Tool::File(file) => {
            let dev = DevDependencies::Imported;
            let owner = BuildOwner::of_entry(Path::new(file), &Disk);
            let caller = Caller::new(file, dev, owner.clone());
            let wasm = build_tool(file, knobs, dev, owner, EntryPackage::Nearest);
            (Box::pin(wasm).await?, caller)
        }
        Tool::Dependency(key) => Box::pin(dependency_tool(key, knobs)).await?,
    };
    run::execute(&opts, &wasm, caller).await
}

/// The component the source dependency `key` of the package at the current
/// directory runs, its `wasi:cli/command` entry built as a dependency of this
/// package is, and the caller a program it evaluates is built for.
async fn dependency_tool(key: &str, knobs: CompileKnobs) -> Result<(Vec<u8>, Caller), CliExit> {
    let project = current_project()?;
    refuse_unrunnable(key, &project)?;
    // Acquires what the lock pins and the cache lacks, the dev-dependencies
    // among it.
    let host = attach_manifest_and_component_deps(
        knobs
            .host(project.root.clone())
            .with_dev_dependencies(DevDependencies::Imported),
        Some(&project),
        &project.root,
        Acquisition::Build,
    )
    .await
    .map_err(CliExit::error)?;
    let location = locate_all(
        &project.manifest,
        DevDependencies::Imported,
        &project.root,
        &host.build_lock(),
    )
    .into_iter()
    .find_map(|(name, location)| (name == key).then_some(location))
    .expect("`locate_all` answers every path and git key")
    .map_err(|reason| CliExit::error(format!("{key}: {reason}")))?;
    let owner = host.owner();
    match location {
        DependencyLocation::Component(_) => {
            unreachable!("`refuse_unrunnable` refuses a registry key")
        }
        DependencyLocation::Package(dir) => {
            let (entry, caller) = match dir
                .open(&Disk)
                .map_err(|e| CliExit::error(format!("{key}: {e}")))?
            {
                SourcePackage::File(path) => (path.clone(), Caller::detached(path, owner.clone())),
                SourcePackage::Package { root, manifest } => {
                    let entry = command_entry(key, root, *manifest)?;
                    let caller = Caller::new(&entry, DevDependencies::Excluded, owner.clone());
                    (entry, caller)
                }
            };
            let wasm = Box::pin(build_tool(
                &entry.to_string_lossy(),
                knobs,
                DevDependencies::Excluded,
                owner,
                caller.package(),
            ))
            .await?;
            Ok((wasm, caller))
        }
    }
}

/// Refuse `key` unless the package declares it with a source `wado tool` runs:
/// a path or a git one.
fn refuse_unrunnable(key: &str, project: &ProjectManifest) -> Result<(), CliExit> {
    let manifest = project.root.join(MANIFEST_FILENAME);
    let declared = project
        .manifest
        .imported(DevDependencies::Imported)
        .find_map(|(name, dep)| (name == key).then_some(&dep.source));
    match declared {
        Some(DependencySource::Path { .. } | DependencySource::Git { .. }) => Ok(()),
        // A registry package publishes its command world apart from its
        // library, and only a generator's world artifact is pinned and pulled.
        Some(DependencySource::Registry { .. }) => Err(CliExit::error(format!(
            "'{key}' is a registry dependency, whose wasi:cli/command `wado tool` cannot fetch yet"
        ))),
        Some(DependencySource::Workspace) => Err(CliExit::error(format!(
            "'{key}' is declared with `workspace = true` in {}, which no build resolves yet",
            manifest.display()
        ))),
        None => Err(CliExit::error(format!(
            "'{key}' is not declared in [dependencies] or [dev-dependencies] of {}",
            manifest.display()
        ))),
    }
}

/// The `wasi:cli/command` entry the package at `root`, the dependency `key`,
/// declares.
fn command_entry(key: &str, root: PathBuf, manifest: Manifest) -> Result<PathBuf, CliExit> {
    let project = ProjectManifest { manifest, root };
    manifest::resolve_entry_point(&project, EntryPointKind::Command).ok_or_else(|| {
        CliExit::error(format!(
            "'{key}' declares no [world].\"wasi:cli/command\" entry"
        ))
    })
}

fn current_project() -> Result<ProjectManifest, CliExit> {
    let cwd = env::current_dir()
        .map_err(|e| CliExit::error(format!("cannot get current directory: {e}")))?;
    manifest::discover(&cwd, &Disk)
        .map_err(CliExit::error)?
        .ok_or_else(|| CliExit::error("no wado.toml found to declare the dependency"))
}
