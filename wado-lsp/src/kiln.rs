//! The Kiln pre-pass for one document: collect the inline `with { generator }`
//! clauses of the entry and every module it imports, check their options
//! ([`options`]), and resolve the consume-only invocation index (WEP
//! 2026-04-12 §"Consume-only mode").
//!
//! No LSP host can run a generator component, so it cannot re-derive the hashes
//! `<output_dir>/<primary>.kiln.json` records. Redirects therefore trust that
//! artifact and fire on any drift; verifying drift is `wado check`'s job.

mod options;

use std::path::{Path, PathBuf};

use wado_compiler::ast::{AstIdSpace, Item, Module};
use wado_compiler::kiln::metadata::{METADATA_VERSION, Metadata, metadata_filename};
use wado_compiler::kiln::{
    InvocationIndex, InvocationPath, Unloaded, harvest_module_graph, remap_decl_files,
};
use wado_compiler::{Code, CompilerHost, Diagnostic, DiagnosticSpan, Severity};

use crate::host::discovery::absolute;

/// The redirect index the loader resolves `use … from "<schema>"` through,
/// with every clause and its options checked along the way.
///
/// `override_index` is the index a runtime-backed host built by actually
/// running the generators. It replaces the on-disk discovery, but not the
/// checks: those describe the source the user is editing, so they hold
/// whoever produced the index.
///
/// **Contract**: `entry_filename` and `entry_ast` must be the same filename and
/// bytes the caller then passes to `wado_compiler::load` — otherwise the
/// redirect lookup misses and the spans emitted here name nothing.
pub async fn prepare_invocations<H: CompilerHost>(
    entry_filename: &str,
    entry_ast: &Module,
    override_index: Option<InvocationIndex>,
    host: &H,
) -> InvocationIndex {
    let entry_path = Path::new(entry_filename);
    let Some(manifest_root) = nearest_manifest_dir(entry_path, host).await else {
        return override_index.unwrap_or_default();
    };

    // What generated code reaches is walked once the index says where it was
    // written, so the walk repeats until the index it finds is the one it
    // walked with, as a build's rounds do. It takes no round limit: it runs
    // no generator, so it ends where the outputs on disk do, however many
    // rounds the build that wrote them was allowed.
    // A supplied index replaces the outputs on disk, so nothing is read from
    // there, and its walk is the only one.
    let outputs = match override_index {
        Some(_) => Outputs::Supplied,
        None => Outputs::OnDisk,
    };
    let mut index = override_index.clone().unwrap_or_default();
    loop {
        let round = walk_round(
            entry_filename,
            entry_ast,
            &manifest_root,
            &index,
            outputs,
            host,
        )
        .await;
        let settled = match outputs {
            Outputs::Supplied => true,
            Outputs::OnDisk => round.index.entries().eq(index.entries()),
        };
        if !settled {
            index = round.index;
            continue;
        }
        // Reported from the last round alone: an earlier one saw less of the
        // graph, and each snapshot builds once.
        for diagnostic in round.diagnostics {
            host.emit_diagnostic(diagnostic);
        }
        options::check_all(&round.invocations, &manifest_root, &round.packages, host).await;
        return override_index.unwrap_or(round.index);
    }
}

/// Where the outputs a walk follows are recorded.
#[derive(Clone, Copy)]
enum Outputs {
    /// In the metadata a native build wrote beside them.
    OnDisk,
    /// In the index the caller supplied.
    Supplied,
}

/// What one walk under `index` found: the clauses, the index the on-disk
/// outputs give them, and what to report of either.
struct Round {
    invocations: Vec<wado_compiler::kiln::Invocation>,
    packages: wado_compiler::hashmap::IndexMap<String, Option<String>>,
    index: InvocationIndex,
    diagnostics: Vec<Diagnostic>,
}

async fn walk_round<H: CompilerHost>(
    entry_filename: &str,
    entry_ast: &Module,
    manifest_root: &Path,
    index: &InvocationIndex,
    outputs: Outputs,
    host: &H,
) -> Round {
    // The entry's tree comes from the editor buffer; every module it imports is
    // read through the host, under the identity the loader will read it by.
    let harvest = harvest_module_graph(
        entry_filename,
        entry_filename,
        entry_ast.clone(),
        &wado_compiler::hashmap::IndexSet::default(),
        index,
        &host.dependency_index(),
        host,
        async |identity, pin| {
            let bytes = host
                .load_file(identity, None, pin)
                .await
                .map_err(|_| Unloaded::Reported)?;
            String::from_utf8(bytes)
                .map_err(|_| Unloaded::Unread(format!("'{identity}' is not valid UTF-8")))
        },
    )
    .await;

    let manifest_root_str = manifest_root.to_string_lossy();
<<<<<<< HEAD
    // Emitting the clause diagnostics here is what reaches the editor: no later
    // phase re-runs this collector, and each snapshot builds once.
    let (mut invocations, diagnostics) =
        harvest.collect_invocations(host, &manifest_root_str, &manifest_root_str);
    for diagnostic in diagnostics {
        host.emit_diagnostic(diagnostic);
    }
||||||| fe6d0d32e56
    // Emitting the clause diagnostics here is what reaches the editor: no later
    // phase re-runs this collector, and each snapshot builds once.
    let (mut invocations, diagnostics) = harvest.collect_invocations(
        host,
        &|module, package, file| harvest.exported_file(host, module, package, file),
        &manifest_root_str,
        &manifest_root_str,
    );
    for diagnostic in diagnostics {
        host.emit_diagnostic(diagnostic);
    }
=======
    let (mut invocations, mut diagnostics) = harvest.collect_invocations(
        host,
        &|module, package, file| harvest.exported_file(host, module, package, file),
        &manifest_root_str,
        &manifest_root_str,
    );
>>>>>>> origin/main
    for invocation in &mut invocations {
        if harvest
            .packages
            .contains_key(&invocation.decl_site().module)
        {
            invocation.write_into_consumer();
        }
    }

    let mut found = InvocationIndex::new();
    let on_disk = match outputs {
        Outputs::OnDisk => invocations.as_slice(),
        Outputs::Supplied => &[],
    };
    for invocation in on_disk {
        match resolve_invocation(manifest_root, invocation, host).await {
            Ok(entry_uri) => found.insert_invocation(invocation, &entry_uri),
            Err(reason) => {
                for site in &invocation.decl_sites {
                    let decl_file = site.module.as_str();
                    let span =
                        use_decl_span_for(harvest.modules.get(decl_file), &site.source, decl_file);
                    diagnostics.push(stale(&site.synthetic_id, &reason, span));
                }
            }
        }
    }
    // The loader asks under the identity it resolved the declaring module by,
    // which is the harvest key only for the entry.
    diagnostics.extend(remap_decl_files(&mut found, &harvest.identities));
    Round {
        invocations,
        packages: harvest.packages,
        index: found,
        diagnostics,
    }
}

/// Locate the [`UseDecl::source_span`] of the use clause whose normalized
/// `from` matches the given invocation path. Returns a synthetic
/// file-anchored span when no match is found — every invocation came
/// from a use clause, so a miss here is a defensive fallback only.
fn use_decl_span_for(
    module: Option<&Module>,
    from: &InvocationPath,
    filename: &str,
) -> DiagnosticSpan {
    for item in module.iter().flat_map(|m| &m.items) {
        if let Item::Use(use_decl) = item
            && InvocationPath::normalize(&use_decl.source).as_str() == from.as_str()
        {
            return DiagnosticSpan::from_span(&use_decl.source_span, Some(filename));
        }
    }
    DiagnosticSpan {
        file: filename.to_string(),
        line: 1,
        column: 1,
        end_line: Some(1),
        end_column: Some(1),
        space: AstIdSpace::FRESH,
    }
}

/// Resolve the on-disk generated entry module for an invocation.
///
/// Consume-only mode trusts the artifact: it does not validate any of
/// the recorded hashes (it cannot re-derive them without running the
/// generator). On success returns the `kiln:/abs/path` URI of the entry
/// module recorded in `<output_dir>/<primary>.kiln.json`. On miss —
/// no metadata, no entry output recorded, or an output that is missing
/// or escapes the workspace — returns a human-readable reason for
/// [`Code::KilnStaleCache`].
async fn resolve_invocation<H: CompilerHost>(
    manifest_root: &Path,
    invocation: &wado_compiler::kiln::Invocation,
    host: &H,
) -> Result<String, String> {
    let Some(output_dir_abs) = safe_join(manifest_root, invocation.output_dir.as_str()) else {
        return Err(format!(
            "output_dir {:?} is absolute or contains `..`",
            invocation.output_dir.as_str(),
        ));
    };
    let metadata_path = output_dir_abs.join(metadata_filename(invocation.from.as_str()));

    let metadata_key = metadata_path.display().to_string();
    let bytes = match host.load_source(&metadata_key).await {
        Ok(bytes) => bytes,
        // Asked as a second question, not read off `SourceError`: a host may
        // report absent and unreadable as the same variant, and
        // `FilesystemCompilerHost` does.
        Err(_) if !host.source_exists(&metadata_key).await => {
            return Err(format!("no cache at {}", metadata_path.display()));
        }
        Err(e) => return Err(format!("cannot read {}: {e}", metadata_path.display())),
    };
    let metadata: Metadata = serde_json::from_slice(&bytes)
        .map_err(|e| format!("failed to parse {}: {e}", metadata_path.display()))?;
    if metadata.version != METADATA_VERSION {
        return Err(format!(
            "metadata at {} has an unsupported version",
            metadata_path.display(),
        ));
    }

    if !metadata.outputs.iter().any(|o| o.entry) {
        return Err("no entry output recorded in metadata".to_string());
    }

    // The entry module imports its generated siblings by relative path, so a
    // missing one would fail the import opaquely; refusing the whole redirect
    // surfaces the actionable `re-run wado compile` hint instead. Presence and
    // path-sandbox only — not the hash validation consume-only skips.
    let mut entry_abs: Option<PathBuf> = None;
    for output in &metadata.outputs {
        let Some(abs) = safe_join(manifest_root, &output.path) else {
            return Err(format!(
                "output path {:?} is absolute, contains `..`, or escapes the workspace",
                output.path,
            ));
        };
        if !host.source_exists(&abs.display().to_string()).await {
            return Err(format!("{} missing on disk", output.path));
        }
        if output.entry {
            entry_abs = Some(abs);
        }
    }

    let abs_entry = entry_abs.expect("entry output presence verified above");
    Ok(path_to_kiln_uri(&absolute(&abs_entry)))
}

/// The nearest ancestor of `start` whose `wado.toml` the host can load, short
/// of a `wado-workspace.toml`, as [`crate::host::discovery::nearest_manifest_dir`]
/// walks.
///
/// A relative `start` — every non-`file:` document URI — has no workspace to
/// anchor against and yields `None` rather than walking the process's cwd.
async fn nearest_manifest_dir<H: CompilerHost>(start: &Path, host: &H) -> Option<PathBuf> {
    if !start.is_absolute() {
        return None;
    }
    let mut dir = start.to_path_buf();
    while dir.pop() {
        let manifest = dir.join(wado_manifest::MANIFEST_FILENAME);
        if host.source_exists(&manifest.display().to_string()).await {
            return Some(dir);
        }
        let workspace = dir.join(wado_manifest::WORKSPACE_FILENAME);
        if host.source_exists(&workspace.display().to_string()).await {
            return None;
        }
    }
    None
}

/// Join `rel` onto `manifest_root` while refusing absolute paths,
/// `..` traversal, and symlink escapes out of the workspace. Defends
/// against a crafted inline `output_dir` or a tampered
/// `<primary>.kiln.json` making the LSP read or hash arbitrary files
/// outside the workspace.
///
/// Returns `None` for any path the caller should treat as a cache miss
/// (or, in the case of the `metadata_path` build, a hard validation
/// error). Callers do not need to repeat this check on the resulting
/// `PathBuf`.
///
/// Symlink check: when both `manifest_root` and the joined path
/// canonicalize successfully, the joined canonical path must remain
/// under the canonical root. When the joined path does not exist yet
/// (canonicalize fails) we keep the lexical join — the textual
/// `..`/absolute checks above already rule out the obvious escapes,
/// and a subsequent read on a non-existent file is harmless cache
/// miss. There is no TOCTOU defense beyond this; callers operate
/// read-only.
#[expect(
    clippy::disallowed_methods,
    reason = "an escape check asks where a link leads"
)]
fn safe_join(manifest_root: &Path, rel: &str) -> Option<PathBuf> {
    use std::path::Component;
    let rel_path = Path::new(rel);
    if rel_path.is_absolute() {
        return None;
    }
    for c in rel_path.components() {
        match c {
            Component::Normal(_) | Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    let joined = manifest_root.join(rel_path);
    if let (Ok(canon_root), Ok(canon_joined)) = (
        std::fs::canonicalize(manifest_root),
        std::fs::canonicalize(&joined),
    ) && !canon_joined.starts_with(&canon_root)
    {
        return None;
    }
    Some(joined)
}

/// Compose the `kiln:` redirect URI used by [`InvocationIndex`].
///
/// Thin wrapper over [`wado_compiler::loader::path_to_kiln_uri`] (the single
/// producer shared with the CLI), so cache entries written by `wado compile`
/// resolve identically in the LSP.
fn path_to_kiln_uri(path: &Path) -> String {
    wado_compiler::loader::path_to_kiln_uri(&path.display().to_string())
}

fn stale(invocation_id: &str, reason: &str, span: DiagnosticSpan) -> Diagnostic {
    Diagnostic {
        severity: Severity::Warning,
        code: Code::KilnStaleCache,
        message: format!(
            "kiln[{invocation_id}]: no generated output found ({reason}); \
             re-run `wado compile` natively to generate it.",
        ),
        span: Some(span),
    }
}
