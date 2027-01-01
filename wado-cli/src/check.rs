//! `wado check` — a build's diagnostics without its output. Runs the Kiln
//! pipeline as `wado compile` does and treats Kiln warnings as errors.
//!
//! See [WEP: Kiln](../../docs/wep-2026-04-12-kiln.md), section "The
//! `wado check` command".

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use indexmap::IndexMap;
use lexopt::Arg::Value;
use wado_compiler::kiln::{ClausePackage, GENERATOR_WORLD_FQ, InvocationIndex};
use wado_compiler::{Code, EntryName};
use wado_lsp::host::discovery::{Disk, PackageFiles};
use wado_manifest::DevDependencies;
use wado_path_pattern::WadoPath;

use crate::args::{self, CliExit};
use crate::build;
use crate::compile::{
    Settled, attach_manifest_and_component_deps, entry_name, load_nearest_manifest, load_source,
    pipeline_exit, run_member_pipeline, walk_acquiring,
};
use crate::compiler_host::FilesystemCompilerHost;
use crate::dep_component::Acquisition;
use crate::discover;
use crate::knobs::{
    CompileKnobOpt, CompileKnobs, DeveloperKnobOpt, GraphKnobOpt, GraphKnobs, HostKnobOpt,
    HostKnobs,
};
use crate::manifest;
use crate::test::{TEST_WORLD, test_filters};

#[derive(Debug)]
pub struct CheckOptions {
    /// The file to check. `None` checks every world `wado.toml` declares, the
    /// way `wado build` builds them.
    pub input: Option<String>,
    /// `false` (default) → Kiln warnings produce a non-zero exit. `true`
    /// → keep them as warnings (developer-friendly local triage).
    pub warn_only: bool,
    /// World to check against. `None` picks it from the manifest, falling back
    /// to the library world; `Some("test")` is the synthetic test world.
    pub target_world: Option<String>,
    pub knobs: CompileKnobs,
    pub host: HostKnobs,
    pub graph: GraphKnobs,
}

#[derive(Clone, Copy)]
enum Opt {
    Warn,
    World,
    Help,
}

impl Opt {
    const ALL: &[Self] = &[Self::Warn, Self::World, Self::Help];

    const KNOBS: &[CompileKnobOpt] = &[
        CompileKnobOpt::LogLevel,
        CompileKnobOpt::NoCache,
        CompileKnobOpt::MaxGeneratorRounds,
        CompileKnobOpt::NoLint,
        CompileKnobOpt::Lint,
        CompileKnobOpt::LintGenerated,
    ];

    const fn spec(self) -> args::OptSpec {
        match self {
            Self::Warn => args::OptSpec {
                long: Some("warn"),
                short: None,
                value: None,
                desc: "Keep Kiln warnings as warnings instead of promoting them to errors",
            },
            // Not the shared `WORLD_SPEC`: `check` emits nothing, so its default
            // is the library world rather than `wasi:cli/command`.
            Self::World => args::OptSpec {
                long: Some("world"),
                short: None,
                value: Some("<name>"),
                desc: "Check against this world's entry-point contract\n\
                       (default: the world whose [world] entry names the file, \
                       else the library world)\nUse 'test' for the test world",
            },
            Self::Help => args::HELP_SPEC,
        }
    }
}

fn format_usage() -> String {
    let mut buf = String::new();
    writeln!(buf, "Usage: wado check [options] [file.wado | dir]").unwrap();
    writeln!(buf).unwrap();
    writeln!(
        buf,
        "Verify Wado sources (and their Kiln generators) without emitting Wasm.\n\
         Given a directory, or nothing, checks every world that directory's\n\
         wado.toml declares — the targets `wado build` builds.",
    )
    .unwrap();
    writeln!(buf).unwrap();
    writeln!(
        buf,
        "Runs every Kiln generator as a build does, writing what it produces. By\n\
         default a Kiln warning exits non-zero, which is what gates CI; --warn\n\
         keeps warnings as warnings.",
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
            .add(HostKnobOpt::ALL, |o| o.spec())
            .add(GraphKnobOpt::ALL, |o| o.spec())
            .with_developer_knobs()
            .render()
    )
    .unwrap();
    buf
}

pub fn parse_args(mut parser: lexopt::Parser) -> Result<CheckOptions, CliExit> {
    let usage = format_usage();
    let mut input: Option<String> = None;
    let mut warn_only = false;
    let mut target_world: Option<String> = None;
    let mut knobs = CompileKnobs::default();
    let mut host = HostKnobs::default();
    let mut graph = GraphKnobs::default();
    while let Some(arg) = args::next_arg(&mut parser)? {
        if let Some(k) = args::match_opt(&arg, Opt::KNOBS, |k| k.spec()) {
            knobs.apply(k, &mut parser)?;
        } else if let Some(h) = args::match_opt(&arg, HostKnobOpt::ALL, |h| h.spec()) {
            host.apply(h);
        } else if let Some(d) = args::match_opt(&arg, DeveloperKnobOpt::ALL, |d| d.spec()) {
            knobs.apply_developer(d, &mut parser)?;
        } else if let Some(g) = args::match_opt(&arg, GraphKnobOpt::ALL, |g| g.spec()) {
            graph.apply(g);
        } else if let Some(opt) = args::match_opt(&arg, Opt::ALL, |o| o.spec()) {
            match opt {
                Opt::Warn => warn_only = true,
                Opt::World => target_world = Some(args::require_string(&mut parser)?),
                Opt::Help => {
                    return Err(CliExit::help(usage));
                }
            }
        } else if let Value(val) = arg {
            args::reject_multiple_inputs(&input)?;
            input = Some(val.to_string_lossy().to_string());
        } else {
            return Err(args::unexpected_arg(arg, &usage));
        }
    }
    Ok(CheckOptions {
        input,
        warn_only,
        target_world,
        knobs,
        host,
        graph,
    })
}

pub async fn run(opts: CheckOptions) -> Result<(), CliExit> {
    let Some(input) = opts.input.clone() else {
        let project = build::project_here(NO_PROJECT)?;
        return Box::pin(check_declared_worlds(&project, &opts)).await;
    };
    let path = PathBuf::from(&input);
    // A directory names the project to check, as it does for `test` and
    // `format`; `wado.toml` then supplies the entries.
    if path.is_dir() {
        let project = build::project_at(&path, NO_PROJECT)?;
        return Box::pin(check_declared_worlds(&project, &opts)).await;
    }
    let project = load_nearest_manifest(&path, &Disk).map_err(CliExit::error)?;
    let world = check_world(opts.target_world.as_deref(), &path, project.as_ref());
    check_entry(&path, world, project, true, &opts, &mut Settled::default())
        .await
        .map(drop)
}

const NO_PROJECT: &str = "no wado.toml found; name a file to check \
                          (`wado check <file.wado>`) or a directory under a project";

/// Check every world `wado.toml` declares, selected the way `wado build`
/// selects its targets. Same analysis as a single file, once per entry.
async fn check_declared_worlds(
    project: &manifest::ProjectManifest,
    opts: &CheckOptions,
) -> Result<(), CliExit> {
    let mut targets = build::declared_worlds(project)?;
    if let Some(world_fq) = &opts.target_world {
        build::retain_world(&mut targets, world_fq)?;
    }
    if targets.is_empty() {
        return Err(CliExit::error(
            "no world to check; declare [package].lib or a [world] entry in wado.toml",
        ));
    }
    // Unused is a question about the package, which one entry cannot answer:
    // its siblings and its tests use what it leaves alone. With `--world`
    // narrowing the entries, the package's production code is unknown, so each
    // entry answers alone.
    let whole_package = opts.target_world.is_none();
    let mut entry_runs = Vec::with_capacity(targets.len());
    let mut settled = Settled::default();
    for target in &targets {
        let world = CheckWorld::of(target);
        let entry_project = load_nearest_manifest(&target.entry, &Disk).map_err(CliExit::error)?;
        // Each entry compiles from its own invocations, so its walk passes
        // over nothing another entry's settled.
        let mut walked = Settled::default();
        entry_runs.push(
            check_entry(
                &target.entry,
                world,
                entry_project,
                !whole_package,
                opts,
                &mut walked,
            )
            .await?,
        );
        settled.extend(walked);
    }
    if whole_package {
        Box::pin(check_package(project, &targets, &entry_runs, settled, opts)).await?;
    }
    Ok(())
}

/// Check the package rooted at `project` as one program
/// ([`wado_compiler::compile_package`]): its unused items, decided over every
/// member at once, and the members no target reaches, its tests. `entry_runs`
/// holds what each target's own check generated, and `settled` the modules
/// those checks walked, so a generator clause runs and warns once, in the
/// first walk that reaches its module.
async fn check_package(
    project: &manifest::ProjectManifest,
    targets: &[build::BuildTarget],
    entry_runs: &[InvocationIndex],
    mut settled: Settled,
    opts: &CheckOptions,
) -> Result<(), CliExit> {
    let root = &project.root;
    // The folded path a member is matched by, so `src/../lib.wado` names
    // `lib.wado`. A manifest entry outside the root is no member.
    let relative = |path: &Path| -> Result<Option<String>, CliExit> {
        let Ok(inside) = path.strip_prefix(root) else {
            return Ok(None);
        };
        let folded = WadoPath::of_host(inside)
            .map_err(|reason| CliExit::error(format!("{}: {reason}", path.display())))?
            .into_string();
        Ok(Some(folded).filter(|rel| rel != ".." && !rel.starts_with("../")))
    };
    // The members are the files `wado test` runs, and the entries, which a
    // `[test].exclude` may leave out of those.
    let mut files = discover::package_files(root, &test_filters)?;
    let mut members: Vec<String> = Vec::with_capacity(files.len());
    for file in &files {
        members.push(relative(file)?.expect("a package's members lie under its root"));
    }
    // Each entry's first check, by the folded path its member is matched by: the
    // name its check gave it, and what its generators recorded.
    let mut runs: IndexMap<String, (EntryName, InvocationIndex)> = IndexMap::new();
    let mut given_worlds: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (target, run) in targets.iter().zip(entry_runs) {
        if let Some(entry) = relative(&target.entry)? {
            give(&mut given_worlds, &entry, target.world());
            let name = entry_name(&target.entry).map_err(CliExit::error)?;
            runs.entry(entry).or_insert_with(|| (name, run.clone()));
        }
    }
    for entry in runs.keys() {
        if !members.contains(entry) {
            files.push(root.join(entry));
            members.push(entry.clone());
        }
    }
    let read_source = |file: &Path| {
        (Disk.read(file)).map_err(|e| CliExit::error(format!("{}: {e}", file.display())))
    };
    let mut read = Vec::with_capacity(files.len());
    for (file, member) in files.into_iter().zip(members) {
        let source = read_source(&file)?;
        // A generated module belongs to the module importing it, never a member
        // of its own: a Kiln output under the root would load once as each.
        if runs.contains_key(&member) || !wado_compiler::is_generated_source(&source) {
            let module = wado_compiler::parse(&source).ast;
            read.push((file, member, module));
        }
    }
    // A generator a clause names by path is given its world, wherever in the
    // package the clause lies: a file the tests leave out names it too.
    let mut left_out = Vec::new();
    for file in discover::package_files(root, &discover::no_filters)? {
        if read.iter().any(|(read_file, _, _)| *read_file == file) {
            continue;
        }
        let source = read_source(&file)?;
        if !wado_compiler::is_generated_source(&source) {
            left_out.push((file, wado_compiler::parse(&source).ast));
        }
    }
    let sources = (read.iter().map(|(file, _, module)| (file, module)))
        .chain(left_out.iter().map(|(file, module)| (file, module)));
    for (file, module) in sources {
        let dir = file.parent().expect("a package source names a file");
        let generators = (module.use_decls())
            .filter_map(|use_decl| use_decl.attributes.as_ref()?.generator_path());
        // A path the fold refuses is the compile's to report.
        let member = |path| relative(&dir.join(path)).ok().flatten();
        for generator in generators.filter_map(member) {
            give(&mut given_worlds, &generator, GENERATOR_WORLD_FQ);
        }
    }
    // A generator, checked on its own as the manifest's entries are: only its
    // own compile adapts `generate` to the request it takes. The package
    // compile judges a member naming its own world.
    for (file, member, _) in &read {
        // Past the manifest's entries, only a generator is given a world.
        if runs.contains_key(member) || !given_worlds.contains_key(member) {
            continue;
        }
        let world = CheckWorld::Target(GENERATOR_WORLD_FQ.to_string());
        let entry_project = load_nearest_manifest(file, &Disk).map_err(CliExit::error)?;
        let mut walked = Settled::default();
        let run = check_entry(file, world, entry_project, false, opts, &mut walked).await?;
        settled.extend(walked);
        let name = entry_name(file).map_err(CliExit::error)?;
        runs.insert(member.clone(), (name, run));
    }
    let package = wado_compiler::PackageSources {
        root: WadoPath::of_host(root)
            .map_err(|reason| CliExit::error(format!("{}: {reason}", root.display())))?,
        members: read.iter().map(|(_, member, _)| member.clone()).collect(),
        given_worlds,
    };
    let host = attach_manifest_and_component_deps(
        opts.knobs
            .host(root.clone())
            .with_dev_dependencies(DevDependencies::Imported),
        Some(project),
        root,
        Acquisition::Build,
    )
    .await
    .map_err(CliExit::error)?;
    let mut invocations = InvocationIndex::default();
    for (file, member, _) in &read {
        // `check_entry` names its entry by the path as given. Its generators
        // ran there, but what it reaches depends on is acquired for this host.
        if let Some((run_name, index)) = runs.get(member) {
            // The walk names what the member imports from the member's
            // directory, so the host must stand there too.
            let member_dir = file.parent().expect("a member names a file");
            let member_host = host.rebased(member_dir.to_path_buf());
            walk_acquiring(
                file,
                Some(run_name),
                root,
                &ClausePackage::default(),
                &member_host,
                &mut Settled::default(),
                index,
            )
            .await
            .map_err(|e| pipeline_exit(e, "check"))?;
            package.adopt_member_invocations(member, run_name, index, &mut invocations);
            continue;
        }
        run_member_pipeline(
            &package,
            member,
            file,
            &host,
            opts.knobs.no_cache,
            project,
            &mut settled,
            &mut invocations,
        )
        .await
        .map_err(|e| pipeline_exit(e, "check"))?;
    }
    host.settle_pins();
    let options = wado_compiler::CompilerOptions {
        log_level: Some(opts.knobs.log_level),
        lints: opts.knobs.lints,
        developer: opts.knobs.developer.clone(),
        invocations,
        ..Default::default()
    };
    // The test world, as `wado test` compiles each member: a member that is a
    // program of another world (a generator, a script) keeps its own exports.
    let world = CheckWorld::Target(TEST_WORLD.to_string());
    let failed = wado_compiler::compile_package(&host, package, analysis(world, options))
        .await
        .is_err();
    check_outcome(&host, failed, opts)
}

/// Give `member` `world`, its `@version` left out as a world named in source
/// leaves it out.
fn give(given_worlds: &mut BTreeMap<String, Vec<String>>, member: &str, world: &str) {
    let world = world.split_once('@').map_or(world, |(bare, _)| bare);
    let worlds = given_worlds.entry(member.to_string()).or_default();
    if !worlds.iter().any(|w| w == world) {
        worlds.push(world.to_string());
    }
}

/// Check `path` against `world`, under `manifest_pair`, the manifest nearest it.
/// `unused` reports the items this entry alone leaves unused. Answers what the
/// entry's generators recorded; `settled` gains the modules its walk reached.
async fn check_entry(
    path: &Path,
    world: CheckWorld,
    manifest_pair: Option<manifest::ProjectManifest>,
    unused: bool,
    opts: &CheckOptions,
    settled: &mut Settled,
) -> Result<InvocationIndex, CliExit> {
    // The pipeline a build runs, writes included. A route of its own would be a
    // second behaviour to hold in step with this one.
    let (source, host, invocations) =
        load_source(path, manifest_pair, &opts.knobs, "check", settled).await?;

    let failed = analyze(
        &source,
        entry_name(path).map_err(CliExit::error)?,
        &host,
        world,
        wado_compiler::CompilerOptions {
            log_level: Some(opts.knobs.log_level),
            lints: opts.knobs.lints,
            developer: opts.knobs.developer.clone(),
            unused_diagnostics: unused,
            invocations: invocations.clone(),
            ..Default::default()
        },
    )
    .await
    .is_err();
    check_outcome(&host, failed, opts)?;
    Ok(invocations)
}

/// Compile `source`, the entry `entry` that `host` loaded, under `world` and
/// `options` as far as a build reads and reports, its component discarded.
pub(crate) async fn analyze(
    source: &str,
    entry: EntryName,
    host: &FilesystemCompilerHost,
    world: CheckWorld,
    options: wado_compiler::CompilerOptions,
) -> Result<(), wado_compiler::CompileFailure> {
    wado_compiler::compile_with_options(source, host, entry, analysis(world, options))
        .await
        .map(drop)
}

/// `options` for a compile whose component is discarded, under `world`. At
/// `O0`: the optimization loop reports nothing, and on a large program it is
/// most of the run. The phases around it stay, so every diagnostic a build
/// produces still lands.
fn analysis(
    world: CheckWorld,
    options: wado_compiler::CompilerOptions,
) -> wado_compiler::CompilerOptions {
    let (target_world, lib_world) = world.options();
    wado_compiler::CompilerOptions {
        target_world,
        lib_world,
        opt_level: wado_compiler::OptLevel::O0,
        analysis_only: true,
        ..options
    }
}

/// How a check ends once `host` holds what it reported: an error fails it,
/// `failed` among them, and so does a Kiln warning unless `--warn` was given.
fn check_outcome(
    host: &FilesystemCompilerHost,
    failed: bool,
    opts: &CheckOptions,
) -> Result<(), CliExit> {
    if failed || host.has_errors() {
        return Err(CliExit::silent_failure(1));
    }
    let has_kiln_warnings = host
        .diagnostics()
        .into_iter()
        .any(|d| is_kiln_diagnostic(&d.code));
    if !opts.warn_only && has_kiln_warnings {
        return Err(CliExit::error(
            "wado check: Kiln integrity check failed — \
             see the warnings above. Pass --warn to keep warnings as warnings.",
        ));
    }
    Ok(())
}

/// The world `wado check` verifies the entry against.
pub(crate) enum CheckWorld {
    /// A well-known world and its entry-point contract.
    Target(String),
    /// The library world, named by this FQ: every `export fn` is a world export
    /// and none is required.
    Lib(String),
}

impl CheckWorld {
    /// The world `wado build` compiles `target` for.
    pub(crate) fn of(target: &build::BuildTarget) -> Self {
        match (&target.lib_world, &target.target_world) {
            (Some(fq), _) => Self::Lib(fq.clone()),
            (_, Some(fq)) => Self::Target(fq.clone()),
            (None, None) => unreachable!("a build target names exactly one world"),
        }
    }

    /// `(target_world, lib_world)` — the pair [`wado_compiler::CompilerOptions`]
    /// wants, of which exactly one is `Some`.
    fn options(self) -> (Option<String>, Option<String>) {
        match self {
            Self::Target(world) => (Some(world), None),
            Self::Lib(fq) => (None, Some(fq)),
        }
    }
}

/// The library FQ a check falls back to when no `[package]` names one.
/// Never emitted — `check` discards the component it builds.
const CHECK_LIB_WORLD: &str = "wado:check/check@0.0.0";

/// `--world` first, then the world whose `[world]` entry names this file, and
/// otherwise the library world: a module that is no world's entry is a library,
/// and demanding `export fn run` of one made `check` unusable on it (issue
/// #2059). A world its `export(World::name)` names is judged in any of them.
fn check_world(
    requested: Option<&str>,
    path: &Path,
    project: Option<&manifest::ProjectManifest>,
) -> CheckWorld {
    if let Some(world) = requested {
        return CheckWorld::Target(world.to_string());
    }
    if let Some(world) = project.and_then(|p| manifest::world_declaring(p, path)) {
        return CheckWorld::Target(world);
    }
    let fq = project
        .and_then(|p| p.manifest.package.as_ref())
        .and_then(|pkg| manifest::lib_world_fq(pkg).ok())
        .unwrap_or_else(|| CHECK_LIB_WORLD.to_string());
    CheckWorld::Lib(fq)
}

/// Not `KilnGeneratedRegenerated`: the check writes what it generates, so an
/// overwrite is what an edited input is supposed to produce.
fn is_kiln_diagnostic(code: &Code) -> bool {
    matches!(
        code,
        Code::KilnStaleCache
            | Code::KilnNoGeneratedModule
            | Code::KilnGeneratedModified
            | Code::KilnHeaderMismatch
    )
}
