//! Kiln pipeline driver — plan computation, generator execution, and cache
//! bookkeeping for inline-declared invocations.
//!
//! All Kiln invocations originate from inline `use ... with { generator: ... }`
//! clauses; the manifest does not declare any. This module is the host-side
//! glue between the parsed inline invocation set and the pure-data
//! algorithmic module at [`wado_compiler::kiln`], shared by `wado` and the e2e
//! harness, each resolving generators through its own [`GeneratorProvider`].
//! Its responsibilities are:
//!
//! 1. Topologically sort the inline invocation set via [`build_plan`].
//! 2. Execute a single invocation by calling
//!    [`wado_compiler::compiler_host::CompilerHost::run_generator`] and
//!    writing the response to disk under the invocation's output
//!    directory, refusing a file that does not open with its
//!    `#![generated]` header — see [`execute`].
//! 3. Convert an [`InvocationRun`] into a [`Metadata`]
//!    record for persistence (`build_metadata`), check a recorded
//!    `<primary>.kiln.json` for freshness against the current filesystem +
//!    sources (`cache_matches`), and delete orphaned `#![generated]`
//!    files left over from an earlier run (`reconcile_outputs`).
//!
//! Per-invocation cache state lives at
//! `<manifest_root>/<output_dir>/<primary>.kiln.json` (see
//! [`kiln_metadata`]). `wado.lock` is dependency-pin-only since
//! WEP M9 — it does not contain any generator-cache rows.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use wado_compiler::ast::AttrValue;
use wado_compiler::compiler_host::{
    CompilerHost, DependencyIndex, GeneratorInputFile, GeneratorRequest, GeneratorRunnerError,
    ProbeInput, ProbeRequest, SourceError,
};
use wado_compiler::hashmap::{IndexMap, IndexSet};
#[cfg(test)]
use wado_compiler::kiln::DeclSite;
use wado_compiler::kiln::{
    ClausePackage, DeclaringModule, FileHash, GENERATOR_WORLD_FQ, GeneratedHeader, GeneratorModule,
    Invocation, InvocationIndex, InvocationPath, OptionsAnchor, OptionsDescriptor, PackageUse,
    Plan, PlanError, Unloaded, content_hash, disagreeing, disagreement, file_hash,
    generator_identity, harvest_module_graph, has_generated_marker, hex_digest,
    located_apart_message, parse_header, validate_options,
};
use wado_compiler::remote::{Integrity, is_remote};
use wado_compiler::{Code, CompilerOptions, Diagnostic, EntryName, Lints, OptLevel, Severity};
use wado_lsp::host::discovery::absolute;
use wado_path_pattern::WadoPath;

use super::metadata::{
    self as kiln_metadata, FileHash as MetaFileHash, METADATA_VERSION, Metadata,
    OutputEntry as MetaOutputEntry,
};
use crate::atomic_write::{is_staging_file, write_atomic};

/// Outcome of plan construction.
#[derive(Debug)]
pub struct PlanOutcome {
    /// Scheduled invocations in execution order. Empty when no inline
    /// `with` clauses were collected.
    pub plan: Plan,
    /// The manifest root used to resolve relative paths, preserved so the
    /// caller can read input files without re-deriving it.
    pub manifest_root: PathBuf,
}

/// Errors from the driver. Reuses the compiler-side [`PlanError`] for
/// dedup/cycle diagnostics.
#[derive(Debug)]
pub enum DriverError {
    /// Dedup / cycle error from the planner.
    Plan(PlanError),
}

impl std::fmt::Display for DriverError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DriverError::Plan(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for DriverError {}

impl From<PlanError> for DriverError {
    fn from(e: PlanError) -> Self {
        DriverError::Plan(e)
    }
}

/// Outcome of [`execute`] for a single invocation.
///
/// Carries the information downstream layers (cache check, lockfile
/// writer, GC) need: every path that was written to disk, each written
/// file's content hash.
#[derive(Debug, Clone)]
pub struct InvocationRun {
    /// Content hash of the primary schema at invocation time. Recorded in
    /// the lockfile so subsequent runs can detect input drift.
    pub primary: FileHash,
    /// Content hashes for each declared input, in declaration order.
    pub inputs: Vec<FileHash>,
    /// One entry per output file the generator produced. Paths are
    /// project-root-relative, normalized (`output_dir` joined with the
    /// generator-relative path and forward-slash-only).
    pub outputs: Vec<OutputHash>,
    /// The extent each file was read to, primary first; `None` is the whole
    /// file, as every file is for a generator exporting no probe.
    pub extents: Vec<Option<u64>>,
}

/// Output-file identity recorded after a generator run. Produced by
/// [`execute`], consumed by the cache-check / metadata layer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputHash {
    /// Project-root-relative forward-slash path of the written file.
    pub path: String,
    /// SHA-256 of the file contents as written.
    pub hash: [u8; 32],
    /// Whether the generator marked this file as the invocation's entry
    /// module — the one a consuming `use ... from "<from>"` resolves to.
    pub is_entry: bool,
}

/// Errors from [`execute`].
#[derive(Debug)]
pub enum ExecuteError {
    /// Failed to load the primary schema or a declared input.
    LoadInput { path: String, source: SourceError },
    /// The runner surfaced an error. `Unsupported` bubbles up here and is
    /// the signal a future consume-only layer (M7) watches for.
    Runner(GeneratorRunnerError),
    /// Filesystem I/O failure while writing a generated file or creating
    /// its parent directory.
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    /// A generator output's `path` is empty or attempts to escape the
    /// invocation's output directory (`..` segments, absolute paths).
    InvalidOutputPath { path: String },
    /// A generator output does not open with the `#![generated]` header that
    /// marks it as Kiln's.
    MissingHeader { path: String },
    /// A file without that header is where an output goes. `path` is from the
    /// project root.
    HandWritten { path: String },
}

impl std::fmt::Display for ExecuteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ExecuteError::LoadInput { path, source } => {
                write!(f, "kiln: failed to load input {path:?}: {source}")
            }
            ExecuteError::Runner(e) => write!(f, "kiln: {e}"),
            ExecuteError::Io { path, source } => {
                write!(f, "kiln: I/O error at {}: {source}", path.display())
            }
            ExecuteError::InvalidOutputPath { path } => {
                write!(f, "kiln: generator produced invalid output path {path:?}")
            }
            ExecuteError::MissingHeader { path } => write!(
                f,
                "kiln: generated file {path:?} does not open with a `#![generated]` header; \
                 write `req.origin().header()` first"
            ),
            ExecuteError::HandWritten { path } => write!(
                f,
                "kiln: {path:?} is not a generated file, so no output replaces it; \
                 move it, or name another `output_dir`"
            ),
        }
    }
}

impl std::error::Error for ExecuteError {}

/// Run one invocation: read its inputs, call the host's runner, and write
/// the generator's outputs to disk.
///
/// `component_wasm` is the already-compiled generator component; the
/// caller (higher-level compile flow) is responsible for producing it.
/// `manifest_root` is the project-root directory; paths in `invocation`
/// are interpreted relative to it both for reading inputs and for
/// writing outputs.
///
/// The function does not consult or update `wado.lock`; caching is a
/// separate layer on top of this primitive.
///
/// # Errors
///
/// - [`ExecuteError::LoadInput`] if the primary or any input cannot be read,
///   by the probe or for `generate`.
/// - [`ExecuteError::Runner`] for any error the runner surfaces,
///   including `Unsupported` (which consume-only mode treats specially).
/// - [`ExecuteError::InvalidOutputPath`] if the generator returns a
///   path that escapes the output directory.
/// - [`ExecuteError::MissingHeader`] if an output does not open with a
///   `#![generated]` header.
/// - [`ExecuteError::HandWritten`] if an output would replace a file without
///   that header.
/// - [`ExecuteError::Io`] for filesystem failures.
pub async fn execute<H: CompilerHost>(
    invocation: &Invocation,
    component_wasm: &[u8],
    manifest_root: &Path,
    host: &H,
) -> Result<InvocationRun, ExecuteError> {
    let files: Vec<_> = invocation.files().collect();

    // The probe reads each file a range at a time, so a checkpoint's probe
    // pulls its header and none of the payloads behind it.
    let probe = ProbeRequest {
        files: files
            .iter()
            .map(|(path, use_type, pin)| ProbeInput {
                path: path.as_str().to_string(),
                read_at: invocation.read_path(path).to_string(),
                use_type: use_type.cloned(),
                integrity: *pin,
            })
            .collect(),
        options: invocation.options.clone(),
    };
    let mut extents = host
        .probe_generator(component_wasm, &probe)
        .await
        .map_err(|e| match e {
            GeneratorRunnerError::LoadInput { path, source } => {
                ExecuteError::LoadInput { path, source }
            }
            e => ExecuteError::Runner(e),
        })?;
    if extents.is_empty() {
        extents = vec![None; files.len()];
    }
    assert_eq!(
        extents.len(),
        files.len(),
        "kiln: probe must answer once per input file"
    );

    // Each file is read to its extent and no further, which also enforces the
    // probe's claim: a generator that reads past its own extent sees EOF rather
    // than bytes the cache key does not cover.
    let mut loaded = Vec::with_capacity(files.len());
    for ((path, use_type, pin), extent) in files.iter().zip(&extents) {
        loaded.push(GeneratorInputFile {
            path: path.as_str().to_string(),
            content: host
                .load_file(invocation.read_path(path), *extent, *pin)
                .await
                .map_err(|source| load_error(path, source))?,
            use_type: use_type.cloned(),
        });
    }
    let mut loaded = loaded.into_iter();
    let request = GeneratorRequest {
        primary: loaded.next().expect("the primary is the first file"),
        inputs: loaded.collect(),
        module: invocation.invoked_as.clone(),
        options: invocation.options.clone(),
    };

    let primary_hash = file_hash(&invocation.from, &request.primary.content);
    let input_hashes: Vec<_> = invocation
        .inputs
        .iter()
        .zip(&request.inputs)
        .map(|(input, f)| file_hash(&input.path, &f.content))
        .collect();

    let response = host
        .run_generator(component_wasm, request)
        .await
        .map_err(ExecuteError::Runner)?;

    // Every file is checked before any is written, so a refused response
    // leaves the output directory as it was.
    let output_dir_abs = manifest_root.join(invocation.output_dir.as_str());
    let mut checked = Vec::with_capacity(response.files.len());
    for file in &response.files {
        let rel = validate_rel_output_path(&file.path)?;
        // Spelled as the host will name the file it writes.
        let normalized = WadoPath::of_host(&rel)
            .and_then(|rel| WadoPath::parse(invocation.output_dir.as_str())?.join(rel.as_str()))
            .map_err(|_| ExecuteError::InvalidOutputPath {
                path: file.path.clone(),
            })?
            .into_string();
        if !has_generated_marker(&file.content) {
            return Err(ExecuteError::MissingHeader {
                path: file.path.clone(),
            });
        }
        let full_path = output_dir_abs.join(&rel);
        let existing = match std::fs::read(&full_path) {
            Ok(existing) => Some(existing),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(source) => {
                return Err(ExecuteError::Io {
                    path: full_path,
                    source,
                });
            }
        };
        if let Some(existing) = &existing
            && !has_generated_marker(&String::from_utf8_lossy(existing))
        {
            return Err(ExecuteError::HandWritten { path: normalized });
        }
        let differs = existing.is_some_and(|existing| existing != file.content.as_bytes());
        checked.push((full_path, differs, InvocationPath(normalized), file));
    }

    let mut outputs = Vec::with_capacity(checked.len());
    for (full_path, differs, normalized, file) in checked {
        let bytes = file.content.as_bytes();

        if let Some(parent) = full_path.parent() {
            std::fs::create_dir_all(parent).map_err(|source| ExecuteError::Io {
                path: parent.to_path_buf(),
                source,
            })?;
        }
        if differs {
            emit_generated_regenerated_notice(
                host,
                &invocation.decl_site().synthetic_id,
                normalized.as_str(),
            );
        }
        write_atomic(&full_path, bytes).map_err(|source| ExecuteError::Io {
            path: full_path.clone(),
            source,
        })?;

        let hash = file_hash(&normalized, bytes).hash;
        outputs.push(OutputHash {
            path: normalized.as_str().to_string(),
            hash,
            is_entry: file.is_entry,
        });
    }

    Ok(InvocationRun {
        primary: primary_hash,
        inputs: input_hashes,
        outputs,
        extents,
    })
}

/// Convert an [`InvocationRun`] into a [`Metadata`] record ready to be
/// written to `<output_dir>/<primary>.kiln.json`.
///
/// `invocation_name` is the synthesized id derived from `(decl_file,
/// from)` for inline clauses; it is recorded in the metadata's own
/// `invocation` field for diagnostics. `options_hash` is the hex
/// SHA-256 of the canonical options encoding — produced by
/// [`wado_compiler::kiln::hash_options_canonical`] so it stays stable
/// across the M3 provisional encoder and the M4 lifted-form encoder.
#[must_use]
pub fn build_metadata(
    invocation_name: &str,
    invocation: &Invocation,
    run: &InvocationRun,
    options_hash: String,
    generator_source_hash: String,
) -> Metadata {
    let generator = generator_identity(&invocation.module);
    let primary = to_meta_file_hash(&run.primary, run.extents[0], invocation.use_type.as_ref());
    let inputs: Vec<MetaFileHash> = run
        .inputs
        .iter()
        .zip(&invocation.inputs)
        .zip(&run.extents[1..])
        .map(|((f, input), extent)| to_meta_file_hash(f, *extent, input.use_type.as_ref()))
        .collect();

    let outputs: Vec<MetaOutputEntry> = run
        .outputs
        .iter()
        .map(|o| MetaOutputEntry {
            path: o.path.clone(),
            hash: hex_digest(&o.hash),
            entry: o.is_entry,
        })
        .collect();

    Metadata {
        version: METADATA_VERSION,
        invocation: invocation_name.to_string(),
        generator,
        invoked_as: invocation.invoked_as.clone(),
        generator_source_hash,
        primary,
        inputs,
        options_hash,
        outputs,
    }
}

fn to_meta_file_hash(f: &FileHash, extent: Option<u64>, use_type: Option<&String>) -> MetaFileHash {
    MetaFileHash {
        path: f.path.clone(),
        hash: hex_digest(&f.hash),
        extent,
        use_type: use_type.cloned(),
    }
}

/// Point every module that declared `invocation` at the generated entry it
/// produced, under `entry_path` in the output directory.
///
/// An absolute path means the loader needs neither the manifest root nor the
/// importer's working directory at resolve time.
fn record_redirects(
    index: &mut wado_compiler::kiln::InvocationIndex,
    invocation: &Invocation,
    manifest_root: &Path,
    entry_path: &str,
) {
    let abs = absolute(&manifest_root.join(entry_path));
    index.insert_invocation(
        invocation,
        &wado_compiler::loader::host_path_to_kiln_uri(&abs),
    );
}

/// Outcome of comparing a [`Metadata`] record to the current state of
/// the filesystem. See [`cache_matches`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheCheck {
    /// Cache key matches and every output file's bytes match the recorded
    /// hash. The generator can be skipped silently.
    Hit,
    /// Cache key matches, but at least one output file's on-disk bytes
    /// differ from the recorded hash — the user has hand-edited the file.
    /// The generator is still skipped (the edit is honored), but a
    /// `Code::KilnGeneratedModified` warning has been emitted.
    HitButModified,
    /// Cache key does not match (or a referenced file is missing). The
    /// generator must run.
    Miss,
}

/// Check whether a recorded `<primary>.kiln.json` is still valid for the
/// given invocation.
///
/// Re-hashes the primary + declared inputs via `host.load_source`, then
/// re-hashes every output file from disk (via `manifest_root` joined with
/// the recorded output path). Returns:
///
/// - [`CacheCheck::Hit`] when every hash matches.
/// - [`CacheCheck::HitButModified`] when the cache key matches but an
///   output file's on-disk bytes differ from `metadata.outputs[].hash`.
///   The user has hand-edited a generated file; honor the edit and skip
///   the generator. A `Code::KilnGeneratedModified` warning is emitted
///   for each modified file before returning.
/// - [`CacheCheck::Miss`] when an input hash drifted, or an output file is
///   missing/unreadable.
///
/// Load or read failures on inputs are treated as a cache miss; on outputs
/// the missing file produces a brief log warning before returning miss,
/// since the next step (`execute`) will regenerate it anyway.
pub async fn cache_matches<H: CompilerHost>(
    metadata: &Metadata,
    invocation: &Invocation,
    manifest_root: &Path,
    host: &H,
    current_generator_source_hash: &str,
) -> CacheCheck {
    if metadata.primary.path != invocation.from.as_str() {
        return CacheCheck::Miss;
    }
    if !matches_file(
        host,
        invocation.read_path(&invocation.from),
        invocation.integrity,
        &metadata.primary.hash,
        metadata.primary.extent,
    )
    .await
    {
        return CacheCheck::Miss;
    }
    if metadata.generator_source_hash != current_generator_source_hash {
        return CacheCheck::Miss;
    }
    if metadata.invoked_as != invocation.invoked_as
        || metadata.primary.use_type != invocation.use_type
    {
        return CacheCheck::Miss;
    }

    if metadata.inputs.len() != invocation.inputs.len() {
        return CacheCheck::Miss;
    }
    for (declared, recorded) in invocation.inputs.iter().zip(&metadata.inputs) {
        if declared.path.as_str() != recorded.path || declared.use_type != recorded.use_type {
            return CacheCheck::Miss;
        }
        if !matches_file(
            host,
            invocation.read_path(&declared.path),
            declared.integrity,
            &recorded.hash,
            recorded.extent,
        )
        .await
        {
            return CacheCheck::Miss;
        }
    }

    let mut modified_paths: Vec<String> = Vec::new();
    for output in &metadata.outputs {
        let abs = manifest_root.join(&output.path);
        match std::fs::read(&abs) {
            Ok(bytes) => {
                if !hash_matches_bytes(&bytes, &output.hash) {
                    modified_paths.push(output.path.clone());
                }
            }
            Err(source) => {
                emit_cache_io_warning(host, &abs, &source);
                return CacheCheck::Miss;
            }
        }
    }
    if modified_paths.is_empty() {
        CacheCheck::Hit
    } else {
        for path in &modified_paths {
            emit_generated_modified_warning(host, &metadata.invocation, path);
        }
        CacheCheck::HitButModified
    }
}

fn emit_generated_modified_warning<H: CompilerHost>(host: &H, invocation: &str, path: &str) {
    host.emit_diagnostic(Diagnostic {
        severity: Severity::Warning,
        code: Code::KilnGeneratedModified,
        message: format!(
            "kiln[{invocation}]: {path} has been modified after generation; \
             the on-disk content is honored, but `wado check` will fail. \
             Delete the file to regenerate it — a build honors the edit too.",
        ),
        span: None,
    });
}

/// Warn on each of `outputs` whose header names another run than
/// `invocation`, whether this run wrote it or took it from the cache, so a warm
/// run reports what the cold one did.
fn warn_on_foreign_headers<H: CompilerHost>(
    host: &H,
    invocation: &Invocation,
    outputs: &[MetaOutputEntry],
    manifest_root: &Path,
) {
    // What `core:kiln`'s `Request::origin()` gives the generator.
    let origin = GeneratedHeader {
        by: invocation.invoked_as.clone(),
        sources: invocation
            .files()
            .map(|(path, _, _)| path.as_str().to_string())
            .collect(),
    };
    for output in outputs {
        // `execute` refuses a headerless output, so an unreadable or headerless
        // one here is a stale cache or a hand edit, each already warned of.
        if let Ok(content) = std::fs::read_to_string(manifest_root.join(&output.path))
            && let Some(header) = parse_header(&content)
            && header != origin
        {
            emit_header_mismatch_warning(host, &output.path, &header, &origin);
        }
    }
}

fn emit_header_mismatch_warning<H: CompilerHost>(
    host: &H,
    path: &str,
    header: &GeneratedHeader,
    origin: &GeneratedHeader,
) {
    host.emit_diagnostic(Diagnostic {
        severity: Severity::Warning,
        code: Code::KilnHeaderMismatch,
        message: format!(
            "kiln: generated file {path:?} opens with a header naming by = {:?}, sources = {:?}; \
             this run is by = {:?}, sources = {:?}",
            header.by, header.sources, origin.by, origin.sources,
        ),
        span: None,
    });
}

fn emit_generated_regenerated_notice<H: CompilerHost>(host: &H, invocation: &str, path: &str) {
    // `Debug`, not `Warning`: regenerating cached outputs is the expected
    // state after a generator edit, and one run can touch hundreds of
    // files (issue #1218), so per-file warnings are just noise.
    host.emit_diagnostic(Diagnostic {
        severity: Severity::Debug,
        code: Code::KilnGeneratedRegenerated,
        message: format!(
            "kiln[{invocation}]: regenerating {path} (previous content differed from \
             generator output); local edits to this file have been overwritten.",
        ),
        span: None,
    });
}

fn emit_cache_io_warning<H: CompilerHost>(host: &H, path: &Path, source: &std::io::Error) {
    host.emit_diagnostic(Diagnostic {
        severity: Severity::Warning,
        code: Code::Log,
        message: format!(
            "kiln cache: failed to read {}: {source}; re-running generator",
            path.display(),
        ),
        span: None,
    });
}

/// Re-hash a recorded input over the extent it was recorded with, so a cache
/// hit costs the header rather than the whole file. `None` is the whole file.
///
/// Sound because a generator owes that its extent is determined by bytes inside
/// it: a header that grew changes bytes within the old extent, so the hash
/// below still differs and the build misses.
async fn matches_file<H: CompilerHost>(
    host: &H,
    path: &str,
    pin: Option<Integrity>,
    expected_hex: &str,
    extent: Option<u64>,
) -> bool {
    match host.load_file(path, extent, pin).await {
        Ok(bytes) => hash_matches_bytes(&bytes, expected_hex),
        Err(_) => false,
    }
}

fn hash_matches_bytes(bytes: &[u8], expected_hex: &str) -> bool {
    hex_digest(&content_hash(bytes)) == expected_hex
}

/// Delete stale `#![generated]` files under `output_dir`.
///
/// Walks `output_dir` recursively. For every regular file whose contents
/// open with a `#![generated]` attribute (see [`has_generated_marker`]),
/// the file is deleted unless its project-root-relative path appears in
/// `kept_paths`. Files without the marker — i.e. anything a user may have
/// placed under `output_dir` by hand — are left alone.
///
/// Returns the list of deleted paths (project-root-relative, forward-slash
/// normalized), ready for a human-facing diagnostic.
///
/// `manifest_root` is used only to derive the relative path of each file
/// for the `kept_paths` comparison; `output_dir` must be an absolute path
/// inside `manifest_root`.
///
/// # Errors
/// Propagates `std::io::Error` from directory traversal and file removal.
/// A missing `output_dir` is not an error — returns an empty list.
pub fn reconcile_outputs(
    manifest_root: &Path,
    output_dir: &Path,
    kept_paths: &[String],
) -> std::io::Result<Vec<String>> {
    if !output_dir.exists() {
        return Ok(Vec::new());
    }
    let kept: indexmap::IndexSet<&str> = kept_paths.iter().map(String::as_str).collect();
    let mut deleted = Vec::new();
    walk_and_delete(manifest_root, output_dir, &kept, &mut deleted)?;
    deleted.sort();
    Ok(deleted)
}

fn walk_and_delete(
    manifest_root: &Path,
    dir: &Path,
    kept: &indexmap::IndexSet<&str>,
    deleted: &mut Vec<String>,
) -> std::io::Result<()> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        let path = entry.path();
        let ft = match entry.file_type() {
            Ok(ft) => ft,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        if ft.is_dir() {
            walk_and_delete(manifest_root, &path, kept, deleted)?;
            continue;
        }
        if !ft.is_file() {
            continue;
        }
        if is_staging_file(&entry.file_name().to_string_lossy()) {
            continue;
        }
        let Ok(content) = std::fs::read_to_string(&path) else {
            continue;
        };
        if !has_generated_marker(&content) {
            continue;
        }
        let rel = match path.strip_prefix(manifest_root) {
            Ok(r) => r,
            Err(_) => continue,
        };
        // No output is named by a path the fold refuses, so such a file is not
        // this run's to delete.
        let Ok(rel_str) = WadoPath::of_host(rel).map(WadoPath::into_string) else {
            continue;
        };
        if kept.contains(rel_str.as_str()) {
            continue;
        }
        match std::fs::remove_file(&path) {
            Ok(()) => deleted.push(rel_str),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn load_error(path: &InvocationPath, source: SourceError) -> ExecuteError {
    ExecuteError::LoadInput {
        path: path.as_str().to_string(),
        source,
    }
}

/// Validate and convert a generator-supplied relative path into an
/// [`std::path::PathBuf`] suitable for joining onto the output dir.
///
/// Rejects empty paths, absolute paths, and paths containing `..`. Only
/// forward slashes are treated as separators: on Unix, a backslash is a
/// valid filename byte and this function does not interpret it. Generator
/// authors should emit forward-slash paths.
fn validate_rel_output_path(p: &str) -> Result<PathBuf, ExecuteError> {
    if p.is_empty() {
        return Err(ExecuteError::InvalidOutputPath {
            path: p.to_string(),
        });
    }
    let candidate = Path::new(p);
    if candidate.is_absolute() {
        return Err(ExecuteError::InvalidOutputPath {
            path: p.to_string(),
        });
    }
    for comp in candidate.components() {
        use std::path::Component;
        match comp {
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(ExecuteError::InvalidOutputPath {
                    path: p.to_string(),
                });
            }
            Component::CurDir | Component::Normal(_) => {}
        }
    }
    Ok(candidate.to_path_buf())
}

/// Generator artifacts produced once per unique [`GeneratorModule`]
/// per pipeline run, by [`GeneratorProvider::resolve`]. Every
/// downstream phase reads from the resolved bundle rather than
/// re-asking the provider, so on-disk cache reads happen at most once
/// per module per run.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedGenerator {
    pub wasm: Vec<u8>,
    /// `None` without an `export struct Options` or, prebuilt, without WIT to read
    /// it from; [`typed_encode_options`] then encodes the provisional TOML.
    pub descriptor: Option<OptionsDescriptor>,
    /// The generator's identity, under which the outputs it generated are
    /// cached: a hex SHA-256 of what it was compiled from, or of a prebuilt
    /// component's bytes ([`Self::new`]).
    pub source_hash: String,
}

impl ResolvedGenerator {
    #[must_use]
    pub fn new(wasm: Vec<u8>, descriptor: Option<OptionsDescriptor>) -> Self {
        let source_hash = hex_digest(&content_hash(&wasm));
        Self {
            wasm,
            descriptor,
            source_hash,
        }
    }
}

/// Resolves a generator module to its artifacts (component wasm,
/// typed options descriptor, identity).
///
/// The trait is deliberately a single method: [`run_pipeline`] calls
/// it once per unique module up-front (see [`resolve_modules`]) and
/// hands the same `ResolvedGenerator` to every downstream phase, so
/// implementations don't need their own in-memory cache layer.
pub trait GeneratorProvider {
    /// Resolve `module` to its [`ResolvedGenerator`]. Implementations
    /// own whatever on-disk cache they read; nothing above this layer
    /// dedups, so a second call for the same module will redo all the
    /// work this method does.
    fn resolve(
        &self,
        module: &GeneratorModule,
    ) -> impl std::future::Future<Output = Result<ResolvedGenerator, ProviderError>> + Send;
}

/// Error returned by a [`GeneratorProvider`].
#[derive(Debug, Clone)]
pub enum ProviderError {
    /// The provider cannot resolve the module (e.g. build-dependency
    /// resolution not yet wired). The message should guide the user.
    Unsupported { message: String },
    /// The provider failed while compiling or reading the generator.
    Internal { message: String },
}

impl std::fmt::Display for ProviderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ProviderError::Unsupported { message } => write!(f, "{message}"),
            ProviderError::Internal { message } => write!(f, "{message}"),
        }
    }
}

impl std::error::Error for ProviderError {}

/// Summary of a [`run_pipeline`] invocation.
#[derive(Debug, Default, Clone)]
pub struct PipelineOutcome {
    /// Invocation ids whose cache entry was still valid; no generator run
    /// was performed.
    pub cached: Vec<String>,
    /// Invocation ids whose generator was invoked this run.
    pub executed: Vec<String>,
    /// Project-root-relative paths of stale `#![generated]` files deleted
    /// across all invocation output directories.
    pub deleted: Vec<String>,
    /// Invocation ids that fell through to consume-only mode because the
    /// provider or runner reported `Unsupported`. See the consume-only
    /// contract documented on [`run_pipeline`]: when this list is non-empty
    /// the pipeline emits [`wado_compiler::Code::KilnStaleCache`] warnings
    /// and skips lockfile / output-directory writes so committed artifacts
    /// are preserved.
    pub stale: Vec<String>,
    /// Redirect index for the elaborator: `(decl_file, from)` → entry path.
    /// Populated from every invocation (cached, executed, or stale) so the
    /// compiler can redirect `use { X } from "<schema>"` to the generated
    /// entry module. Empty when no invocations ran.
    pub invocations: wado_compiler::kiln::InvocationIndex,
    /// What [`Self::reconcile`] deletes around.
    pub outputs: OutputDirs,
}

/// The output directories a run wrote into, and every output an invocation
/// of it holds, written or cached: what reconciling those directories keeps.
/// Two invocations may share a directory, or one may lie inside another's.
#[derive(Debug, Default, Clone)]
pub struct OutputDirs {
    written: IndexSet<String>,
    kept: Vec<String>,
}

impl PipelineOutcome {
    /// Add what a later round of the same build did.
    pub fn absorb(&mut self, round: PipelineOutcome) {
        let PipelineOutcome {
            cached,
            executed,
            deleted,
            stale,
            invocations,
            outputs,
        } = round;
        self.cached.extend(cached);
        self.executed.extend(executed);
        self.deleted.extend(deleted);
        self.stale.extend(stale);
        self.invocations.extend(invocations);
        self.outputs.written.extend(outputs.written);
        self.outputs.kept.extend(outputs.kept);
    }

    /// Delete the stale `#![generated]` files in each directory the run wrote
    /// into, keeping every output an invocation of it holds. A run that fell
    /// back to consume-only mode deletes nothing.
    ///
    /// # Errors
    /// [`PipelineError::Io`] when reading or deleting under a directory fails.
    pub fn reconcile(&mut self, manifest_root: &Path) -> Result<(), PipelineError> {
        if !self.stale.is_empty() {
            return Ok(());
        }
        for dir in &self.outputs.written {
            let abs = manifest_root.join(dir);
            let deleted =
                reconcile_outputs(manifest_root, &abs, &self.outputs.kept).map_err(|source| {
                    PipelineError::Io {
                        path: abs.clone(),
                        source,
                    }
                })?;
            self.deleted.extend(deleted);
        }
        self.deleted.sort();
        Ok(())
    }
}

/// Failure modes from [`run_pipeline`].
#[derive(Debug)]
pub enum PipelineError {
    /// Planning (dedup, cycle, unsupported module form) failed.
    Driver(DriverError),
    /// A generator invocation failed to execute.
    Execute {
        invocation: String,
        source: ExecuteError,
    },
    /// The provider failed to resolve a generator module.
    Provider {
        invocation: String,
        source: ProviderError,
    },
    /// Reading or writing an output directory failed.
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    /// Writing per-invocation `<primary>.kiln.json` failed.
    MetadataSave {
        invocation: String,
        source: kiln_metadata::MetadataError,
    },
    /// One or more inline `with { generator: ... }` clauses are malformed
    /// (e.g. a bare, non-`./` path). The per-clause diagnostics have already
    /// been emitted through the host; this carries the count for the summary.
    InlineClause(usize),
    /// One or more generator invocations resolve to the same loader identity
    /// and `from` schema but redirect to different generated modules. The
    /// per-conflict diagnostics have already been emitted through the host;
    /// this carries the count for the summary.
    RedirectConflict(usize),
    /// A generator package's `wado.toml` cannot be read or parsed. The host
    /// reads manifests, so the error is its own.
    Manifest(Box<dyn std::error::Error + Send + Sync>),
    /// Acquiring what a package the walk reached depends on failed. The host
    /// acquires, so the reason is its own.
    Acquisition(String),
    /// After `limit` rounds of generation, the walk of what they wrote still
    /// reached clauses no round had run, the schemas they name in `pending`.
    Unsettled { limit: u32, pending: Vec<String> },
}

impl PipelineError {
    /// Whether the host has been told of this failure diagnostic by
    /// diagnostic, so reporting it once more would say it twice.
    #[must_use]
    pub fn is_reported(&self) -> bool {
        match self {
            PipelineError::InlineClause(_) | PipelineError::RedirectConflict(_) => true,
            PipelineError::Driver(_)
            | PipelineError::Execute { .. }
            | PipelineError::Provider { .. }
            | PipelineError::Io { .. }
            | PipelineError::MetadataSave { .. }
            | PipelineError::Manifest(_)
            | PipelineError::Acquisition(_)
            | PipelineError::Unsettled { .. } => false,
        }
    }
}

impl std::fmt::Display for PipelineError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PipelineError::Driver(e) => write!(f, "{e}"),
            PipelineError::Execute { invocation, source } => {
                write!(f, "kiln[{invocation}]: {source}")
            }
            PipelineError::Provider { invocation, source } => {
                write!(f, "kiln[{invocation}]: {source}")
            }
            PipelineError::Io { path, source } => {
                write!(f, "kiln: I/O error at {}: {source}", path.display())
            }
            PipelineError::MetadataSave { invocation, source } => {
                write!(f, "kiln[{invocation}]: {source}")
            }
            PipelineError::InlineClause(n) => {
                write!(f, "kiln: {n} invalid inline generator clause(s)")
            }
            PipelineError::RedirectConflict(n) => {
                write!(f, "kiln: {n} conflicting generator redirect(s)")
            }
            PipelineError::Manifest(e) => write!(f, "kiln: {e}"),
            PipelineError::Acquisition(e) => write!(f, "fetching dependencies: {e}"),
            PipelineError::Unsettled { limit, pending } => write!(
                f,
                "kiln: generated code still asked for more generation after {limit} round(s), \
                 for {}; raise `--max-generator-rounds` if the chain is meant to be this deep",
                pending
                    .iter()
                    .map(|from| format!("`{from}`"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        }
    }
}

impl std::error::Error for PipelineError {}

impl From<DriverError> for PipelineError {
    fn from(e: DriverError) -> Self {
        PipelineError::Driver(e)
    }
}

/// Emit a debug-severity `SpanStart` diagnostic. The CLI host renders
/// these as `[hh:mm:ss.tttt] >> <name>` when `--log-level debug` is set,
/// so timing breakdowns of the Kiln pipeline are visible alongside the
/// existing `parse` / `bind` / `wir_optimize` spans the compiler emits.
fn span_start<H: CompilerHost>(host: &H, name: &str) {
    host.emit_diagnostic(Diagnostic {
        severity: Severity::Debug,
        code: Code::SpanStart,
        message: name.to_string(),
        span: None,
    });
}

fn span_end<H: CompilerHost>(host: &H, name: &str) {
    host.emit_diagnostic(Diagnostic {
        severity: Severity::Debug,
        code: Code::SpanEnd,
        message: name.to_string(),
        span: None,
    });
}

/// RAII guard: emits `SpanStart` on construction, `SpanEnd` on drop.
/// Lets the surrounding function early-return on any error branch
/// without manually pairing every `return` with a `span_end` call —
/// which kept the Kiln driver's `?` flow free and avoided an extra
/// `async fn` wrapper that would otherwise inflate the layout depth
/// of `compile::run` past rustc's default recursion limit.
pub struct KilnSpan<'a, H: CompilerHost> {
    host: &'a H,
    name: String,
}

impl<'a, H: CompilerHost> KilnSpan<'a, H> {
    pub fn new(host: &'a H, name: impl Into<String>) -> Self {
        let name = name.into();
        span_start(host, &name);
        Self { host, name }
    }
}

impl<H: CompilerHost> Drop for KilnSpan<'_, H> {
    fn drop(&mut self) {
        span_end(self.host, &self.name);
    }
}

/// The inline Kiln invocations of an entry and every module it reaches.
#[derive(Default)]
pub struct Harvested {
    pub invocations: Vec<Invocation>,
    /// Harvest key → loader identity, which the caller rewrites the redirect
    /// index through ([`wado_compiler::kiln::remap_decl_files`]).
    pub identities: IndexMap<String, String>,
    /// Harvest key → the `wado.toml` of the package the module belongs to,
    /// where that is not the entry's ([`wado_compiler::kiln::Harvest::packages`]).
    pub packages: IndexMap<String, Option<String>>,
    /// Each `use` of a reached module that may give a package's source inline
    /// ([`wado_compiler::kiln::Harvest::package_uses`]).
    pub package_uses: Vec<PackageUse>,
    /// The entry's directory, which the loader identity of every other module
    /// is relative to.
    pub entry_dir: PathBuf,
    pub diagnostics: Vec<Diagnostic>,
    /// Why each module the walk reached was not walked
    /// ([`wado_compiler::kiln::Harvest::unread`]), the entry included.
    pub unread: Vec<String>,
}

impl Harvested {
    /// The directory of `module`.
    #[must_use]
    pub fn module_dir(&self, module: &DeclaringModule) -> PathBuf {
        match module {
            DeclaringModule::Entry => self.entry_dir.clone(),
            DeclaringModule::Reached(identity) => self
                .entry_dir
                .join(identity)
                .parent()
                .expect("a module names a file")
                .to_path_buf(),
        }
    }
}

/// The clause sites a build's rounds have run: each the loader identity of its
/// module and the `use`'s source.
pub type RanSites = IndexSet<(String, String)>;

/// The invocations a round has yet to run: those declared at a site `ran` does
/// not hold, under the loader identity `identities` gives its module. `ran`
/// gains their sites. A site is never run twice, even when its generator wrote
/// no entry and so left no redirect behind.
#[must_use]
pub fn unrun(
    invocations: Vec<Invocation>,
    identities: &IndexMap<String, String>,
    ran: &mut RanSites,
) -> Vec<Invocation> {
    let site_of = |site: &wado_compiler::kiln::DeclSite| {
        let identity = identities
            .get(&site.module)
            .expect("the walk names every module it reached");
        (identity.clone(), site.source.to_string())
    };
    let pending: Vec<Invocation> = invocations
        .into_iter()
        .filter(|invocation| {
            invocation
                .decl_sites
                .iter()
                .any(|site| !ran.contains(&site_of(site)))
        })
        .collect();
    ran.extend(
        pending
            .iter()
            .flat_map(|invocation| invocation.decl_sites.iter().map(site_of)),
    );
    pending
}

/// The inline invocations declared by `entry_source`, the text of `entry_file`
/// the compile that follows reads, and every Wado module it reaches through
/// `host` past those in `settled`, which gains them: its own, its source
/// dependencies' in `dependencies`, and the outputs `redirects` says earlier
/// runs generated.
///
/// `entry_identity` must be the name the compile that follows gives its entry,
/// since that is what the loader interns the redirect under.
/// `entry_key` spells the entry from the package root `manifest_root`, so an
/// invocation keeps one identity whether the entry is compiled on its own
/// behalf or as a generator. `own` is the entry's package.
pub async fn harvest_invocations(
    entry_file: &Path,
    entry_source: &str,
    entry_identity: &EntryName,
    entry_key: &str,
    manifest_root: &Path,
    own: &ClausePackage,
    settled: &mut IndexSet<String>,
    redirects: &wado_compiler::kiln::InvocationIndex,
    dependencies: &DependencyIndex,
    host: &impl CompilerHost,
) -> Harvested {
    // An entry whose parse recovered from an error harvests nothing; the
    // compile that follows reports it.
    let Ok(entry) = wado_compiler::parse(entry_source).into_fail_fast() else {
        return Harvested {
            unread: vec![format!("'{}' does not parse", entry_file.display())],
            ..Harvested::default()
        };
    };
    // A loader identity is anchored on the entry's directory, so that is what
    // an import joins onto.
    let entry_dir = entry_file
        .parent()
        .expect("an entry names a file")
        .to_path_buf();
    let harvest = harvest_module_graph(
        entry_key,
        entry_identity,
        entry.ast,
        settled,
        redirects,
        dependencies,
        host,
        async |identity, pin| {
            if is_remote(identity) {
                let bytes = host
                    .load_remote(identity, None, pin)
                    .await
                    .map_err(|_| Unloaded::Reported)?;
                return String::from_utf8(bytes)
                    .map_err(|_| Unloaded::Unread(format!("'{identity}' is not valid UTF-8")));
            }
            std::fs::read_to_string(entry_dir.join(identity))
                .map_err(|e| Unloaded::Unread(format!("cannot read '{identity}': {e}")))
        },
    )
    .await;
    settled.extend(harvest.modules.keys().cloned());
    // Read now, so the lock pins them before anything compiles. A file that
    // cannot be read is the compile's to report.
    for (url, pin) in &harvest.remote_files {
        let _ = host.load_remote(url, None, *pin).await;
    }

    // A clause resolves its generator through its own package's manifest, so
    // clauses sharing a package root merge only once each has resolved
    // ([`merge_across_packages`]).
    // Paths are spelled from the manifest's directory, as the language server
    // spells them: a clause's id hashes them, and its default output directory
    // is named for the id. A generated module is keyed by its absolute path.
    let manifest_dir = std::path::absolute(Path::new(".").join(manifest_root))
        .expect("a path under `.` is not empty");
    let manifest_dir = WadoPath::of_host(&manifest_dir)
        .expect("an absolute path folds")
        .into_string();
    let (invocations, diagnostics) =
        harvest.collect_invocations(host, &manifest_dir, &manifest_dir, own);
    Harvested {
        invocations,
        identities: harvest.identities,
        packages: harvest.packages,
        package_uses: harvest.package_uses,
        entry_dir,
        diagnostics,
        unread: harvest.unread,
    }
}

/// Merge the invocations of [`harvest_invocations`]' packages once each clause
/// has resolved its generator through its own package: clauses that resolve
/// alike are one invocation, and two of one package naming one `from` that
/// resolve apart cannot both generate it, so they are reported. Clauses of two
/// packages are two requests, each generating its own output.
pub fn merge_across_packages(
    invocations: Vec<Invocation>,
) -> Result<Vec<Invocation>, Vec<Diagnostic>> {
    let mut merged: Vec<Invocation> = Vec::new();
    let mut diagnostics = Vec::new();
    for invocation in invocations {
        let tuple = invocation.identity_tuple();
        if let Some(existing) = merged.iter_mut().find(|m| m.identity_tuple() == tuple) {
            if let Some(reference) = existing.located_apart(&invocation) {
                diagnostics.push(Diagnostic {
                    severity: Severity::Error,
                    code: Code::Log,
                    message: located_apart_message(reference, existing, &invocation),
                    span: None,
                });
                continue;
            }
            for site in invocation.decl_sites {
                if !existing.decl_sites.contains(&site) {
                    existing.decl_sites.push(site);
                }
            }
            continue;
        }
        if let Some(existing) = disagreeing(&merged, &invocation) {
            diagnostics.push(disagreement(existing, &invocation));
            continue;
        }
        merged.push(invocation);
    }
    if diagnostics.is_empty() {
        Ok(merged)
    } else {
        Err(diagnostics)
    }
}

/// What the compile of the generator at `file` calls its entry: its file name
/// alone.
pub fn generator_entry_name(file: &Path) -> Result<EntryName, ProviderError> {
    let name = file.file_name().expect("a generator names a file");
    EntryName::of_host(Path::new(name)).map_err(|reason| ProviderError::Internal {
        message: format!("kiln: generator `{}`: {reason}", file.display()),
    })
}

/// How every host compiles a generator, with `invocations` redirecting the
/// generator's own Kiln imports.
#[must_use]
pub fn generator_compile_options(invocations: InvocationIndex) -> CompilerOptions {
    CompilerOptions {
        // A generator's opt level never reaches the artifact, so all it buys
        // is generation speed: on `Wado.g4`, O1 generates 1.2× slower than O2
        // and compiles in 0.6× the time. The `kiln/generate` and `kiln/aot`
        // spans re-measure this.
        opt_level: OptLevel::O1,
        target_world: Some(GENERATOR_WORLD_FQ.to_string()),
        invocations,
        // A generator is compiled to run, not to be checked: its lints belong
        // to its own package's check, not to a build that depends on it.
        lints: Lints::Off,
        ..CompilerOptions::default()
    }
}

/// The cycle `generator` closes when it is compiled inside `active`, the
/// generators being compiled around it, outermost first. A generator whose
/// source reaches itself has no order to run in.
#[must_use]
pub fn generator_cycle(active: &[String], generator: &str) -> Option<ProviderError> {
    let start = active.iter().position(|a| a == generator)?;
    let mut cycle: Vec<&str> = active[start..].iter().map(String::as_str).collect();
    cycle.push(generator);
    Some(ProviderError::Internal {
        message: format!("kiln: generator cycle: {}", cycle.join(" -> ")),
    })
}

/// Emit `diagnostics` through `host`, answering how many are errors.
pub fn emit_counting_errors<H: CompilerHost + ?Sized>(
    host: &H,
    diagnostics: Vec<Diagnostic>,
) -> usize {
    let errors = diagnostics
        .iter()
        .filter(|d| d.severity == Severity::Error)
        .count();
    for diagnostic in diagnostics {
        host.emit_diagnostic(diagnostic);
    }
    errors
}

/// Run the full Kiln pipeline for the given inline invocations: resolve
/// every unique generator once, plan → per-invocation cache check →
/// execute on miss → reconcile stale outputs.
///
/// Returns an empty outcome when `inline_invocations` is empty.
///
/// `no_cache` only bypasses on-disk caches — the per-invocation
/// `<primary>.kiln.json` and the per-generator `build/kiln/` artifacts.
/// In-process artifact sharing (the upfront resolve map, the host-side
/// compiled `Component` cache) is unaffected: it would be wrong to
/// recompile or re-instantiate the same wasm twice within a single
/// pipeline run regardless of how on-disk caching is configured.
///
/// # Errors
/// See [`PipelineError`].
pub async fn run_pipeline<H, P>(
    manifest_root: &Path,
    host: &H,
    provider: &P,
    inline_invocations: Vec<wado_compiler::kiln::Invocation>,
    no_cache: bool,
) -> Result<PipelineOutcome, PipelineError>
where
    H: CompilerHost,
    P: GeneratorProvider,
{
    let mut outcome =
        run_generators(manifest_root, host, provider, inline_invocations, no_cache).await?;
    outcome.reconcile(manifest_root)?;
    Ok(outcome)
}

/// [`run_pipeline`] short of reconciling: a build that generates in rounds
/// reconciles once all of them have run, so a round deletes nothing an
/// earlier one wrote.
///
/// # Errors
/// See [`PipelineError`].
pub async fn run_generators<H, P>(
    manifest_root: &Path,
    host: &H,
    provider: &P,
    inline_invocations: Vec<wado_compiler::kiln::Invocation>,
    no_cache: bool,
) -> Result<PipelineOutcome, PipelineError>
where
    H: CompilerHost,
    P: GeneratorProvider,
{
    let _pipeline_span = KilnSpan::new(host, "kiln");
    let plan_order =
        wado_compiler::kiln::build_plan(inline_invocations).map_err(DriverError::Plan)?;
    let mut planned = PlanOutcome {
        plan: plan_order,
        manifest_root: manifest_root.to_path_buf(),
    };
    if planned.plan.order.is_empty() {
        return Ok(PipelineOutcome::default());
    }

    let resolved = resolve_modules(&planned.plan.order, provider, host).await;

    let invalid_options = {
        let _s = KilnSpan::new(host, "kiln/typed_encode_options");
        typed_encode_options(&mut planned.plan.order, &resolved, host)
    };
    if invalid_options > 0 {
        return Err(PipelineError::InlineClause(invalid_options));
    }

    let mut outcome = PipelineOutcome::default();

    for invocation in &planned.plan.order {
        let invocation_name = invocation_id(invocation);
        let _inv_span = KilnSpan::new(host, format!("kiln/{invocation_name}"));

        // --no-cache: drop the previously-recorded metadata so the
        // invocation always falls through to the run branch below.
        // We still let `run_and_build_metadata` write a fresh sidecar
        // so a subsequent cache-enabled run can hit it.
        let existing = if no_cache {
            None
        } else {
            match kiln_metadata::load(
                manifest_root,
                invocation.output_dir.as_str(),
                invocation.from.as_str(),
            ) {
                Ok(m) => m,
                Err(source) => {
                    emit_metadata_load_warning(host, &invocation_name, &source);
                    None
                }
            }
        };

        let options_hash =
            wado_compiler::kiln::hash_options_canonical(&invocation.options_canonical());

        let component_result: Result<Arc<ResolvedGenerator>, ProviderError> =
            lookup_resolved(&resolved, &invocation.module);

        let (entry, executed) =
            if let Some(prior) = existing.clone().filter(|m| m.options_hash == options_hash) {
                match component_result {
                    Ok(component) => {
                        let check = {
                            let _s = KilnSpan::new(host, "kiln/cache_check");
                            cache_matches(
                                &prior,
                                invocation,
                                manifest_root,
                                host,
                                &component.source_hash,
                            )
                            .await
                        };
                        match check {
                            CacheCheck::Hit | CacheCheck::HitButModified => {
                                outcome.cached.push(invocation_name.clone());
                                (Some(prior), false)
                            }
                            CacheCheck::Miss => {
                                let r = {
                                    let _s = KilnSpan::new(host, "kiln/run");
                                    run_and_build_metadata(
                                        &invocation_name,
                                        invocation,
                                        manifest_root,
                                        host,
                                        component.as_ref(),
                                        options_hash.clone(),
                                    )
                                    .await
                                };
                                match r {
                                    Ok(metadata) => {
                                        outcome.executed.push(invocation_name.clone());
                                        (Some(metadata), true)
                                    }
                                    Err(e) if is_unsupported(&e) => {
                                        emit_stale_warning(host, &invocation_name);
                                        outcome.stale.push(invocation_name.clone());
                                        (Some(prior), false)
                                    }
                                    Err(e) => return Err(e),
                                }
                            }
                        }
                    }
                    Err(ProviderError::Unsupported { .. }) => {
                        emit_stale_warning(host, &invocation_name);
                        outcome.stale.push(invocation_name.clone());
                        (Some(prior), false)
                    }
                    Err(source) => {
                        return Err(PipelineError::Provider {
                            invocation: invocation_name.clone(),
                            source,
                        });
                    }
                }
            } else {
                match component_result {
                    Ok(component) => {
                        let r = {
                            let _s = KilnSpan::new(host, "kiln/run");
                            run_and_build_metadata(
                                &invocation_name,
                                invocation,
                                manifest_root,
                                host,
                                component.as_ref(),
                                options_hash,
                            )
                            .await
                        };
                        match r {
                            Ok(metadata) => {
                                outcome.executed.push(invocation_name.clone());
                                (Some(metadata), true)
                            }
                            Err(e) if is_unsupported(&e) => {
                                emit_stale_warning(host, &invocation_name);
                                outcome.stale.push(invocation_name.clone());
                                (existing, false)
                            }
                            Err(e) => return Err(e),
                        }
                    }
                    Err(ProviderError::Unsupported { .. }) => {
                        emit_stale_warning(host, &invocation_name);
                        outcome.stale.push(invocation_name.clone());
                        (existing, false)
                    }
                    Err(source) => {
                        return Err(PipelineError::Provider {
                            invocation: invocation_name.clone(),
                            source,
                        });
                    }
                }
            };

        if let Some(metadata) = entry {
            warn_on_foreign_headers(host, invocation, &metadata.outputs, manifest_root);
            if executed {
                outcome
                    .outputs
                    .written
                    .insert(invocation.output_dir.as_str().to_string());
            }
            let kept = metadata.outputs.iter().map(|o| o.path.clone());
            outcome.outputs.kept.extend(kept);
            if let Some(entry_path) = metadata.outputs.iter().find(|o| o.entry).map(|o| &o.path) {
                record_redirects(
                    &mut outcome.invocations,
                    invocation,
                    manifest_root,
                    entry_path,
                );
            }
            if executed
                && let Err(source) = kiln_metadata::save(
                    manifest_root,
                    invocation.output_dir.as_str(),
                    invocation.from.as_str(),
                    &metadata,
                )
            {
                return Err(PipelineError::MetadataSave {
                    invocation: invocation_name.clone(),
                    source,
                });
            }
        }
    }

    Ok(outcome)
}

fn is_unsupported(err: &PipelineError) -> bool {
    matches!(
        err,
        PipelineError::Execute {
            source: ExecuteError::Runner(GeneratorRunnerError::Unsupported),
            ..
        } | PipelineError::Provider {
            source: ProviderError::Unsupported { .. },
            ..
        }
    )
}

fn emit_stale_warning<H: CompilerHost>(host: &H, invocation: &str) {
    host.emit_diagnostic(Diagnostic {
        severity: Severity::Warning,
        code: Code::KilnStaleCache,
        message: format!(
            "kiln[{invocation}]: generator execution is not available in this host; \
             re-run `wado compile` natively to refresh `build/kiln/` and `wado.lock`",
        ),
        span: None,
    });
}

/// Resolve every unique [`GeneratorModule`] in `order` exactly once.
///
/// Resolution errors are folded into the returned map rather than
/// bubbled up: whether a per-module failure aborts the pipeline,
/// degrades to a stale-cache warning, or just skips option validation
/// is a per-invocation policy decision that lives in the run loop.
///
/// `Vec` not `HashMap`: the unique-module count is O(1) in practice
/// (typically a single generator per project) and `GeneratorModule`
/// isn't `Hash`.
async fn resolve_modules<H, P>(
    order: &[Invocation],
    provider: &P,
    host: &H,
) -> Vec<(
    GeneratorModule,
    Result<Arc<ResolvedGenerator>, ProviderError>,
)>
where
    H: CompilerHost,
    P: GeneratorProvider,
{
    let _s = KilnSpan::new(host, "kiln/resolve");
    let mut out: Vec<(
        GeneratorModule,
        Result<Arc<ResolvedGenerator>, ProviderError>,
    )> = Vec::new();
    for inv in order {
        if out.iter().any(|(m, _)| m == &inv.module) {
            continue;
        }
        let result = provider.resolve(&inv.module).await.map(Arc::new);
        out.push((inv.module.clone(), result));
    }
    out
}

/// Project the resolved-modules map into a per-invocation result. The
/// `Err` arm is cloned (rather than referenced) so each invocation
/// sharing a broken module can fold an owned error into its own
/// outcome independently.
fn lookup_resolved(
    resolved: &[(
        GeneratorModule,
        Result<Arc<ResolvedGenerator>, ProviderError>,
    )],
    module: &GeneratorModule,
) -> Result<Arc<ResolvedGenerator>, ProviderError> {
    resolved
        .iter()
        .find(|(m, _)| m == module)
        .map(|(_, r)| match r {
            Ok(arc) => Ok(Arc::clone(arc)),
            Err(e) => Err(e.clone()),
        })
        .expect("resolve_modules populates every module referenced by the plan")
}

/// Re-encode each invocation's `options_canonical` against the typed
/// descriptor when one is available, falling back silently to the
/// provisional bytes [`lower`] produced when no descriptor exists
/// (`descriptor: None`) or the module failed to resolve at all
/// (`Err` — the run loop will handle the failure as a per-invocation
/// stale-cache warning or pipeline error).
///
/// Validation failures (unknown / missing / type-mismatched fields)
/// surface as error diagnostics on `host`, and their count is returned: the
/// generator must not run on options its use site did not write.
fn typed_encode_options<H: CompilerHost>(
    invocations: &mut [Invocation],
    resolved: &[(
        GeneratorModule,
        Result<Arc<ResolvedGenerator>, ProviderError>,
    )],
    host: &H,
) -> usize {
    let mut invalid = 0;
    for inv in invocations.iter_mut() {
        let descriptor = match lookup_resolved(resolved, &inv.module) {
            Ok(arc) => match &arc.descriptor {
                Some(d) => d.clone(),
                None => continue,
            },
            Err(_) => continue,
        };

        let supplied: Option<&AttrValue> = match inv.raw_options.as_ref() {
            Some(AttrValue::Object(obj)) if obj.is_empty() => None,
            other => other,
        };
        let anchor = OptionsAnchor {
            file: &inv.decl_site().module,
            span: inv.options_span,
        };
        match validate_options(&descriptor, supplied, anchor) {
            Ok(canonical) => {
                inv.options = canonical;
            }
            Err(diagnostics) => {
                invalid += diagnostics.len();
                for d in diagnostics {
                    host.emit_diagnostic(d);
                }
            }
        }
    }
    invalid
}

async fn run_and_build_metadata<H>(
    invocation_name: &str,
    invocation: &Invocation,
    manifest_root: &Path,
    host: &H,
    generator: &ResolvedGenerator,
    options_hash: String,
) -> Result<Metadata, PipelineError>
where
    H: CompilerHost,
{
    let run = execute(invocation, &generator.wasm, manifest_root, host)
        .await
        .map_err(|source| PipelineError::Execute {
            invocation: invocation_name.to_string(),
            source,
        })?;
    Ok(build_metadata(
        invocation_name,
        invocation,
        &run,
        options_hash,
        generator.source_hash.clone(),
    ))
}

fn invocation_id(inv: &Invocation) -> String {
    inv.decl_site().synthetic_id.clone()
}

fn emit_metadata_load_warning<H: CompilerHost>(
    host: &H,
    invocation: &str,
    source: &kiln_metadata::MetadataError,
) {
    host.emit_diagnostic(Diagnostic {
        severity: Severity::Warning,
        code: Code::Log,
        message: format!(
            "kiln[{invocation}]: failed to read cache file ({source}); \
             treating as cache miss and re-running generator",
        ),
        span: None,
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync::current_thread_runtime;
    use wado_compiler::kiln::InvocationInput;

    const HEADER: &str = "#![generated(by = \"ns:proto@1.0.0\", sources = [])]\n";

    /// A test host's files, served at their folded paths as a real host's are.
    fn folded_sources(sources: &[(&str, &[u8])]) -> indexmap::IndexMap<String, Vec<u8>> {
        sources
            .iter()
            .map(|(path, bytes)| {
                let key = WadoPath::parse(path).expect("a test host serves a path that folds");
                (key.into_string(), bytes.to_vec())
            })
            .collect()
    }

    mod execute_tests {
        use super::*;
        use indexmap::IndexMap;
        use std::assert_matches;
        use std::sync::Mutex;
        use wado_compiler::compiler_host::{
            Diagnostic, GeneratorOutputFile, GeneratorResponse, GeneratorRunnerError, ModuleDir,
            SourceReader,
        };

        struct MockHost {
            sources: IndexMap<String, Vec<u8>>,
            response: Mutex<Option<Result<GeneratorResponse, GeneratorRunnerError>>>,
            requests: Mutex<Vec<GeneratorRequest>>,
        }

        impl MockHost {
            fn new(
                sources: &[(&str, &[u8])],
                response: Result<GeneratorResponse, GeneratorRunnerError>,
            ) -> Self {
                Self {
                    sources: folded_sources(sources),
                    response: Mutex::new(Some(response)),
                    requests: Mutex::new(Vec::new()),
                }
            }
        }

        impl CompilerHost for MockHost {
            async fn load_source(&self, path: &str) -> Result<Vec<u8>, SourceError> {
                self.sources
                    .get(path)
                    .cloned()
                    .ok_or_else(|| SourceError::NotFound {
                        path: path.to_string(),
                    })
            }

            fn emit_diagnostic(&self, _d: Diagnostic) {}

            fn stdlib_module_read(&self, _import_path: &str) {}

            fn module_dir(&self, path: &str) -> ModuleDir {
                ModuleDir::unpackaged(path)
            }

            fn package_index(&self, root: &str) -> DependencyIndex {
                unreachable!("no module lies in a package: {root}")
            }

            fn unpackaged_index(&self) -> DependencyIndex {
                unreachable!("the entry lies in no package")
            }

            async fn run_generator(
                &self,
                _wasm: &[u8],
                request: GeneratorRequest,
            ) -> Result<GeneratorResponse, GeneratorRunnerError> {
                self.requests.lock().unwrap().push(request);
                self.response
                    .lock()
                    .unwrap()
                    .take()
                    .expect("mock response already consumed")
            }
        }

        fn sample_invocation() -> Invocation {
            Invocation {
                decl_sites: vec![DeclSite {
                    module: "src/main.wado".to_string(),
                    source: InvocationPath::normalize("./schema.proto"),
                    synthetic_id: "kiln-proto".to_string(),
                }],
                module: GeneratorModule::Spec("ns:proto@1.0.0".into()),
                invoked_as: "ns:proto@1.0.0".to_string(),
                package: String::new(),
                use_type: None,
                from: InvocationPath::normalize("schema.proto"),
                integrity: None,
                inputs: vec![InvocationInput {
                    path: InvocationPath::normalize("dep.proto"),
                    use_type: None,
                    integrity: None,
                }],
                located: IndexMap::default(),
                output_dir: InvocationPath::normalize("build/kiln/proto"),
                options: wado_compiler::kiln::CanonicalOptions::default(),
                raw_options: None,
                options_span: wado_compiler::Span::default(),
            }
        }

        #[test]
        fn two_checkouts_of_one_coordinate_do_not_merge() {
            let at = |module: &str, path: &str| {
                let mut invocation = sample_invocation();
                invocation.decl_sites[0].module = module.to_string();
                invocation
                    .located
                    .insert(invocation.from.clone(), path.to_string());
                invocation
            };
            let same = merge_across_packages(vec![
                at("a/main.wado", "/x/schema.proto"),
                at("b/main.wado", "/x/schema.proto"),
            ])
            .unwrap();
            assert_eq!(same.len(), 1);
            let apart = merge_across_packages(vec![
                at("a/main.wado", "/x/schema.proto"),
                at("b/main.wado", "/y/schema.proto"),
            ])
            .unwrap_err();
            assert!(
                apart[0].message.contains("/y/schema.proto"),
                "{}",
                apart[0].message
            );
        }

        /// Two clauses naming one `from` that resolve apart disagree within one
        /// package, and are two requests across two.
        #[test]
        fn clauses_resolving_apart_disagree_only_within_one_package() {
            let resolved_to = |package: &str, generator: &str| {
                let mut invocation = sample_invocation();
                invocation.package = package.to_string();
                invocation.module =
                    GeneratorModule::LocalPath(InvocationPath::normalize(generator));
                invocation
            };
            let errs = merge_across_packages(vec![
                resolved_to("", "../a/gen.wado"),
                resolved_to("", "../b/gen.wado"),
            ])
            .unwrap_err();
            assert!(errs[0].message.contains("disagree"), "{}", errs[0].message);
            let merged = merge_across_packages(vec![
                resolved_to("", "../a/gen.wado"),
                resolved_to("acme:lib@0.1.0", "../b/gen.wado"),
            ])
            .unwrap();
            assert_eq!(merged.len(), 2);
        }

        #[test]
        fn one_file_spelled_as_a_path_and_as_a_reference_must_agree() {
            let named = |from: &str, generator: &str| {
                let mut invocation = sample_invocation();
                invocation.module =
                    GeneratorModule::LocalPath(InvocationPath::normalize(generator));
                invocation.from = InvocationPath::normalize(from);
                invocation
                    .located
                    .insert(invocation.from.clone(), "../dep/schema.proto".to_string());
                invocation
            };
            let by_path = named("../dep/schema.proto", "../a/gen.wado");
            let by_reference = named("acme:dep@0.1.0/schema.proto", "../b/gen.wado");
            let errs = merge_across_packages(vec![by_path, by_reference]).unwrap_err();
            assert!(errs[0].message.contains("disagree"), "{}", errs[0].message);
        }

        #[test]
        fn two_urls_are_two_files_however_alike_their_paths() {
            let mut a = sample_invocation();
            a.from = InvocationPath::normalize("https://h/m/model.onnx");
            let mut b = sample_invocation();
            b.module = GeneratorModule::LocalPath(InvocationPath::normalize("../b/gen.wado"));
            b.from = InvocationPath::normalize("https://h/m//model.onnx");
            let merged = merge_across_packages(vec![a, b]).unwrap();
            assert_eq!(merged.len(), 2);
        }

        #[test]
        fn writes_outputs_as_returned_and_reports_hashes() {
            let tmp = tempfile::tempdir().unwrap();
            let response = GeneratorResponse {
                files: vec![
                    GeneratorOutputFile {
                        path: "lib.wado".to_string(),
                        content: format!("{HEADER}pub fn hello() {{}}\n"),
                        is_entry: true,
                    },
                    GeneratorOutputFile {
                        path: "sub/mod.wado".to_string(),
                        content: format!("{HEADER}pub fn sub() {{}}\n"),
                        is_entry: false,
                    },
                ],
            };
            let host = MockHost::new(
                &[
                    ("schema.proto", b"syntax = \"proto3\";"),
                    ("dep.proto", b"import \"other.proto\";"),
                ],
                Ok(response),
            );

            let inv = sample_invocation();
            let run = current_thread_runtime()
                .block_on(async { execute(&inv, b"wasm-bytes", tmp.path(), &host).await })
                .unwrap();

            assert_eq!(run.outputs.len(), 2);
            assert_eq!(run.outputs[0].path, "./build/kiln/proto/lib.wado");
            assert!(run.outputs[0].is_entry);
            assert_eq!(run.outputs[1].path, "./build/kiln/proto/sub/mod.wado");
            assert!(!run.outputs[1].is_entry);

            let lib =
                std::fs::read_to_string(tmp.path().join("build/kiln/proto/lib.wado")).unwrap();
            assert_eq!(lib, format!("{HEADER}pub fn hello() {{}}\n"));
        }

        #[test]
        fn refuses_a_headerless_output_and_writes_nothing() {
            let tmp = tempfile::tempdir().unwrap();
            let response = GeneratorResponse {
                files: vec![
                    GeneratorOutputFile {
                        path: "lib.wado".to_string(),
                        content: format!("{HEADER}pub fn hello() {{}}\n"),
                        is_entry: true,
                    },
                    GeneratorOutputFile {
                        path: "bare.wado".to_string(),
                        content: "pub fn bare() {}\n".to_string(),
                        is_entry: false,
                    },
                ],
            };
            let host = MockHost::new(
                &[
                    ("schema.proto", b"syntax = \"proto3\";"),
                    ("dep.proto", b"import \"other.proto\";"),
                ],
                Ok(response),
            );

            let inv = sample_invocation();
            let err = current_thread_runtime()
                .block_on(async { execute(&inv, b"wasm-bytes", tmp.path(), &host).await })
                .unwrap_err();

            assert!(matches!(err, ExecuteError::MissingHeader { path } if path == "bare.wado"));
            assert!(!tmp.path().join("build/kiln/proto").exists());
        }

        /// The error of a run whose outputs are `lib.wado` and a `taken.wado`
        /// that `occupy` already put something at, given its path.
        fn refused_over(occupy: impl FnOnce(&Path)) -> ExecuteError {
            let tmp = tempfile::tempdir().unwrap();
            let out_dir = tmp.path().join("build/kiln/proto");
            std::fs::create_dir_all(&out_dir).unwrap();
            occupy(&out_dir.join("taken.wado"));
            let output = |path: &str, is_entry| GeneratorOutputFile {
                path: path.to_string(),
                content: format!("{HEADER}pub fn hello() {{}}\n"),
                is_entry,
            };
            let host = MockHost::new(
                &[("schema.proto", b"x"), ("dep.proto", b"y")],
                Ok(GeneratorResponse {
                    files: vec![output("lib.wado", true), output("taken.wado", false)],
                }),
            );

            let err = current_thread_runtime()
                .block_on(async { execute(&sample_invocation(), b"wasm", tmp.path(), &host).await })
                .unwrap_err();
            assert!(!out_dir.join("lib.wado").exists());
            err
        }

        #[test]
        fn refuses_to_replace_a_hand_written_file_and_writes_nothing() {
            let err = refused_over(|path| std::fs::write(path, "pub fn by_hand() {}\n").unwrap());
            assert!(
                err.to_string()
                    .contains("\"./build/kiln/proto/taken.wado\" is not a generated file"),
                "{err}"
            );
        }

        #[test]
        fn refuses_a_destination_it_cannot_read_and_writes_nothing() {
            // A directory is unreadable as a file to every user, root included.
            let err = refused_over(|path| std::fs::create_dir(path).unwrap());
            assert!(matches!(err, ExecuteError::Io { path, .. } if path.ends_with("taken.wado")));
        }

        #[test]
        fn execute_surfaces_runner_unsupported_verbatim() {
            let tmp = tempfile::tempdir().unwrap();
            let host = MockHost::new(
                &[("schema.proto", b"x"), ("dep.proto", b"y")],
                Err(GeneratorRunnerError::Unsupported),
            );
            let err = current_thread_runtime()
                .block_on(async { execute(&sample_invocation(), b"wasm", tmp.path(), &host).await })
                .unwrap_err();
            assert_matches!(err, ExecuteError::Runner(GeneratorRunnerError::Unsupported));
        }

        #[test]
        fn missing_primary_surfaces_load_input_error() {
            let tmp = tempfile::tempdir().unwrap();
            let host = MockHost::new(
                &[("dep.proto", b"y")],
                Err(GeneratorRunnerError::Unsupported),
            );
            let err = current_thread_runtime()
                .block_on(async { execute(&sample_invocation(), b"wasm", tmp.path(), &host).await })
                .unwrap_err();
            match err {
                ExecuteError::LoadInput { path, .. } => assert_eq!(path, "./schema.proto"),
                other => panic!("expected LoadInput, got {other:?}"),
            }
        }

        #[test]
        fn escaping_output_path_rejected() {
            let tmp = tempfile::tempdir().unwrap();
            let response = GeneratorResponse {
                files: vec![GeneratorOutputFile {
                    path: "../escape.wado".to_string(),
                    content: HEADER.to_string(),
                    is_entry: true,
                }],
            };
            let host = MockHost::new(&[("schema.proto", b"x"), ("dep.proto", b"y")], Ok(response));
            let err = current_thread_runtime()
                .block_on(async { execute(&sample_invocation(), b"wasm", tmp.path(), &host).await })
                .unwrap_err();
            match err {
                ExecuteError::InvalidOutputPath { path } => assert_eq!(path, "../escape.wado"),
                other => panic!("expected InvalidOutputPath, got {other:?}"),
            }
        }

        #[test]
        fn options_are_forwarded_to_request() {
            let tmp = tempfile::tempdir().unwrap();
            let response = GeneratorResponse { files: vec![] };
            let host = MockHost::new(&[("schema.proto", b"x"), ("dep.proto", b"y")], Ok(response));
            let mut inv = sample_invocation();
            let options = wado_compiler::kiln::CanonicalOptions {
                descriptor: OptionsDescriptor::default(),
                values: vec![(
                    "k".to_string(),
                    wado_compiler::kiln::CanonicalValue::String("v".to_string()),
                )],
            };
            inv.options = options.clone();

            current_thread_runtime()
                .block_on(async { execute(&inv, b"wasm", tmp.path(), &host).await })
                .unwrap();
            let reqs = host.requests.lock().unwrap();
            assert_eq!(reqs.len(), 1);
            assert_eq!(reqs[0].options, options);
            assert_eq!(reqs[0].primary.path, "./schema.proto");
            assert_eq!(reqs[0].inputs.len(), 1);
            assert_eq!(reqs[0].inputs[0].path, "./dep.proto");
        }

        /// A file served a range at a time, remembering the furthest byte read.
        struct Tracked {
            bytes: Vec<u8>,
            furthest: Arc<Mutex<u64>>,
        }

        impl SourceReader for Tracked {
            fn byte_len(&self) -> u64 {
                self.bytes.byte_len()
            }

            fn read_at(&self, start: u64, buf: &mut [u8]) -> Result<usize, SourceError> {
                let read = self.bytes.read_at(start, buf)?;
                let mut furthest = self.furthest.lock().unwrap();
                *furthest = (*furthest).max(start + read as u64);
                Ok(read)
            }
        }

        impl Tracked {
            fn read_prefix(&self, n: u64) -> Vec<u8> {
                let mut buf = vec![0; usize::try_from(n).unwrap()];
                let read = self.read_at(0, &mut buf).unwrap();
                assert_eq!(read, buf.len(), "every prefix here lies within its file");
                buf
            }
        }

        /// Serves each file only a range at a time, and probes as a
        /// safetensors reader does: the first eight bytes give the length of
        /// the header behind them.
        struct RangedHost {
            files: IndexMap<String, Arc<Tracked>>,
            requests: Mutex<Vec<GeneratorRequest>>,
        }

        impl CompilerHost for RangedHost {
            async fn load_source(&self, path: &str) -> Result<Vec<u8>, SourceError> {
                unreachable!("{path} is read a range at a time, never whole")
            }

            async fn load_source_prefix(
                &self,
                path: &str,
                extent: Option<u64>,
            ) -> Result<Vec<u8>, SourceError> {
                let n = extent.expect("every file here has a header shorter than itself");
                Ok(self.files[path].read_prefix(n))
            }

            fn emit_diagnostic(&self, _d: Diagnostic) {}

            fn stdlib_module_read(&self, _import_path: &str) {}

            fn module_dir(&self, path: &str) -> ModuleDir {
                ModuleDir::unpackaged(path)
            }

            fn package_index(&self, root: &str) -> DependencyIndex {
                unreachable!("no module lies in a package: {root}")
            }

            fn unpackaged_index(&self) -> DependencyIndex {
                unreachable!("the entry lies in no package")
            }

            async fn probe_generator(
                &self,
                _wasm: &[u8],
                request: &ProbeRequest,
            ) -> Result<Vec<Option<u64>>, GeneratorRunnerError> {
                Ok(request
                    .files
                    .iter()
                    .map(|file| {
                        let prefix = self.files[&file.path].read_prefix(8);
                        Some(8 + u64::from_le_bytes(prefix.try_into().unwrap()))
                    })
                    .collect())
            }

            async fn run_generator(
                &self,
                _wasm: &[u8],
                request: GeneratorRequest,
            ) -> Result<GeneratorResponse, GeneratorRunnerError> {
                self.requests.lock().unwrap().push(request);
                Ok(GeneratorResponse { files: vec![] })
            }
        }

        /// A header of `header` bytes behind its length, then `payload` bytes.
        fn checkpoint(header: &[u8], payload: usize) -> Arc<Tracked> {
            let mut bytes = (header.len() as u64).to_le_bytes().to_vec();
            bytes.extend_from_slice(header);
            bytes.resize(bytes.len() + payload, 0xAB);
            Arc::new(Tracked {
                bytes,
                furthest: Arc::default(),
            })
        }

        #[test]
        fn a_probed_input_is_read_to_its_extent_and_no_further() {
            let tmp = tempfile::tempdir().unwrap();
            let host = RangedHost {
                files: [
                    ("./schema.proto".to_string(), checkpoint(b"{}", 64)),
                    ("./dep.proto".to_string(), checkpoint(b"{\"w\":1}", 1 << 20)),
                ]
                .into_iter()
                .collect(),
                requests: Mutex::default(),
            };
            let run = current_thread_runtime()
                .block_on(async { execute(&sample_invocation(), b"wasm", tmp.path(), &host).await })
                .unwrap();

            assert_eq!(run.extents, [Some(10), Some(15)]);
            for (path, extent) in [("./schema.proto", 10), ("./dep.proto", 15)] {
                assert_eq!(*host.files[path].furthest.lock().unwrap(), extent, "{path}");
            }
            let reqs = host.requests.lock().unwrap();
            assert_eq!(reqs[0].inputs[0].content[8..], *b"{\"w\":1}");
        }
    }

    mod cache_tests {
        use super::*;
        use crate::atomic_write::staging_file_name;
        use indexmap::IndexMap;
        use std::sync::Mutex;
        use wado_compiler::compiler_host::{
            Diagnostic, GeneratorOutputFile, GeneratorResponse, GeneratorRunnerError, ModuleDir,
        };

        struct HashOnlyHost {
            sources: IndexMap<String, Vec<u8>>,
        }

        impl HashOnlyHost {
            fn new(sources: &[(&str, &[u8])]) -> Self {
                Self {
                    sources: folded_sources(sources),
                }
            }
        }

        impl CompilerHost for HashOnlyHost {
            async fn load_source(&self, path: &str) -> Result<Vec<u8>, SourceError> {
                self.sources
                    .get(path)
                    .cloned()
                    .ok_or_else(|| SourceError::NotFound {
                        path: path.to_string(),
                    })
            }

            fn emit_diagnostic(&self, _d: Diagnostic) {}

            fn stdlib_module_read(&self, _import_path: &str) {}

            fn module_dir(&self, path: &str) -> ModuleDir {
                ModuleDir::unpackaged(path)
            }

            fn package_index(&self, root: &str) -> DependencyIndex {
                unreachable!("no module lies in a package: {root}")
            }

            fn unpackaged_index(&self) -> DependencyIndex {
                unreachable!("the entry lies in no package")
            }
        }

        fn sample_invocation() -> Invocation {
            Invocation {
                decl_sites: vec![DeclSite {
                    module: "src/main.wado".to_string(),
                    source: InvocationPath::normalize("./schema.proto"),
                    synthetic_id: "kiln-proto".to_string(),
                }],
                module: GeneratorModule::Spec("ns:proto@1.0.0".into()),
                invoked_as: "ns:proto@1.0.0".to_string(),
                package: String::new(),
                use_type: None,
                from: InvocationPath::normalize("schema.proto"),
                integrity: None,
                inputs: vec![InvocationInput {
                    path: InvocationPath::normalize("dep.proto"),
                    use_type: None,
                    integrity: None,
                }],
                located: IndexMap::default(),
                output_dir: InvocationPath::normalize("build/kiln/proto"),
                options: wado_compiler::kiln::CanonicalOptions::default(),
                raw_options: None,
                options_span: wado_compiler::Span::default(),
            }
        }

        fn run_execute_and_return(
            tmp: &std::path::Path,
            response: GeneratorResponse,
            sources: &[(&str, &[u8])],
        ) -> InvocationRun {
            struct H {
                sources: IndexMap<String, Vec<u8>>,
                response: Mutex<Option<Result<GeneratorResponse, GeneratorRunnerError>>>,
            }
            impl CompilerHost for H {
                async fn load_source(&self, path: &str) -> Result<Vec<u8>, SourceError> {
                    self.sources
                        .get(path)
                        .cloned()
                        .ok_or_else(|| SourceError::NotFound {
                            path: path.to_string(),
                        })
                }
                fn emit_diagnostic(&self, _d: Diagnostic) {}
                fn stdlib_module_read(&self, _import_path: &str) {}
                fn module_dir(&self, path: &str) -> ModuleDir {
                    ModuleDir::unpackaged(path)
                }
                fn package_index(&self, root: &str) -> DependencyIndex {
                    unreachable!("no module lies in a package: {root}")
                }
                fn unpackaged_index(&self) -> DependencyIndex {
                    unreachable!("the entry lies in no package")
                }
                async fn run_generator(
                    &self,
                    _wasm: &[u8],
                    _request: GeneratorRequest,
                ) -> Result<GeneratorResponse, GeneratorRunnerError> {
                    self.response
                        .lock()
                        .unwrap()
                        .take()
                        .expect("already consumed")
                }
            }
            let host = H {
                sources: folded_sources(sources),
                response: Mutex::new(Some(Ok(response))),
            };
            current_thread_runtime()
                .block_on(async { execute(&sample_invocation(), b"wasm", tmp, &host).await })
                .unwrap()
        }

        /// One entry module, `lib.wado`.
        fn lib_response() -> GeneratorResponse {
            GeneratorResponse {
                files: vec![GeneratorOutputFile {
                    path: "lib.wado".to_string(),
                    content: format!("{HEADER}pub fn hello() {{}}\n"),
                    is_entry: true,
                }],
            }
        }

        #[test]
        fn build_metadata_round_trips_paths_and_hashes() {
            let tmp = tempfile::tempdir().unwrap();
            let run = run_execute_and_return(
                tmp.path(),
                lib_response(),
                &[("schema.proto", b"primary"), ("dep.proto", b"dep")],
            );
            let entry = build_metadata(
                "proto",
                &sample_invocation(),
                &run,
                "sha256:optdigest".to_string(),
                String::new(),
            );

            assert_eq!(entry.invocation, "proto");
            assert_eq!(entry.generator, "ns:proto@1.0.0");
            assert_eq!(entry.primary.path, "./schema.proto");
            assert_eq!(entry.primary.hash.len(), 64);
            assert!(entry.primary.hash.chars().all(|c| c.is_ascii_hexdigit()));
            assert_eq!(entry.inputs.len(), 1);
            assert_eq!(entry.inputs[0].path, "./dep.proto");
            assert_eq!(entry.options_hash, "sha256:optdigest");
            assert_eq!(entry.outputs.len(), 1);
            assert_eq!(entry.outputs[0].path, "./build/kiln/proto/lib.wado");
            assert!(entry.outputs[0].entry);
        }
        #[test]
        fn cache_matches_hits_when_everything_lines_up() {
            let tmp = tempfile::tempdir().unwrap();
            let run = run_execute_and_return(
                tmp.path(),
                lib_response(),
                &[("schema.proto", b"p"), ("dep.proto", b"d")],
            );
            let entry = build_metadata(
                "proto",
                &sample_invocation(),
                &run,
                "sha256:o".to_string(),
                String::new(),
            );
            let host = HashOnlyHost::new(&[("schema.proto", b"p"), ("dep.proto", b"d")]);
            let hit = current_thread_runtime().block_on(async {
                cache_matches(&entry, &sample_invocation(), tmp.path(), &host, "").await
            });
            assert_eq!(hit, CacheCheck::Hit);
        }

        #[test]
        fn cache_matches_misses_when_primary_changed() {
            let tmp = tempfile::tempdir().unwrap();
            let response = GeneratorResponse { files: vec![] };
            let run = run_execute_and_return(
                tmp.path(),
                response,
                &[("schema.proto", b"p"), ("dep.proto", b"d")],
            );
            let entry = build_metadata(
                "proto",
                &sample_invocation(),
                &run,
                "sha256:o".to_string(),
                String::new(),
            );
            let host = HashOnlyHost::new(&[("schema.proto", b"different"), ("dep.proto", b"d")]);
            let hit = current_thread_runtime().block_on(async {
                cache_matches(&entry, &sample_invocation(), tmp.path(), &host, "").await
            });
            assert_eq!(hit, CacheCheck::Miss);
        }

        #[test]
        fn cache_matches_misses_when_output_deleted() {
            let tmp = tempfile::tempdir().unwrap();
            let run = run_execute_and_return(
                tmp.path(),
                lib_response(),
                &[("schema.proto", b"p"), ("dep.proto", b"d")],
            );
            let entry = build_metadata(
                "proto",
                &sample_invocation(),
                &run,
                "sha256:o".to_string(),
                String::new(),
            );
            std::fs::remove_file(tmp.path().join("build/kiln/proto/lib.wado")).unwrap();
            let host = HashOnlyHost::new(&[("schema.proto", b"p"), ("dep.proto", b"d")]);
            let hit = current_thread_runtime().block_on(async {
                cache_matches(&entry, &sample_invocation(), tmp.path(), &host, "").await
            });
            assert_eq!(hit, CacheCheck::Miss);
        }

        #[test]
        fn cache_matches_returns_hit_but_modified_when_output_edited_in_place() {
            let tmp = tempfile::tempdir().unwrap();
            let run = run_execute_and_return(
                tmp.path(),
                lib_response(),
                &[("schema.proto", b"p"), ("dep.proto", b"d")],
            );
            let entry = build_metadata(
                "proto",
                &sample_invocation(),
                &run,
                "sha256:o".to_string(),
                String::new(),
            );
            // Hand-edit the generated file after generation.
            std::fs::write(
                tmp.path().join("build/kiln/proto/lib.wado"),
                b"// edited by hand\n",
            )
            .unwrap();
            let host = HashOnlyHost::new(&[("schema.proto", b"p"), ("dep.proto", b"d")]);
            let hit = current_thread_runtime().block_on(async {
                cache_matches(&entry, &sample_invocation(), tmp.path(), &host, "").await
            });
            assert_eq!(hit, CacheCheck::HitButModified);
        }
        #[test]
        fn reconcile_outputs_deletes_orphaned_generated_files() {
            let tmp = tempfile::tempdir().unwrap();
            let out_dir = tmp.path().join("build/kiln/proto");
            std::fs::create_dir_all(&out_dir).unwrap();

            let kept_path = out_dir.join("kept.wado");
            let orphan_path = out_dir.join("orphan.wado");
            let hand_written_path = out_dir.join("hand.wado");
            std::fs::write(
                &kept_path,
                "#![generated(by = \"gen\", sources = [])]\npub fn k() {}\n",
            )
            .unwrap();
            std::fs::write(
                &orphan_path,
                "#![generated(by = \"gen\", sources = [])]\npub fn o() {}\n",
            )
            .unwrap();
            std::fs::write(&hand_written_path, "pub fn h() {}\n").unwrap();

            let deleted = reconcile_outputs(
                tmp.path(),
                &out_dir,
                &["./build/kiln/proto/kept.wado".to_string()],
            )
            .unwrap();

            assert_eq!(deleted, vec!["./build/kiln/proto/orphan.wado".to_string()]);
            assert!(kept_path.exists());
            assert!(!orphan_path.exists());
            assert!(hand_written_path.exists());
        }

        #[test]
        fn reconcile_outputs_spares_a_concurrent_writers_staging_temp() {
            let tmp = tempfile::tempdir().unwrap();
            let out_dir = tmp.path().join("build/kiln/proto");
            std::fs::create_dir_all(&out_dir).unwrap();
            let staging = out_dir.join(staging_file_name("gen.wado"));
            std::fs::write(&staging, "#![generated(by = \"gen\", sources = [])]\n").unwrap();

            let deleted = reconcile_outputs(tmp.path(), &out_dir, &[]).unwrap();

            assert!(deleted.is_empty(), "a staging temp is not an orphan");
            assert!(staging.exists());
        }

        #[test]
        fn reconcile_outputs_missing_dir_is_empty() {
            let tmp = tempfile::tempdir().unwrap();
            let deleted =
                reconcile_outputs(tmp.path(), &tmp.path().join("no-such-dir"), &[]).unwrap();
            assert!(deleted.is_empty(), "{deleted:?}");
        }

        #[test]
        fn reconcile_outputs_descends_into_subdirs() {
            let tmp = tempfile::tempdir().unwrap();
            let nested = tmp.path().join("build/kiln/proto/sub");
            std::fs::create_dir_all(&nested).unwrap();
            std::fs::write(
                nested.join("orphan.wado"),
                "#![generated(by = \"gen\", sources = [])]\n",
            )
            .unwrap();
            let deleted =
                reconcile_outputs(tmp.path(), &tmp.path().join("build/kiln/proto"), &[]).unwrap();
            assert_eq!(
                deleted,
                vec!["./build/kiln/proto/sub/orphan.wado".to_string()]
            );
        }
    }
}
