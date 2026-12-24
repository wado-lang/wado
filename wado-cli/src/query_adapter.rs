use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use indexmap::{IndexMap, IndexSet};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

use serde_json::json;
use wado_lsp::host::discovery::{Disk, PackageFiles, absolute, absolute_existing};
use wado_lsp::host::package_sources::PackageSources;
use wado_lsp::{
    DefinitionResult, DocumentHighlight, HighlightKind, HoverResult, Position, ReferenceLocation,
};

use wado_compiler::kiln::{InvocationIndex, has_generated_marker};
use wado_compiler::reach_report::{ReachEntry, Subject};
use wado_compiler::use_declaration;
use wado_host::kiln::metadata::{METADATA_SUFFIX, load_at};
use wado_manifest::DevDependencies;
use wado_path_pattern::WadoPath;

use crate::args::CliExit;
use crate::compile::{
    Settled, attach_manifest_and_component_deps, attach_manifest_deps, load_nearest_manifest,
    maybe_run_pipeline, maybe_run_pipeline_for,
};
use crate::compiler_host::{FilesystemCompilerHost, StaleOutputs};
use crate::dep_component::Acquisition;
use crate::discover;
use crate::knobs::cores;
use crate::manifest::{ProjectManifest, package_root};
use crate::run_cache::RunCache;

/// The synthetic entry a query opens at its base directory. It is never read
/// from disk, and discovery must not import it back into itself.
const QUERY_ENTRY: &str = "__wado_query__.wado";

struct PreparedQuery {
    uri: String,
    engine: wado_lsp::Engine,
    host: FilesystemCompilerHost,
}

async fn prepare_query(filename: &str) -> Result<PreparedQuery, CliExit> {
    load_query(filename).await.map_err(CliExit::error)
}

/// What [`prepare_query`] does, failing with the bare reason, for a caller
/// that words the failure itself.
async fn load_query(filename: &str) -> Result<PreparedQuery, String> {
    let path = Path::new(filename);
    let source = Disk
        .read(path)
        .map_err(|e| format!("reading '{}': {e}", path.display()))?;

    // Derive every entry-relative fact — host base, manifest root, the kiln
    // pipeline's entry, and the loader's `decl_file` (via `Uri::to_filename`
    // of `uri`) — from one absolute path and one manifest load, the way
    // `wado compile` does. Mixing a relative path for the host with the
    // absolute path for the pipeline would seed the host's dependency index
    // from a different manifest root than the pipeline uses.
    let entry = absolute(path);
    let base = entry
        .parent()
        .map(std::path::Path::to_path_buf)
        .unwrap_or_default();
    let manifest_pair = load_nearest_manifest(&entry, &Disk).map_err(|e| e.to_string())?;
    let host = attach_manifest_and_component_deps(
        analysis_host(&base),
        manifest_pair.as_ref(),
        &base,
        Acquisition::Analysis,
    )
    .await?;
    let uri = wado_lsp::Uri::from_file_path(&entry).as_str().to_string();

    let mut engine = wado_lsp::Engine::new();
    let invocations = run_generators_for(&entry, &host, manifest_pair).await;
    engine.open_document_with_invocations(&uri, source, invocations);

    Ok(PreparedQuery { uri, engine, host })
}

/// Silent, dependency-seeded host based at `entry_file`'s directory — the
/// base `load_source` joins a generator's relative inputs against. Mirrors
/// how `wado compile` hosts an entry file, so generators resolve their inputs
/// identically on the query path. `manifest_pair` must be the one the pipeline
/// is given, so the host's dependency index and the pipeline share a single
/// manifest root, and `cache` is the query's, so each generator resolves once.
fn entry_host(
    entry_file: &Path,
    manifest_pair: Option<&ProjectManifest>,
    cache: Arc<RunCache>,
) -> FilesystemCompilerHost {
    let base = entry_file
        .parent()
        .map(std::path::Path::to_path_buf)
        .unwrap_or_default();
    let host = analysis_host(&base).with_shared_run_cache(cache);
    attach_manifest_deps(host, manifest_pair, &base)
}

/// The host a query analyzes through, based at `base`. A query reads tests as
/// readily as the body, so it imports the dev-dependencies `wado test` does.
/// It writes what the generators produce and deletes nothing.
fn analysis_host(base: &Path) -> FilesystemCompilerHost {
    FilesystemCompilerHost::silent(base.to_path_buf())
        .with_dev_dependencies(DevDependencies::Imported)
        .with_stale_outputs(StaleOutputs::Kept)
}

/// Run any kiln generators declared in `entry_file` natively (wasmtime) and
/// return the redirect index they produced, so a position/diagnostics query
/// resolves generated symbols even when no on-disk artifact existed before.
///
/// Writes generator outputs to disk exactly as `wado compile` does — the
/// pipeline is cache-aware, so a valid cache is reused rather than rebuilt.
/// Empty on any pipeline failure, which leaves every clause to the engine's
/// on-disk discovery.
async fn run_generators_for(
    entry_file: &Path,
    host: &FilesystemCompilerHost,
    manifest_pair: Option<ProjectManifest>,
) -> InvocationIndex {
    match maybe_run_pipeline(entry_file, host, false, manifest_pair).await {
        Ok(outcome) => outcome.invocations,
        Err(e) => {
            warn_generators_failed(&e.to_string());
            InvocationIndex::new()
        }
    }
}

fn warn_generators_failed(reason: &str) {
    eprintln!(
        "warning: kiln generators could not run ({reason}); \
         falling back to on-disk generated output"
    );
}

fn position_from_one_based(line: u32, column: u32) -> Position {
    Position {
        line: line.saturating_sub(1),
        character: column.saturating_sub(1),
    }
}

/// Write a SCIP index of every `.wado` file under `dir` to `output`. Each file
/// is analyzed as an entry of its own, so the references a file makes are
/// found whether or not anything imports it. Unfiltered by `[test]` /
/// `[format]`, as `references` is: only `excludes`, path patterns read from
/// the working directory as any on the command line is, leave a file out, so
/// one pattern reaches across the packages under `dir`.
pub async fn run_scip(dir: &str, output: &str, excludes: &[String]) -> Result<(), CliExit> {
    let root = absolute_existing(Path::new(dir))
        .map_err(|e| CliExit::error(format!("reading '{dir}': {e}")))?;
    let mut root_uri = wado_lsp::Uri::from_file_path(&root).as_str().to_string();
    // `/` already ends in the separator a child's URI follows the root with.
    if !root_uri.ends_with('/') {
        root_uri.push('/');
    }
    let mut files: Vec<_> = discover::discover_tree(&root, &discover::no_filters)?
        .into_iter()
        .flat_map(|pkg| pkg.files)
        .collect();
    if let Some(excludes) = discover::CommandLinePatterns::parse(&[], excludes)? {
        excludes.retain(&mut files)?;
    }
    files.sort();
    let slots = Arc::new(Semaphore::new(cores()));
    let mut analyses = JoinSet::new();
    for (order, file) in files.into_iter().enumerate() {
        let slot = Arc::clone(&slots)
            .acquire_owned()
            .await
            .expect("the scip semaphore is never closed");
        let root_uri = root_uri.clone();
        // Each file is its own analysis, the stdlib included, so they run a
        // core each; an engine is not `Send`, so each gets a runtime of its own.
        analyses.spawn_blocking(move || {
            let _slot = slot;
            let document = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|e| CliExit::error(format!("unable to create a scip runtime: {e}")))?
                .block_on(scip_document_of(&file, &root_uri));
            Ok::<_, CliExit>((order, document))
        });
    }
    let mut documents = Vec::new();
    while let Some(joined) = analyses.join_next().await {
        if let (order, Some(document)) = joined.expect("a scip analysis panicked")? {
            documents.push((order, document));
        }
    }
    documents.sort_by_key(|(order, _)| *order);
    let documents: Vec<_> = documents
        .into_iter()
        .map(|(_, document)| document)
        .collect();
    let index = wado_lsp::scip::encode_index(&root_uri, env!("CARGO_PKG_VERSION"), &documents);
    fs::write(output, index).map_err(|e| CliExit::error(format!("writing '{output}': {e}")))
}

/// One file that cannot load (a malformed manifest, say) costs its own
/// document, not the index.
async fn scip_document_of(file: &Path, root_uri: &str) -> Option<wado_lsp::scip::ScipDocument> {
    let prepared = match load_query(&file.to_string_lossy()).await {
        Ok(prepared) => prepared,
        Err(reason) => {
            eprintln!("warning: skipping '{}': {reason}", file.display());
            return None;
        }
    };
    let document = prepared
        .engine
        .scip_document(&prepared.uri, root_uri, &prepared.host)
        .await
        .expect("the document was just opened");
    Some(document)
}

pub async fn run_diagnostics(filename: &str, json_output: bool) -> Result<(), CliExit> {
    let prepared = prepare_query(filename).await?;
    let diagnostics = prepared
        .engine
        .diagnostics(&prepared.uri, &prepared.host)
        .await;

    if json_output {
        print_diagnostics_json(filename, &diagnostics);
    } else {
        print_diagnostics_text(filename, &diagnostics);
    }

    if diagnostics
        .iter()
        .any(|d| matches!(d.severity, wado_lsp::Severity::Error))
    {
        return Err(CliExit::silent_failure(1));
    }
    Ok(())
}

pub async fn run_references(
    filename: &str,
    line: u32,
    column: u32,
    include_declaration: bool,
    json_output: bool,
) -> Result<(), CliExit> {
    let prepared = prepare_query(filename).await?;
    let position = position_from_one_based(line, column);
    let refs = prepared
        .engine
        .references(&prepared.uri, position, include_declaration, &prepared.host)
        .await;

    if json_output {
        print_references_json(&refs);
    } else {
        print_references_text(&refs);
    }

    warn_on_compile_errors(&prepared.host, refs.is_empty());
    Ok(())
}

pub async fn run_definition(
    filename: &str,
    line: u32,
    column: u32,
    json_output: bool,
) -> Result<(), CliExit> {
    let prepared = prepare_query(filename).await?;
    let position = position_from_one_based(line, column);
    let result = prepared
        .engine
        .definition(&prepared.uri, position, &prepared.host)
        .await;

    if json_output {
        print_definition_json(result.as_ref());
    } else {
        print_definition_text(result.as_ref());
    }

    warn_on_compile_errors(&prepared.host, result.is_none());
    Ok(())
}

/// A synthetic-entry analysis context for a symbol-notation query.
struct SymbolQuery {
    parsed: wado_compiler::symbol_notation::SymbolNotation,
    engine: wado_lsp::Engine,
    host: FilesystemCompilerHost,
    uri: String,
}

/// A synthetic entry at a base directory, before anything is imported into it.
struct QueryEnv {
    host: FilesystemCompilerHost,
    base_dir: PathBuf,
    uri: String,
}

pub(crate) fn parse_notation(
    notation: &str,
) -> Result<wado_compiler::symbol_notation::SymbolNotation, CliExit> {
    let parsed = wado_compiler::symbol_notation::parse(notation)
        .map_err(|e| CliExit::error(format!("invalid symbol notation: {e}")))?;
    // Reject a module string that isn't a valid module path now, with a clean
    // error — otherwise `normalize_module_path` (here and in the loader) would
    // panic on it downstream.
    wado_compiler::module_path::try_normalize_module_path(&parsed.module)
        .map_err(|e| CliExit::error(format!("invalid module '{}': {e}", parsed.module)))?;
    Ok(parsed)
}

async fn query_env(base: &str) -> Result<QueryEnv, CliExit> {
    let base_dir = absolute(Path::new(base));
    // Synthetic entry: never read from disk (opened with explicit text), but
    // its directory anchors relative-module resolution at `base`. Its imports
    // come from the query, not source text, so there are no inline component
    // deps — pass empty source; manifest `[dependencies]` still resolve.
    let entry_path = base_dir.join(QUERY_ENTRY);
    let manifest_pair = load_nearest_manifest(&entry_path, &Disk).map_err(CliExit::error)?;
    let host = attach_manifest_and_component_deps(
        analysis_host(&base_dir),
        manifest_pair.as_ref(),
        &base_dir,
        Acquisition::Analysis,
    )
    .await
    .map_err(CliExit::error)?;
    let uri = wado_lsp::Uri::from_file_path(&entry_path)
        .as_str()
        .to_string();
    Ok(QueryEnv {
        host,
        base_dir,
        uri,
    })
}

/// Open an engine on a synthetic entry that `use`s each module in `imports`,
/// with the kiln redirect index [`run_module_generators`] built for them.
fn open_entry(uri: &str, imports: &[String], invocations: InvocationIndex) -> wado_lsp::Engine {
    let mut synthetic = String::new();
    for (i, module) in imports.iter().enumerate() {
        synthetic.push_str(&use_declaration(&format!("__wado_q{i}"), module));
    }
    let mut engine = wado_lsp::Engine::new();
    engine.open_document_with_invocations(uri, synthetic, invocations);
    engine
}

/// Run the generators that `modules` and what they import declare, and index
/// what they produced the way the loader sees each module when the synthetic
/// entry imports it. A module that is no file (`core:` / `wasi:` / a dependency
/// name) declares none. One whose generators cannot run is warned of, and its
/// clauses are left to the engine's on-disk discovery. Beside the index come the
/// directories the paths of the modules' invocations are spelled from.
async fn run_module_generators(
    modules: &[String],
    env: &QueryEnv,
) -> Result<(InvocationIndex, Vec<PathBuf>), CliExit> {
    let package = wado_compiler::PackageSources {
        root: WadoPath::of_host(&env.base_dir)
            .map_err(|reason| CliExit::error(format!("{}: {reason}", env.base_dir.display())))?,
        members: modules.to_vec(),
        given_worlds: BTreeMap::new(),
    };
    let mut invocations = InvocationIndex::new();
    // What earlier runs walked, by the root their paths are spelled from: a
    // package's, or outside one the module's own directory.
    let mut settled: IndexMap<PathBuf, Settled> = IndexMap::new();
    let mut failures: IndexSet<String> = IndexSet::new();
    for module in modules {
        let identity = package.member_identity(module);
        let file = absolute(&env.base_dir.join(&identity));
        if !file.is_file() {
            continue;
        }
        // A generator's relative inputs resolve against its declaring file's
        // directory, so its host is based there and not at `base_dir`. Host
        // and pipeline share one manifest load, anchored at the module.
        let dir = file.parent().expect("a module names a file");
        let root = package_root(dir, &Disk).unwrap_or_else(|| dir.to_path_buf());
        let settled = settled.entry(root.clone()).or_default();
        let project = match load_nearest_manifest(&file, &Disk) {
            Ok(project) => project,
            Err(e) => {
                failures.insert(format!("{}: {e}", root.display()));
                continue;
            }
        };
        let host = entry_host(&file, project.as_ref(), env.host.run_cache());
        let walked = settled.clone();
        let run = Box::pin(maybe_run_pipeline_for(
            &file,
            Some(&identity),
            &host,
            false,
            project,
            settled,
        ));
        match run.await {
            Ok(outcome) => {
                package.adopt_member_invocations(
                    module,
                    &identity,
                    &outcome.invocations,
                    &mut invocations,
                );
            }
            Err(e) => {
                // Its other clauses are left for the next module that imports them.
                *settled = walked;
                failures.insert(e.to_string());
            }
        }
    }
    for failure in &failures {
        warn_generators_failed(failure);
    }
    Ok((invocations, settled.into_keys().collect()))
}

/// The generator outputs the metadata on disk records. The engine's on-disk
/// discovery reads the same record, so a file is an output whether or not its
/// generator still runs.
struct RecordedOutputs {
    /// What the recorded paths are spelled from, as [`run_module_generators`]
    /// answers.
    roots: Vec<PathBuf>,
    /// The recorded paths, by the directory of the metadata.
    paths: IndexMap<PathBuf, Vec<String>>,
}

impl RecordedOutputs {
    /// Whether `file` is generated and metadata between it and one of the roots
    /// records it. A record outlives an output replaced by hand.
    fn holds(&mut self, file: &Path) -> bool {
        let recorded = self.roots.iter().any(|root| {
            file.ancestors()
                .skip(1)
                .take_while(|dir| dir.starts_with(root))
                .any(|dir| {
                    (self.paths.entry(dir.to_path_buf()))
                        .or_insert_with(|| recorded_in(dir))
                        .iter()
                        .any(|path| absolute(&root.join(path)) == file)
                })
        });
        recorded && fs::read_to_string(file).is_ok_and(|source| has_generated_marker(&source))
    }
}

/// The output paths each metadata file in `dir` records. One that cannot be
/// read records none, as the engine finds none through it.
fn recorded_in(dir: &Path) -> Vec<String> {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| {
            let name = entry.file_name();
            name.as_encoded_bytes()
                .ends_with(METADATA_SUFFIX.as_bytes())
        })
        .filter_map(|entry| load_at(entry.path()).ok().flatten())
        .flat_map(|metadata| metadata.outputs)
        .map(|output| output.path)
        .collect()
}

/// Build a single-module query context (the notation's module only). Used by
/// `definition` / `hover` / `document-highlight`.
async fn prepare_symbol_query(notation: &str, base: &str) -> Result<SymbolQuery, CliExit> {
    let parsed = parse_notation(notation)?;
    let env = query_env(base).await?;
    let modules = std::slice::from_ref(&parsed.module);
    let (invocations, _) = run_module_generators(modules, &env).await?;
    let engine = open_entry(&env.uri, modules, invocations);
    Ok(SymbolQuery {
        parsed,
        engine,
        host: env.host,
        uri: env.uri,
    })
}

/// Build a workspace query context for `references`: the synthetic entry `use`s
/// the target module plus every `.wado` under `base`, so use→def edges from
/// sibling files are recorded.
async fn prepare_references_query(notation: &str, base: &str) -> Result<SymbolQuery, CliExit> {
    let parsed = parse_notation(notation)?;
    let env = query_env(base).await?;
    let loadable = workspace_module_specs(&env.base_dir)?;
    let (engine, _) = open_workspace(&env, loadable, Some(&parsed.module)).await?;
    Ok(SymbolQuery {
        parsed,
        engine,
        host: env.host,
        uri: env.uri,
    })
}

/// Every `.wado` of the package at `base`, analyzed as one, for an edit that
/// reaches wherever the target `module` is used: the engine, its host, the URI
/// of its synthetic entry, and the package's Markdown files. Unlike a query,
/// which answers for what analyzes, an edit refuses a workspace that leaves a
/// file out, since what that file names would go unedited.
pub(crate) async fn open_package_for_edit(
    base: &str,
    module: &str,
) -> Result<
    (
        wado_lsp::Engine,
        FilesystemCompilerHost,
        String,
        Vec<PathBuf>,
    ),
    CliExit,
> {
    let env = query_env(base).await?;
    let sources = package_sources(&env.base_dir)?;
    let (engine, dropped) = open_workspace(&env, sources.modules, Some(module)).await?;
    if !dropped.is_empty() {
        return Err(CliExit::error(
            "the files above do not analyze, and an edit would miss what they name",
        ));
    }
    Ok((engine, env.host, env.uri, sources.markdown))
}

/// An engine on `env`'s entry importing `target`, when given, and every module
/// of `loadable` that the analysis completes with. An analysis an error stopped
/// answers for part of the workspace, so the files the errors name are left
/// out and the rest analyzed again. Where the errors name none of them, the
/// files are probed one by one, since two can disagree only together: two
/// Kiln clauses reading one schema with different options, say, which separate
/// programs may hold. What is left out, and an error no file answers for, are
/// warned of, since either leaves the answer short. The engine comes back with
/// the specs of the files left out.
///
/// A generator's output is loaded for the module importing it, never as one of
/// its own, which would make its declarations two. So it can be no target.
async fn open_workspace(
    env: &QueryEnv,
    mut loadable: Vec<String>,
    target: Option<&str>,
) -> Result<(wado_lsp::Engine, Vec<String>), CliExit> {
    loadable.retain(|spec| Some(spec.as_str()) != target);
    let (invocations, roots) =
        run_module_generators(&imports_with_target(target, &loadable), env).await?;
    let mut recorded = RecordedOutputs {
        roots,
        paths: IndexMap::new(),
    };
    let mut is_output = |spec: &str| recorded.holds(&absolute(&env.base_dir.join(spec)));
    if let Some(target) = target.filter(|target| is_output(target)) {
        return Err(CliExit::error(format!(
            "`{target}` is generated, so it is no module of its own: \
             name a use of it by position instead"
        )));
    }
    loadable.retain(|spec| !is_output(spec));
    let mut dropped = Vec::new();
    loop {
        let engine = open_entry(
            &env.uri,
            &imports_with_target(target, &loadable),
            invocations.clone(),
        );
        let errors = engine.analysis_errors(&env.uri, &env.host).await;
        if errors.is_empty() {
            warn_left_out(&dropped);
            return Ok((engine, dropped));
        }
        let mut failing: Vec<String> = loadable
            .iter()
            .filter(|spec| {
                errors
                    .iter()
                    .flatten()
                    .any(|file| names_spec(&env.base_dir, file, spec))
            })
            .cloned()
            .collect();
        if failing.is_empty() {
            for spec in &loadable {
                if !file_analyzes(&env.base_dir, &env.host, spec).await {
                    failing.push(spec.clone());
                }
            }
        }
        if failing.is_empty() {
            warn_left_out(&dropped);
            eprintln!(
                "warning: the analysis stops on an error no single file causes, so the \
                 result may be incomplete; `wado check` reports why"
            );
            return Ok((engine, dropped));
        }
        loadable.retain(|spec| !failing.contains(spec));
        dropped.extend(failing);
    }
}

/// A module left out is neither searched nor counted as a user, so a result
/// may list fewer uses than there are.
fn warn_left_out(dropped: &[String]) {
    if dropped.is_empty() {
        return;
    }
    eprintln!(
        "warning: {} files report errors in the workspace analysis and are left out of the result:",
        dropped.len()
    );
    for spec in dropped {
        eprintln!("  {spec}");
    }
}

/// Whether the diagnostic `file`, absolute or relative to `base_dir`, is the
/// module `spec` names.
fn names_spec(base_dir: &Path, file: &str, spec: &str) -> bool {
    let relative = Path::new(file)
        .strip_prefix(base_dir)
        .unwrap_or(Path::new(file));
    WadoPath::of_host(relative).is_ok_and(|path| path.as_str() == spec)
}

/// `[target, ...extra]` with `target` first and any duplicate of it dropped.
fn imports_with_target(target: Option<&str>, extra: &[String]) -> Vec<String> {
    target
        .map(str::to_string)
        .into_iter()
        .chain(extra.iter().filter(|s| Some(s.as_str()) != target).cloned())
        .collect()
}

/// Whether `spec` analyzes on its own (imported into a throwaway entry).
async fn file_analyzes(base_dir: &Path, host: &FilesystemCompilerHost, spec: &str) -> bool {
    let uri = wado_lsp::Uri::from_file_path(&base_dir.join("__wado_probe__.wado"))
        .as_str()
        .to_string();
    let mut engine = wado_lsp::Engine::new();
    engine.open_document(&uri, use_declaration("__p", spec));
    engine.analysis_errors(&uri, host).await.is_empty()
}

/// Relative module specs (`./sub/x.wado`) for every `.wado` file under `root`,
/// the packages nested there included, sorted: what a query reads. Unfiltered
/// by `[test]` / `[format]`: a fixture those sections exclude is still a place
/// a symbol is used. The queried module itself is imported by
/// [`imports_with_target`] whatever this returns.
fn workspace_module_specs(root: &Path) -> Result<Vec<String>, CliExit> {
    let files = discover::discover_tree(root, &discover::no_filters)?
        .into_iter()
        .flat_map(|pkg| pkg.files);
    Ok(module_specs(root, files))
}

/// The files of the package at `root` alone, which an edit reads, and `wado
/// lsp` lists for one: its modules as [`workspace_module_specs`] names them,
/// and its Markdown. A package nested inside is one of its own, with
/// dependencies this one lacks.
pub(crate) fn package_sources(root: &Path) -> Result<PackageSources, CliExit> {
    let (files, markdown) = discover::package_sources(root, &discover::no_filters)?;
    Ok(PackageSources {
        modules: module_specs(root, files),
        markdown,
    })
}

/// The specs, sorted, of `files` under `root`, the synthetic entry left out.
fn module_specs(root: &Path, files: impl IntoIterator<Item = PathBuf>) -> Vec<String> {
    let entry = root.join(QUERY_ENTRY);
    let mut specs: Vec<String> = files
        .into_iter()
        .filter(|p| *p != entry)
        .filter_map(|p| {
            let rel = p
                .strip_prefix(root)
                .expect("discovery yields paths under the root it walked");
            // A file no Wado path names is no module a `use` reaches.
            WadoPath::of_host(rel).ok().map(WadoPath::into_string)
        })
        .collect();
    specs.sort();
    specs
}

/// Report a failed symbol resolution on stderr. For a missing symbol, list the
/// module's public symbols as suggestions.
fn report_symbol_error(
    parsed: &wado_compiler::symbol_notation::SymbolNotation,
    reason: &wado_lsp::SymbolQueryError,
) {
    match reason {
        wado_lsp::SymbolQueryError::NotFound { available } => {
            let (subject, listing) = match &parsed.receiver {
                Some(r) => (
                    format!("no member '{}' on {}", parsed.member, r.type_name),
                    format!("members of {}", r.type_name),
                ),
                None => (
                    format!("no symbol '{}' in {}", parsed.member, parsed.module),
                    format!("public symbols in {}", parsed.module),
                ),
            };
            eprintln!("warning: {subject}");
            if available.is_empty() {
                eprintln!("note: none found");
            } else {
                eprintln!("note: {listing}:");
                for name in available {
                    eprintln!("  {name}");
                }
            }
        }
        other => eprintln!("warning: {other}"),
    }
}

/// Print a by-symbol query result, or — on error — print an empty result and
/// the failure reason (with suggestions). Shared by every `run_*_by_symbol`.
fn emit_symbol_result<T>(
    parsed: &wado_compiler::symbol_notation::SymbolNotation,
    result: Result<T, wado_lsp::SymbolQueryError>,
    on_ok: impl FnOnce(T),
    on_empty: impl FnOnce(),
) {
    match result {
        Ok(value) => on_ok(value),
        Err(reason) => {
            on_empty();
            report_symbol_error(parsed, &reason);
        }
    }
}

/// Resolve a symbol notation (`MODULE#SYMBOL`) to its definition location.
/// Mirrors [`run_definition`] output.
pub async fn run_definition_by_symbol(
    notation: &str,
    base: &str,
    public_only: bool,
    json_output: bool,
) -> Result<(), CliExit> {
    let q = prepare_symbol_query(notation, base).await?;
    let result = q
        .engine
        .definition_by_symbol(&q.uri, &q.parsed, public_only, &q.host)
        .await;
    emit_symbol_result(
        &q.parsed,
        result,
        |def| {
            if json_output {
                print_definition_json(Some(&def));
            } else {
                print_definition_text(Some(&def));
            }
        },
        || {
            if json_output {
                print_definition_json(None);
            } else {
                print_definition_text(None);
            }
        },
    );
    Ok(())
}

/// Find all references to a symbol notation. Mirrors [`run_references`] output.
pub async fn run_references_by_symbol(
    notation: &str,
    base: &str,
    include_declaration: bool,
    public_only: bool,
    json_output: bool,
) -> Result<(), CliExit> {
    // References span the whole workspace, so load every `.wado` under `base`.
    let q = prepare_references_query(notation, base).await?;
    let result = q
        .engine
        .references_by_symbol(&q.uri, &q.parsed, include_declaration, public_only, &q.host)
        .await;
    emit_symbol_result(
        &q.parsed,
        result,
        |refs| {
            if json_output {
                print_references_json(&refs);
            } else {
                print_references_text(&refs);
            }
        },
        || {
            if json_output {
                print_references_json(&[]);
            } else {
                print_references_text(&[]);
            }
        },
    );
    Ok(())
}

/// Highlight occurrences of a symbol notation within its defining module.
/// Mirrors [`run_document_highlight`] output, using the defining module's URI.
pub async fn run_document_highlight_by_symbol(
    notation: &str,
    base: &str,
    public_only: bool,
    json_output: bool,
) -> Result<(), CliExit> {
    let q = prepare_symbol_query(notation, base).await?;
    let result = q
        .engine
        .document_highlight_by_symbol(&q.uri, &q.parsed, public_only, &q.host)
        .await;
    emit_symbol_result(
        &q.parsed,
        result,
        |(def_uri, highlights)| {
            if json_output {
                print_highlights_json(&highlights);
            } else {
                print_highlights_text(&uri_to_display(&def_uri), &highlights);
            }
        },
        || {
            if json_output {
                print_highlights_json(&[]);
            } else {
                print_highlights_text("", &[]);
            }
        },
    );
    Ok(())
}

pub async fn run_document_highlight(
    filename: &str,
    line: u32,
    column: u32,
    json_output: bool,
) -> Result<(), CliExit> {
    let prepared = prepare_query(filename).await?;
    let position = position_from_one_based(line, column);
    let highlights = prepared
        .engine
        .document_highlight(&prepared.uri, position, &prepared.host)
        .await;

    if json_output {
        print_highlights_json(&highlights);
    } else {
        print_highlights_text(filename, &highlights);
    }

    warn_on_compile_errors(&prepared.host, highlights.is_empty());
    Ok(())
}

pub async fn run_hover(
    filename: &str,
    line: u32,
    column: u32,
    public_only: bool,
    json_output: bool,
) -> Result<(), CliExit> {
    let prepared = prepare_query(filename).await?;
    let position = position_from_one_based(line, column);
    let result = prepared
        .engine
        .hover_with(&prepared.uri, position, public_only, &prepared.host)
        .await;

    if json_output {
        print_hover_json(result.as_ref());
    } else {
        print_hover_text(result.as_ref());
    }

    warn_on_compile_errors(&prepared.host, result.is_none());
    Ok(())
}

/// Show the signature of a symbol named by notation. Mirrors [`run_hover`].
pub async fn run_hover_by_symbol(
    notation: &str,
    base: &str,
    public_only: bool,
    json_output: bool,
) -> Result<(), CliExit> {
    let q = prepare_symbol_query(notation, base).await?;
    let result = q
        .engine
        .hover_by_symbol(&q.uri, &q.parsed, public_only, &q.host)
        .await;
    emit_symbol_result(
        &q.parsed,
        result,
        |hover| {
            if json_output {
                print_hover_json(Some(&hover));
            } else {
                print_hover_text(Some(&hover));
            }
        },
        || {
            if json_output {
                print_hover_json(None);
            } else {
                print_hover_text(None);
            }
        },
    );
    Ok(())
}

/// Report each path-scoped declaration and module bound of the modules under
/// `dir`, or only what bounds the declaration `notation` names, or only those
/// admitting the module at `from`. Both name a module by its path in the
/// package.
///
/// A reach admits modules anywhere in its package, so the whole package is
/// loaded, and the report is narrowed to `dir` after.
pub async fn run_reach(
    dir: &str,
    notation: Option<&str>,
    from: Option<&str>,
    json_output: bool,
) -> Result<(), CliExit> {
    let parsed = notation.map(parse_notation).transpose()?;
    let dir =
        absolute_existing(Path::new(dir)).map_err(|e| CliExit::error(format!("{dir}: {e}")))?;
    let root = package_root(&dir, &Disk).unwrap_or_else(|| dir.clone());
    let env = query_env(&root.to_string_lossy()).await?;
    let from = from
        .map(|from| package_module(&env.base_dir, from))
        .transpose()?;
    let target = parsed.as_ref().map(|parsed| parsed.module.as_str());
    let loadable = workspace_module_specs(&env.base_dir)?;
    let (engine, dropped) = open_workspace(&env, loadable, target).await?;
    let mut entries = match engine
        .reach_report(&env.uri, parsed.as_ref(), &dropped, &env.host)
        .await
    {
        Ok(entries) => entries,
        Err(reason) => {
            if let Some(parsed) = &parsed {
                report_symbol_error(parsed, &reason);
            }
            Vec::new()
        }
    };
    if parsed.is_none() {
        let under = dir
            .strip_prefix(&env.base_dir)
            .expect("a package root encloses its directories");
        let under = WadoPath::of_host(under).map_err(|e| CliExit::error(format!("{e}")))?;
        entries.retain(|entry| {
            WadoPath::parse(&entry.module).is_ok_and(|module| under.contains(&module))
        });
    }
    if let Some(from) = &from {
        entries.retain(|entry| entry.reaches.iter().any(|path| path == from));
    }
    if json_output {
        print_reach_json(&entries);
    } else {
        print_reach_text(&entries);
    }
    warn_on_compile_errors(&env.host, entries.is_empty());
    Ok(())
}

/// `path`, relative to the package at `root`, as the report spells a module of
/// it: the module's path in the package.
fn package_module(root: &Path, path: &str) -> Result<String, CliExit> {
    let missing = || {
        CliExit::error(format!(
            "--from {path}: no such module in the package at {}",
            root.display()
        ))
    };
    let resolved = absolute(&root.join(path));
    if !resolved.exists() {
        return Err(missing());
    }
    let relative = resolved.strip_prefix(root).map_err(|_| missing())?;
    let module = WadoPath::of_host(relative)
        .map_err(|_| missing())?
        .into_string();
    if !package_sources(root)?.modules.contains(&module) {
        return Err(missing());
    }
    Ok(module)
}

fn print_reach_json(entries: &[ReachEntry]) {
    let json_entries: Vec<serde_json::Value> = entries
        .iter()
        .map(|entry| {
            let mut value = json!({
                "kind": match entry.subject {
                    Subject::Declaration { .. } => "declaration",
                    Subject::Bound => "bound",
                },
                "module": entry.module,
                "line": entry.line,
                "written": entry.written,
                "reaches": entry.reaches,
                "used_by": entry.used_by,
                "unused": entry.unused().collect::<Vec<_>>(),
                "unmatched": entry.unmatched,
            });
            if let Subject::Declaration { name, .. } = &entry.subject {
                value["name"] = json!(name);
            }
            value
        })
        .collect();
    println!("{}", serde_json::to_string_pretty(&json_entries).unwrap());
}

fn print_reach_text(entries: &[ReachEntry]) {
    if entries.is_empty() {
        println!("No path-scoped reaches.");
        return;
    }
    let list = |paths: &[String]| {
        if paths.is_empty() {
            "(none)".to_string()
        } else {
            paths.join(", ")
        }
    };
    for entry in entries {
        let (own, within) = entry
            .written
            .split_first()
            .expect("an entry writes its reach");
        match &entry.subject {
            Subject::Declaration { name, .. } => {
                println!("{}:{} {name} {own}", entry.module, entry.line);
            }
            Subject::Bound => println!("{}:{} {own}", entry.module, entry.line),
        }
        for bound in within {
            println!("  within: {bound}");
        }
        println!("  reaches: {}", list(&entry.reaches));
        println!("  used by: {}", list(&entry.used_by));
        let unused: Vec<&str> = entry.unused().collect();
        if !unused.is_empty() {
            println!("  unused: {}", unused.join(", "));
        }
        for path in &entry.unmatched {
            println!("  matches nothing: {path}");
        }
    }
}

/// An empty position-based result is ambiguous (cursor on nothing vs.
/// symbol table never populated). Surface the underlying errors so the
/// user doesn't need to re-run `wado query diagnostics` to find out.
fn warn_on_compile_errors(host: &FilesystemCompilerHost, result_was_empty: bool) {
    if !result_was_empty || !host.has_errors() {
        return;
    }
    eprintln!("warning: result may be incomplete due to compile errors:");
    for d in host.diagnostics() {
        if !matches!(d.severity, wado_compiler::Severity::Error) {
            continue;
        }
        let location = d
            .span
            .as_ref()
            .map(|s| format!("{}:{}:{}", s.file, s.line, s.column))
            .unwrap_or_else(|| "<unknown>".to_string());
        eprintln!("  {location}: {}", d.message);
    }
}

fn severity_str(s: wado_lsp::Severity) -> &'static str {
    match s {
        wado_lsp::Severity::Error => "error",
        wado_lsp::Severity::Warning => "warning",
        wado_lsp::Severity::Information => "information",
        wado_lsp::Severity::Hint => "hint",
    }
}

fn print_diagnostics_json(filename: &str, diagnostics: &[wado_lsp::Diagnostic]) {
    let json_diags: Vec<serde_json::Value> = diagnostics
        .iter()
        .map(|d| {
            json!({
                "file": filename,
                "range": {
                    "start": { "line": d.range.start.line, "character": d.range.start.character },
                    "end": { "line": d.range.end.line, "character": d.range.end.character },
                },
                "severity": severity_str(d.severity),
                "code": d.code,
                "message": d.message,
            })
        })
        .collect();
    println!("{}", serde_json::to_string_pretty(&json_diags).unwrap());
}

fn print_diagnostics_text(filename: &str, diagnostics: &[wado_lsp::Diagnostic]) {
    if diagnostics.is_empty() {
        println!("No diagnostics.");
        return;
    }
    for d in diagnostics {
        let severity = match d.severity {
            wado_lsp::Severity::Error => "error",
            wado_lsp::Severity::Warning => "warning",
            wado_lsp::Severity::Information => "info",
            wado_lsp::Severity::Hint => "hint",
        };
        println!(
            "{}:{}:{}: {}: {} [{}]",
            filename,
            d.range.start.line + 1,
            d.range.start.character + 1,
            severity,
            d.message,
            d.code,
        );
    }
}

/// The path a URI names, for human-readable output. Decodes percent-escapes
/// so the printed path matches what the user would type, not the wire form.
fn uri_to_display(uri: &str) -> String {
    wado_lsp::Uri::new(uri).to_filename()
}

fn print_references_json(refs: &[ReferenceLocation]) {
    let json_refs: Vec<serde_json::Value> = refs
        .iter()
        .map(|r| {
            json!({
                "uri": r.uri,
                "range": {
                    "start": { "line": r.range.start.line, "character": r.range.start.character },
                    "end": { "line": r.range.end.line, "character": r.range.end.character },
                },
            })
        })
        .collect();
    println!("{}", serde_json::to_string_pretty(&json_refs).unwrap());
}

fn print_references_text(refs: &[ReferenceLocation]) {
    if refs.is_empty() {
        println!("No references.");
        return;
    }
    for r in refs {
        println!(
            "{}:{}:{}",
            uri_to_display(&r.uri),
            r.range.start.line + 1,
            r.range.start.character + 1,
        );
    }
}

fn print_definition_json(result: Option<&DefinitionResult>) {
    let value = match result {
        Some(r) => json!({
            "uri": r.uri,
            "range": {
                "start": { "line": r.range.start.line, "character": r.range.start.character },
                "end": { "line": r.range.end.line, "character": r.range.end.character },
            },
        }),
        None => serde_json::Value::Null,
    };
    println!("{}", serde_json::to_string_pretty(&value).unwrap());
}

fn print_definition_text(result: Option<&DefinitionResult>) {
    match result {
        Some(r) => println!(
            "{}:{}:{}",
            uri_to_display(&r.uri),
            r.range.start.line + 1,
            r.range.start.character + 1,
        ),
        None => println!("No definition."),
    }
}

/// Strip the ```` ```wado ```` code fence from a hover value for terminal output.
fn hover_plaintext(value: &str) -> String {
    value
        .trim()
        .trim_prefix("```wado")
        .trim_prefix('\n')
        .trim_suffix("```")
        .trim()
        .to_string()
}

fn print_hover_text(result: Option<&HoverResult>) {
    match result {
        Some(h) => println!("{}", hover_plaintext(&h.contents.value)),
        None => println!("No hover."),
    }
}

fn print_hover_json(result: Option<&HoverResult>) {
    let value = match result {
        Some(h) => serde_json::to_value(h).unwrap_or(serde_json::Value::Null),
        None => serde_json::Value::Null,
    };
    println!("{}", serde_json::to_string_pretty(&value).unwrap());
}

fn highlight_kind_str(kind: HighlightKind) -> &'static str {
    match kind {
        HighlightKind::Text => "text",
        HighlightKind::Read => "read",
        HighlightKind::Write => "write",
    }
}

fn print_highlights_json(highlights: &[DocumentHighlight]) {
    let json_hl: Vec<serde_json::Value> = highlights
        .iter()
        .map(|h| {
            json!({
                "range": {
                    "start": { "line": h.range.start.line, "character": h.range.start.character },
                    "end": { "line": h.range.end.line, "character": h.range.end.character },
                },
                "kind": highlight_kind_str(h.kind),
            })
        })
        .collect();
    println!("{}", serde_json::to_string_pretty(&json_hl).unwrap());
}

fn print_highlights_text(filename: &str, highlights: &[DocumentHighlight]) {
    if highlights.is_empty() {
        println!("No highlights.");
        return;
    }
    for h in highlights {
        println!(
            "{}:{}:{}: {}",
            filename,
            h.range.start.line + 1,
            h.range.start.character + 1,
            highlight_kind_str(h.kind),
        );
    }
}

pub async fn run_inlay_hints(filename: &str, json_output: bool) -> Result<(), CliExit> {
    let prepared = prepare_query(filename).await?;
    let hints = prepared
        .engine
        .inlay_hints(
            &prepared.uri,
            wado_lsp::Range::WHOLE_DOCUMENT,
            &prepared.host,
        )
        .await;
    let source = prepared
        .engine
        .get_document(&prepared.uri)
        .expect("prepare_query opened the document");

    if json_output {
        print_inlay_hints_json(filename, &hints);
    } else {
        print_inlay_hints_text(source, prepared.engine.position_encoding(), &hints);
    }

    warn_on_compile_errors(&prepared.host, hints.is_empty());
    Ok(())
}

fn inlay_hint_kind_str(kind: wado_lsp::InlayHintKind) -> &'static str {
    match kind {
        wado_lsp::InlayHintKind::Type => "type",
        wado_lsp::InlayHintKind::Parameter => "parameter",
    }
}

fn print_inlay_hints_json(filename: &str, hints: &[wado_lsp::InlayHint]) {
    let json_hints: Vec<serde_json::Value> = hints
        .iter()
        .map(|h| {
            let mut hint = json!({
                "file": filename,
                "position": { "line": h.position.line, "character": h.position.character },
                "label": h.label,
                "kind": inlay_hint_kind_str(h.kind),
            });
            // Absent, not null: the wire omits an unset padding flag, and this
            // output is here to show what the client receives.
            for (key, flag) in [
                ("paddingLeft", h.padding_left),
                ("paddingRight", h.padding_right),
            ] {
                if let Some(flag) = flag {
                    hint[key] = flag.into();
                }
            }
            hint
        })
        .collect();
    println!("{}", serde_json::to_string_pretty(&json_hints).unwrap());
}

/// Print every line that carries a hint, with the hints spliced in at the
/// anchors the client would render them at.
fn print_inlay_hints_text(
    source: &str,
    encoding: wado_lsp::PositionEncoding,
    hints: &[wado_lsp::InlayHint],
) {
    if hints.is_empty() {
        println!("No inlay hints.");
        return;
    }
    let lines: Vec<&str> = source.lines().collect();
    let mut by_line: BTreeMap<u32, Vec<&wado_lsp::InlayHint>> = BTreeMap::new();
    for hint in hints {
        by_line.entry(hint.position.line).or_default().push(hint);
    }
    for (index, mut anchored) in by_line {
        let line = lines.get(index as usize).copied().unwrap_or_default();
        let mut rendered = line.to_string();
        // Right to left, so each splice leaves the offsets still to come valid.
        anchored.sort_by_key(|h| Reverse(h.position.character));
        for hint in anchored {
            let byte =
                wado_lsp::text::character_to_byte_offset(line, hint.position.character, encoding);
            rendered.insert_str(byte, &format!("‹{}›", hint.label));
        }
        println!("{:>5} | {rendered}", index + 1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    use crate::discover::fixture::{git_init, touch};

    fn specs(root: &Path) -> BTreeSet<String> {
        workspace_module_specs(root).unwrap().into_iter().collect()
    }

    // `references` spans the workspace, so a nested `wado.toml` is a package
    // boundary to recurse through, not to stop at.
    #[test]
    fn a_subpackage_is_still_part_of_the_workspace() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        touch(&root.join("a.wado"));
        touch(&root.join("pkg/wado.toml"));
        touch(&root.join("pkg/b.wado"));

        assert_eq!(
            specs(root),
            ["./a.wado", "./pkg/b.wado"]
                .iter()
                .map(ToString::to_string)
                .collect()
        );
    }

    // Importing the synthetic entry back into itself would be a cycle. Only its
    // one path is the entry; the name is free for real source deeper in.
    #[test]
    fn the_synthetic_entry_is_not_imported() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        touch(&root.join(QUERY_ENTRY));
        touch(&root.join("a.wado"));
        touch(&root.join("pkg").join(QUERY_ENTRY));

        assert_eq!(
            specs(root),
            ["./a.wado", &format!("./pkg/{QUERY_ENTRY}")]
                .iter()
                .map(ToString::to_string)
                .collect()
        );
    }

    // Discovery now shares the walker, so `.gitignore` prunes here too.
    #[test]
    fn a_gitignored_file_is_not_in_the_workspace() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        git_init(root);
        touch(&root.join("a.wado"));
        touch(&root.join("target/gen.wado"));
        fs::write(root.join(".gitignore"), "target/\n").unwrap();

        assert_eq!(specs(root), ["./a.wado".to_string()].into_iter().collect());
    }

    // `[test]` / `[format]` exclude must not reach `references`: a fixture the
    // formatter skips is still a place a symbol is used.
    #[test]
    fn a_manifest_excluded_file_is_still_in_the_workspace() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::write(
            root.join("wado.toml"),
            "[package]\nnamespace = \"acme\"\nname = \"p\"\nversion = \"0.0.0\"\n\n[test]\nexclude = [\"fixtures/**\"]\n\n[format]\nexclude = [\"fixtures/**\"]\n",
        )
        .unwrap();
        touch(&root.join("fixtures/x.wado"));

        assert!(specs(root).contains("./fixtures/x.wado"));
    }

    // The queried module is imported whatever discovery says, so a target that
    // is gitignored — or inside a submodule — still resolves.
    #[test]
    fn the_target_is_imported_even_when_discovery_drops_it() {
        let imports = imports_with_target(Some("./ignored/t.wado"), &["./a.wado".to_string()]);
        assert_eq!(imports, vec!["./ignored/t.wado", "./a.wado"]);
    }
}
