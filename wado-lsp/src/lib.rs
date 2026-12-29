mod macros;

mod ast_search;

mod definition;
mod diagnostics;
mod document_highlight;
pub mod host;
mod hover;
mod inlay_hints;
pub mod kiln;
mod location;
pub mod markdown;
mod query;
mod references;
mod rename;
pub mod scip;
pub mod semantic_tokens;
pub mod server;
#[doc(hidden)]
pub mod test_support;
pub mod text;
mod trace_sink;
pub mod uri;

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use indexmap::IndexMap;
use wado_compiler::kiln::InvocationIndex;
use wado_compiler::module_source::ModuleSource;
use wado_compiler::reach_report::{ReachEntry, reach_of, reach_report};
use wado_compiler::semantics::Semantics;
use wado_compiler::{
    CompilerHost, Diagnostic as CompilerDiagnostic, LogLevel, Severity as CompilerSeverity,
};

use crate::host::install_dev_stdlib;
use crate::query::QueryContext;

pub use definition::DefinitionResult;
pub use diagnostics::{Diagnostic, DiagnosticTag, Position, Range, Severity};
pub use document_highlight::{DocumentHighlight, HighlightKind};
pub use host::FilesystemCompilerHost;
pub use hover::{HoverResult, MarkupContent, MarkupKind};
pub use inlay_hints::{InlayHint, InlayHintKind};
pub use references::ReferenceLocation;
pub use rename::{
    Carry, FileRename, MarkdownLeft, MarkdownNotice, NameChange, RenameEdit, RenameError,
    RenameNotice, RenamePlan, RenameTarget, WireNames,
};
pub use text::PositionEncoding;
pub use trace_sink::install_stderr_trace_sink;
pub use uri::{Uri, UriScheme};

/// Why [`Engine::definition_by_symbol`] could not resolve a notation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SymbolQueryError {
    /// The query context could not be analyzed (loader failure, etc.).
    Unavailable,
    /// The notation's module is not loaded in the analysis context.
    ModuleNotFound,
    /// No matching symbol or member; `available` lists suggestions (the
    /// module's public symbols, or the type's members for a `Type::m` miss).
    NotFound { available: Vec<String> },
    /// The resolved symbol has no usable source location / URI.
    NoLocation,
}

impl std::fmt::Display for SymbolQueryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unavailable => f.write_str("could not analyze the query context"),
            Self::ModuleNotFound => f.write_str("module not found or not loaded"),
            Self::NotFound { .. } => f.write_str("no such symbol in module"),
            Self::NoLocation => f.write_str("symbol has no resolvable source location"),
        }
    }
}

impl std::error::Error for SymbolQueryError {}

/// Language service engine backing both the `wado-lsp` binary and direct
/// library consumers.
///
/// Manages open documents and answers LSP-style queries (diagnostics, hover,
/// definition, references, document highlight, semantic tokens, inlay hints).
/// Every file it reads goes through the `&impl CompilerHost` each query takes,
/// so the caller decides what the language service can see.
///
/// ## Snapshot cache
///
/// Each open document keeps a lazily-computed [`Snapshot`] bundling the
/// `Semantics` produced by composing `wado_compiler::parse` →
/// `wado_compiler::load` → `wado_compiler::semantics_of` (see
/// [`build_semantics`]) and the `CompilerDiagnostic`s emitted during
/// that run. Every query —
/// diagnostics included — consumes the cache, so one document version
/// triggers at most one semantics pass. Mutators
/// (`update_document` / `close_document`) invalidate every document's
/// snapshot: cross-file imports mean editing `bar.wado` may have
/// changed what `foo.wado` resolves to, so per-document invalidation
/// would silently return stale answers for `foo.wado`.
///
/// The cache is keyed by document text, not by host identity or what the
/// host reads: callers pass the same `CompilerHost` across queries, and an
/// import edited outside the engine (an unopened file on disk) stays stale
/// until a document mutation invalidates the snapshots.
pub struct Engine {
    documents: IndexMap<String, Document>,
    /// The open documents of another language, such as a Markdown README: held
    /// so an edit reaches them as the editor shows them, and never analyzed.
    texts: IndexMap<String, String>,
    /// The version the client last gave each open document, of any language,
    /// by its path ([`Uri::to_path`]).
    versions: IndexMap<PathBuf, i32>,
    /// Position encoding negotiated with the LSP client. Defaults to
    /// `utf-16` per LSP 3.18 §general.positionEncodings; the stdio server
    /// updates this from the `initialize` request before dispatching any
    /// position-bearing query.
    position_encoding: PositionEncoding,
    /// Surface unused / dead-code warnings in `diagnostics` (on by default;
    /// mirrors `CompilerOptions::unused_diagnostics`). The other lints show
    /// either way, as in the batch compiler.
    unused_diagnostics: bool,
}

/// One semantics pass over a document. Bundles the analysis result with
/// the diagnostics emitted during the same pass so `Engine::diagnostics`
/// returns from cache instead of re-running it.
///
/// Internal to the crate: external consumers reach the underlying
/// `Semantics` through the typed query methods on [`Engine`] (`definition`,
/// `hover`, …) rather than the raw bundle.
pub(crate) struct Snapshot {
    pub(crate) sem: Semantics,
    /// Lex, parse, load, and analysis errors the host emitted while the pass
    /// ran — a side effect of building `sem`.
    pub(crate) diagnostics: Vec<CompilerDiagnostic>,
    /// Design-B semantic diagnostics (effect / purity / resource moves),
    /// derived on first request and cached.
    ///
    /// Deriving them walks the whole module graph again, and only
    /// `Engine::diagnostics` reads them.
    semantic: RefCell<Option<Rc<Vec<CompilerDiagnostic>>>>,
}

impl Snapshot {
    fn semantic_diagnostics(&self) -> Rc<Vec<CompilerDiagnostic>> {
        // Drop the borrow before computing — see `Engine::snapshot`.
        if let Some(cached) = self.semantic.borrow().clone() {
            return cached;
        }
        let checked =
            wado_compiler::check_semantics(&self.sem, None, wado_compiler::Lints::default());
        let mut out: Vec<CompilerDiagnostic> = checked
            .effects
            .into_iter()
            .map(Into::into)
            .chain(checked.purity.into_iter().map(Into::into))
            .chain(checked.unhandled.into_iter().map(Into::into))
            .collect();
        out.extend(
            wado_compiler::check_affine_moves_semantic(&self.sem)
                .into_iter()
                .map(Into::into),
        );
        out.extend(
            wado_compiler::check_writes(&self.sem)
                .into_iter()
                .map(Into::into),
        );
        let computed = Rc::new(out);
        *self.semantic.borrow_mut() = Some(Rc::clone(&computed));
        computed
    }
}

struct Document {
    text: String,
    /// Cached snapshot for the current `text`. Cleared whenever any
    /// document is updated/closed, so cross-file edits don't leave a
    /// stale `Semantics` against changed imports.
    snapshot: RefCell<Option<Rc<Snapshot>>>,
    /// Precomputed kiln redirect index supplied by a runtime-backed host
    /// (native `wado-cli`, which ran the generators via wasmtime). A clause it
    /// leaves out is resolved from the outputs on disk
    /// (`kiln::prepare_invocations`); the wasm32 LSP, which runs none, leaves
    /// it empty.
    invocations: InvocationIndex,
}

impl Document {
    fn new(text: String, invocations: InvocationIndex) -> Self {
        Self {
            text,
            snapshot: RefCell::new(None),
            invocations,
        }
    }

    fn replace_text(&mut self, text: String) {
        self.text = text;
        self.snapshot.get_mut().take();
        // The injected index was built for the old text; drop it so a
        // changed document falls back to consume-only rather than
        // redirecting against a stale invocation set.
        self.invocations = InvocationIndex::new();
    }
}

impl Engine {
    #[must_use]
    pub fn new() -> Self {
        install_dev_stdlib();
        Self {
            documents: IndexMap::new(),
            texts: IndexMap::new(),
            versions: IndexMap::new(),
            position_encoding: PositionEncoding::default(),
            unused_diagnostics: true,
        }
    }

    /// Toggle unused / dead-code warnings in `diagnostics` (default `true`).
    pub fn set_unused_diagnostics(&mut self, enabled: bool) {
        self.unused_diagnostics = enabled;
    }

    /// Set the LSP position encoding negotiated during `initialize`.
    /// The stdio server calls this once before dispatching position-bearing
    /// requests; library consumers that drive `Engine` directly default to
    /// `utf-16` to match the spec.
    pub fn set_position_encoding(&mut self, encoding: PositionEncoding) {
        self.position_encoding = encoding;
    }

    #[must_use]
    pub fn position_encoding(&self) -> PositionEncoding {
        self.position_encoding
    }

    pub fn open_document(&mut self, uri: &str, text: String) {
        self.open_document_with_invocations(uri, text, InvocationIndex::new());
    }

    /// Open a document together with a precomputed kiln redirect index.
    ///
    /// For native hosts that ran the generators themselves (wasmtime-backed
    /// `wado-cli`): the resulting [`InvocationIndex`] redirects
    /// `use { ... } from "<schema>"` clauses to the freshly generated entry
    /// modules, so queries resolve generated symbols even when no on-disk
    /// artifact existed beforehand. A clause the index leaves out falls back
    /// to consume-only on-disk discovery (see [`kiln::prepare_invocations`]).
    pub fn open_document_with_invocations(
        &mut self,
        uri: &str,
        text: String,
        invocations: InvocationIndex,
    ) {
        self.invalidate_all_snapshots();
        self.documents
            .insert(uri.to_string(), Document::new(text, invocations));
    }

    /// Open a document of another language than Wado. Its text is what an
    /// edit reaching it reads ([`Engine::open_documents`]); nothing analyzes
    /// it, so a query on it answers nothing.
    pub fn open_text(&mut self, uri: &str, text: String) {
        self.texts.insert(uri.to_string(), text);
    }

    pub fn update_document(&mut self, uri: &str, text: String) {
        if let Some(held) = self.texts.get_mut(uri) {
            *held = text;
            return;
        }
        self.invalidate_all_snapshots();
        match self.documents.get_mut(uri) {
            Some(doc) => doc.replace_text(text),
            None => self.open_document(uri, text),
        }
    }

    /// Record the version the client gave the open document `uri`, for an edit
    /// computed against its text to name.
    pub fn set_document_version(&mut self, uri: &str, version: i32) {
        self.versions.insert(Uri::new(uri).to_path(), version);
    }

    /// The version the client last gave the open document `uri`, however it
    /// spells it; `None` for one it gave none or that is not open.
    #[must_use]
    pub fn document_version(&self, uri: &str) -> Option<i32> {
        self.versions.get(&Uri::new(uri).to_path()).copied()
    }

    pub fn close_document(&mut self, uri: &str) {
        self.versions.shift_remove(&Uri::new(uri).to_path());
        if self.texts.shift_remove(uri).is_some() {
            return;
        }
        self.invalidate_all_snapshots();
        self.documents.shift_remove(uri);
    }

    /// Drop every cached snapshot. Called whenever document state changes,
    /// so a cached `Semantics` never out-lives the imported modules it
    /// resolved against. Cheap when nothing was cached.
    fn invalidate_all_snapshots(&mut self) {
        for (_, doc) in &mut self.documents {
            doc.snapshot.get_mut().take();
        }
    }

    /// Get the source text for an open Wado document.
    #[must_use]
    pub fn get_document(&self, uri: &str) -> Option<&str> {
        self.documents.get(uri).map(|d| d.text.as_str())
    }

    /// Each open document's URI and text, of every language.
    pub fn open_documents(&self) -> impl Iterator<Item = (&str, &str)> {
        self.documents
            .iter()
            .map(|(uri, doc)| (uri.as_str(), doc.text.as_str()))
            .chain(
                self.texts
                    .iter()
                    .map(|(uri, text)| (uri.as_str(), text.as_str())),
            )
    }

    /// The file of each error analysing the open document `uri` reports,
    /// `None` for one that names no file. Empty exactly when the analysis ran
    /// to completion without one, so a query over the workspace `uri` imports
    /// answers for all of it.
    pub async fn analysis_errors<H: CompilerHost>(
        &self,
        uri: &str,
        host: &H,
    ) -> Vec<Option<String>> {
        let snapshot = self
            .snapshot(uri, host)
            .await
            .expect("an analysis probes an open document");
        let mut errors: Vec<Option<String>> = snapshot
            .diagnostics
            .iter()
            .filter(|d| d.severity == CompilerSeverity::Error)
            .map(|d| d.span.as_ref().map(|span| span.file.clone()))
            .collect();
        if errors.is_empty() && !snapshot.sem.is_complete() {
            errors.push(None);
        }
        errors
    }

    /// The file of each module analysing the open document `uri` loads as a
    /// generator's output.
    pub async fn generated_files<H: CompilerHost>(&self, uri: &str, host: &H) -> Vec<String> {
        let snapshot = self
            .snapshot(uri, host)
            .await
            .expect("an analysis probes an open document");
        snapshot
            .sem
            .modules
            .keys()
            .filter(|module| matches!(module, ModuleSource::Redirected { .. }))
            .filter_map(ModuleSource::file)
            .collect()
    }

    /// Compute (or reuse) a [`Snapshot`] for the given document.
    ///
    /// On a cache hit returns the same `Rc` so call sites that issue
    /// back-to-back queries on the same document version pay the
    /// semantics pipeline's cost only once. The snapshot also captures
    /// every `CompilerDiagnostic` emitted during that pass, so
    /// `diagnostics` can answer from the same cache without re-running
    /// the pipeline.
    pub(crate) async fn snapshot<H: CompilerHost>(
        &self,
        uri: &str,
        host: &H,
    ) -> Option<Rc<Snapshot>> {
        let doc = self.documents.get(uri)?;
        // Drop the borrow before the `await` below — the `if let`
        // scrutinee is a temporary that goes out of scope at the end of
        // this block.
        if let Some(cached) = doc.snapshot.borrow().clone() {
            return Some(cached);
        }
        let filename = Uri::new(uri).to_filename();
        let invocations = doc.invocations.clone();
        let collecting_host = DiagnosticCollector::new(host);
        // Three-stage composition: parse once, derive kiln invocations
        // from the parsed entry AST, then drive load + semantics_of with
        // the shared parse result. This avoids the second lex+parse of
        // the entry source that the `wado_compiler::semantics`
        // convenience would otherwise do, and threads the
        // InvocationIndex through without the LSP having to know the
        // loader's source-based entry point.
        let sem = build_semantics(&doc.text, &filename, invocations, &collecting_host).await;
        let snapshot = Rc::new(Snapshot {
            sem,
            diagnostics: collecting_host.take_diagnostics(),
            semantic: RefCell::new(None),
        });
        *doc.snapshot.borrow_mut() = Some(snapshot.clone());
        Some(snapshot)
    }

    /// Build a [`QueryContext`] for the given document and hand it to
    /// `f`. Returns `default` when the document is closed or its
    /// semantics snapshot cannot be computed.
    ///
    /// Every position-bearing query — `definition`, `hover`, `references`,
    /// `document_highlight` — goes through here. The shared closure body
    /// keeps the snapshot cache lookup and `QueryContext` construction
    /// in one place; feature functions take a single `&QueryContext`
    /// instead of threading the five inputs by hand.
    async fn with_query_ctx<H, F, R>(&self, uri: &str, host: &H, default: R, f: F) -> R
    where
        H: CompilerHost,
        F: FnOnce(&QueryContext<'_>) -> R,
    {
        let Some(snapshot) = self.snapshot(uri, host).await else {
            return default;
        };
        let Some(doc_text) = self.documents.get(uri).map(|d| d.text.as_str()) else {
            return default;
        };
        let ctx = QueryContext::new(&snapshot.sem, doc_text, uri, self.position_encoding);
        f(&ctx)
    }

    /// Find the definition of the symbol at the given position.
    pub async fn definition<H: CompilerHost>(
        &self,
        uri: &str,
        position: Position,
        host: &H,
    ) -> Option<DefinitionResult> {
        self.with_query_ctx(uri, host, None, |ctx| {
            definition::find_definition(ctx, position)
        })
        .await
    }

    /// The path-scoped declarations and module bounds of what `uri` loads
    /// ([`wado_compiler::reach_report`]), or only the declaration `notation`
    /// names. `uri` is a synthetic entry that only imports the package's
    /// modules, and `left_out` are those it does not load.
    pub async fn reach_report<H: CompilerHost>(
        &self,
        uri: &str,
        notation: Option<&wado_compiler::symbol_notation::SymbolNotation>,
        left_out: &[String],
        host: &H,
    ) -> Result<Vec<ReachEntry>, SymbolQueryError> {
        let Some(notation) = notation else {
            let snapshot = self
                .snapshot(uri, host)
                .await
                .ok_or(SymbolQueryError::Unavailable)?;
            return Ok(reach_report(&snapshot.sem, left_out));
        };
        let (snapshot, def) = self.resolve_symbol_def(uri, notation, false, host).await?;
        Ok(reach_of(&snapshot.sem, def.ast_id, left_out)
            .into_iter()
            .collect())
    }

    /// Snapshot `uri` and resolve a [symbol
    /// notation](wado_compiler::symbol_notation) to its [`Definition`].
    ///
    /// Shared by the name-based query methods. `uri` must be an open document
    /// that loads the notation's module (typically a synthetic entry that
    /// `use`s it); the module resolves relative to that entry, so relative
    /// paths anchor at its directory while `core:` / `wasi:` modules are
    /// location-independent. On [`SymbolQueryError::NotFound`] the error
    /// carries the module's public symbol names as suggestions.
    async fn resolve_symbol_def<H: CompilerHost>(
        &self,
        uri: &str,
        notation: &wado_compiler::symbol_notation::SymbolNotation,
        public_only: bool,
        host: &H,
    ) -> Result<(Rc<Snapshot>, wado_compiler::Definition), SymbolQueryError> {
        use wado_compiler::SymbolResolveError;
        let snapshot = self
            .snapshot(uri, host)
            .await
            .ok_or(SymbolQueryError::Unavailable)?;
        match snapshot.sem.resolve_symbol_notation(notation) {
            Ok(def) => Ok((snapshot, def)),
            Err(SymbolResolveError::ModuleNotLoaded) => Err(SymbolQueryError::ModuleNotFound),
            Err(SymbolResolveError::SymbolNotFound) => {
                let module = (snapshot.sem.resolve_notation_module(&notation.module))
                    .expect("the notation's module resolved, or it would not be loaded");
                let available = match &notation.receiver {
                    Some(receiver) => {
                        snapshot
                            .sem
                            .type_member_names(&module, receiver, public_only)
                    }
                    None => snapshot.sem.module_symbol_names(&module, public_only),
                };
                Err(SymbolQueryError::NotFound { available })
            }
        }
    }

    /// Build a [`QueryContext`] over `uri`'s cached snapshot. The caller owns
    /// the `Rc<Snapshot>` so the borrow outlives the context.
    fn query_ctx_over<'a>(&'a self, snapshot: &'a Snapshot, uri: &'a str) -> QueryContext<'a> {
        QueryContext::new(
            &snapshot.sem,
            self.documents.get(uri).map_or("", |d| d.text.as_str()),
            uri,
            self.position_encoding,
        )
    }

    /// Resolve a symbol notation to a definition location. `public_only` only
    /// affects the suggestions on a miss (public symbols vs. everything).
    pub async fn definition_by_symbol<H: CompilerHost>(
        &self,
        uri: &str,
        notation: &wado_compiler::symbol_notation::SymbolNotation,
        public_only: bool,
        host: &H,
    ) -> Result<DefinitionResult, SymbolQueryError> {
        let (snapshot, def) = self
            .resolve_symbol_def(uri, notation, public_only, host)
            .await?;
        let sem = &snapshot.sem;
        let span = def.span.ok_or(SymbolQueryError::NoLocation)?;
        Ok(DefinitionResult {
            uri: location::def_uri(sem, def.ast_id, uri).ok_or(SymbolQueryError::NoLocation)?,
            range: text::span_to_range(&span, None, self.position_encoding),
        })
    }

    /// Compute hover info for a symbol named by notation. With `public_only`,
    /// a type's rendering matches `wado doc` (private fields elided, only `pub`
    /// inherent members listed); otherwise everything is shown.
    pub async fn hover_by_symbol<H: CompilerHost>(
        &self,
        uri: &str,
        notation: &wado_compiler::symbol_notation::SymbolNotation,
        public_only: bool,
        host: &H,
    ) -> Result<HoverResult, SymbolQueryError> {
        let (snapshot, def) = self
            .resolve_symbol_def(uri, notation, public_only, host)
            .await?;
        let sem = &snapshot.sem;
        // Module-level symbols render from the symbol table; methods and free
        // functions reached by AstId (e.g. `Type::m`) render from the AST.
        if let Some(symbol) = sem.symbol_at(def.ast_id) {
            return hover::hover_for_item_symbol(sem, symbol, public_only)
                .ok_or(SymbolQueryError::NoLocation);
        }
        if let Some((function, contracts)) = sem.function_with_contracts_at(def.ast_id) {
            return Ok(hover::hover_for_function(function, contracts));
        }
        Err(SymbolQueryError::NoLocation)
    }

    /// Find every reference to a symbol named by notation, across the loaded
    /// module graph. `include_declaration` adds the declaration site.
    pub async fn references_by_symbol<H: CompilerHost>(
        &self,
        uri: &str,
        notation: &wado_compiler::symbol_notation::SymbolNotation,
        include_declaration: bool,
        public_only: bool,
        host: &H,
    ) -> Result<Vec<ReferenceLocation>, SymbolQueryError> {
        let (snapshot, def) = self
            .resolve_symbol_def(uri, notation, public_only, host)
            .await?;
        let ctx = self.query_ctx_over(&snapshot, uri);
        Ok(references::references_for_def(
            &ctx,
            def.ast_id,
            include_declaration,
        ))
    }

    /// Rename the declaration `target` names to `new_name`, checked against an
    /// analysis of the renamed sources (see the `rename` module). `uri` is an
    /// open document that loads every module the rename may reach, typically
    /// a synthetic entry importing the whole package. `wire` says what a
    /// renamed member's wire name does. Nothing is written: the plan says what
    /// to write.
    pub async fn rename<H: CompilerHost>(
        &self,
        uri: &str,
        target: &RenameTarget<'_>,
        new_name: &str,
        wire: WireNames,
        host: &H,
    ) -> Result<RenamePlan, RenameError> {
        let snapshot = self
            .snapshot(uri, host)
            .await
            .ok_or(RenameError::Unavailable)?;
        let doc = self.documents.get(uri).ok_or(RenameError::Unavailable)?;
        let errors = rename::analysis_faults(&snapshot.diagnostics, snapshot.sem.is_complete());
        if !errors.is_empty() {
            return Err(RenameError::Incomplete { errors });
        }
        let sem = &snapshot.sem;
        let entry = &sem.entry_module_source;
        let texts = package_texts(sem, &doc.text, host).await?;
        let text_of = |module: &ModuleSource| texts.get(module).cloned();
        let def = rename::target_def(sem, target, text_of)?;
        let draft = rename::draft(sem, def, new_name, wire, text_of)?;

        let renamed_texts = draft.renamed_texts();
        let files: IndexMap<String, Vec<u8>> = renamed_texts
            .iter()
            .filter(|(module, _)| *module != entry)
            .filter_map(|(module, text)| Some((module.file()?, text.clone().into_bytes())))
            .collect();
        let entry_text = renamed_texts
            .get(entry)
            .cloned()
            .unwrap_or_else(|| doc.text.clone());
        let overlay = rename::Overlay::new(host, files);
        let collector = DiagnosticCollector::silencing(&overlay);
        let renamed = build_semantics(
            &entry_text,
            &Uri::new(uri).to_filename(),
            doc.invocations.clone(),
            &collector,
        )
        .await;
        let errors = rename::analysis_faults(&collector.take_diagnostics(), renamed.is_complete());
        rename::verify(&draft, &renamed, errors)?;
        Ok(draft.into_plan(|module| location::module_uri(entry, module, uri)))
    }

    /// The name a rename at `position` of the open document `uri` replaces:
    /// its range and its text. `None` where nothing there is renamable: no
    /// name, one that can be no other, such as `self`, or a declaration outside
    /// the package. Only the document's own analysis answers, so a rename this
    /// admits can still be refused once the whole package is read.
    pub async fn prepare_rename<H: CompilerHost>(
        &self,
        uri: &str,
        position: Position,
        host: &H,
    ) -> Option<(Range, String)> {
        let snapshot = self.snapshot(uri, host).await?;
        let doc = self.documents.get(uri)?;
        let sem = &snapshot.sem;
        let texts = package_texts(sem, &doc.text, host).await.ok()?;
        let (line, column) =
            text::lsp_position_to_line_col(&doc.text, position, self.position_encoding);
        let (def, name) = rename::name_at(
            sem,
            &sem.entry_module_source,
            &doc.text,
            line,
            column,
            |module| texts.get(module).cloned(),
        )?;
        if !rename::within_package(sem, def) {
            return None;
        }
        let range = text::byte_range_to_range(&doc.text, name.clone(), self.position_encoding);
        Some((range, doc.text[name].to_string()))
    }

    /// Highlight every occurrence (Read/Write) of a symbol named by notation
    /// inside its own defining module. Returns the defining module's URI
    /// alongside the highlights (they all live in that one file).
    pub async fn document_highlight_by_symbol<H: CompilerHost>(
        &self,
        uri: &str,
        notation: &wado_compiler::symbol_notation::SymbolNotation,
        public_only: bool,
        host: &H,
    ) -> Result<(String, Vec<DocumentHighlight>), SymbolQueryError> {
        let (snapshot, def) = self
            .resolve_symbol_def(uri, notation, public_only, host)
            .await?;
        let sem = &snapshot.sem;
        let def_uri = location::module_uri(&sem.entry_module_source, &def.module, uri);
        let ctx = self.query_ctx_over(&snapshot, uri);
        let highlights = document_highlight::highlights_for_def(&ctx, def.ast_id, &def.module);
        Ok((def_uri, highlights))
    }

    /// Compute hover information for the symbol at the given position
    /// (public-API view: container types render like `wado doc`).
    pub async fn hover<H: CompilerHost>(
        &self,
        uri: &str,
        position: Position,
        host: &H,
    ) -> Option<HoverResult> {
        self.hover_with(uri, position, true, host).await
    }

    /// [`Engine::hover`] with explicit member visibility: `public_only = false`
    /// shows private fields too (the `wado query --all` view).
    pub async fn hover_with<H: CompilerHost>(
        &self,
        uri: &str,
        position: Position,
        public_only: bool,
        host: &H,
    ) -> Option<HoverResult> {
        self.with_query_ctx(uri, host, None, |ctx| {
            hover::find_hover_opts(ctx, position, public_only)
        })
        .await
    }

    /// Find every reference to the symbol named at the given position.
    pub async fn references<H: CompilerHost>(
        &self,
        uri: &str,
        position: Position,
        include_declaration: bool,
        host: &H,
    ) -> Vec<ReferenceLocation> {
        self.with_query_ctx(uri, host, Vec::new(), |ctx| {
            references::find_references(ctx, position, include_declaration)
        })
        .await
    }

    /// The document's declarations and the references its code makes, as a
    /// SCIP document with paths relative to `root` (a directory URI ending in
    /// `/`).
    pub async fn scip_document<H: CompilerHost>(
        &self,
        uri: &str,
        root: &str,
        host: &H,
    ) -> Option<scip::ScipDocument> {
        self.with_query_ctx(uri, host, None, |ctx| Some(scip::document(ctx, root)))
            .await
    }

    /// Find every occurrence of the symbol named at the given position
    /// **inside the requested document**. References from other files are
    /// filtered out — see [`Engine::references`] for the cross-file lookup.
    pub async fn document_highlight<H: CompilerHost>(
        &self,
        uri: &str,
        position: Position,
        host: &H,
    ) -> Vec<DocumentHighlight> {
        self.with_query_ctx(uri, host, Vec::new(), |ctx| {
            document_highlight::document_highlight(ctx, position)
        })
        .await
    }

    /// Compute inlay hints in the requested `range` of the document.
    ///
    /// Returns inferred-type hints for `let` / closure / `for-of` bindings
    /// that lack an explicit annotation, plus parameter-name hints for
    /// free-function and method call sites. Hints anchored outside the
    /// requested `range` are filtered out.
    pub async fn inlay_hints<H: CompilerHost>(
        &self,
        uri: &str,
        range: Range,
        host: &H,
    ) -> Vec<InlayHint> {
        self.with_query_ctx(uri, host, Vec::new(), |ctx| {
            inlay_hints::inlay_hints(ctx, range)
        })
        .await
    }

    /// Resolve a `core:` / `wasi:` URI to its bundled stdlib source.
    ///
    /// Powers `workspace/textDocumentContent` so editors can open
    /// `core:cli` / `wasi:filesystem/types.wado` jump-to-definition targets
    /// even though the source lives only in the compiler's binary.
    /// Tolerates the rfc3986-normalised form `core:/cli` that some clients
    /// emit when round-tripping the URI through their parser.
    #[must_use]
    pub fn text_document_content(&self, uri: &str) -> Option<&'static str> {
        let parsed = Uri::new(uri);
        let scheme = match parsed.scheme() {
            UriScheme::Core => "core",
            UriScheme::Wasi => "wasi",
            _ => return None,
        };
        // `Uri::scheme` returned Core/Wasi, so the URI is guaranteed to
        // contain `:`; the helper unwraps the same split rather than
        // doing it twice.
        let rest = parsed
            .rest()
            .expect("scheme matched, so `:` is present in the URI");
        // Canonical form (`core:cli`) hits get_stdlib_module without an
        // intermediate allocation; only the normalised form (`core:/cli`)
        // needs its slash stripped and the URI re-formed.
        match rest.strip_prefix('/') {
            None => wado_compiler::stdlib::get_stdlib_module(uri),
            Some(path) => wado_compiler::stdlib::get_stdlib_module(&format!("{scheme}:{path}")),
        }
    }

    /// Compute semantic tokens for the given document.
    ///
    /// Returns delta-encoded token data for LSP `textDocument/semanticTokens/full`.
    /// Reuses the cached [`Semantics`] snapshot so identifiers are classified by
    /// their resolved symbol kind. When the snapshot cannot be built (loader
    /// failure), classification falls back to lexer/AST heuristics so
    /// highlighting still appears — see [`semantic_tokens::compute`].
    pub async fn semantic_tokens<H: CompilerHost>(&self, uri: &str, host: &H) -> Vec<u32> {
        // Take the snapshot first (an owned `Rc`) so no borrow of `self` is
        // held across the `.await`; then borrow the document text.
        let snapshot = self.snapshot(uri, host).await;
        let Some(doc) = self.documents.get(uri) else {
            return Vec::new();
        };
        let sem = snapshot.as_ref().map(|s| &s.sem);
        let tokens = semantic_tokens::compute(&doc.text, sem);
        semantic_tokens::delta_encode(&tokens, &doc.text, self.position_encoding)
    }

    /// Compute diagnostics for the given document.
    ///
    /// Reads from the snapshot cache populated by [`Engine::snapshot`].
    /// The semantics pipeline runs at most once per document version
    /// regardless of which queries the client issued first.
    ///
    /// Only diagnostics belonging to `uri` are returned. LSP publishes per
    /// document, so one whose `span.file` names an imported module would draw
    /// its squiggle at that file's line and column inside the open one; the
    /// imported file reports its own errors when the client opens it. A
    /// span-less diagnostic is about the request itself and is always kept,
    /// anchored at the document start: the loader reports its hard failures
    /// (`ModuleNotFound` above all) without a span, and the same failure
    /// returns `Semantics::empty`, so dropping it leaves a file that looks
    /// clean and answers nothing.
    ///
    /// A diagnostic with a span but no file is dropped, so the compiler owes
    /// every located diagnostic its module (`Elaborator::emit` /
    /// `Logger::error_in`, never `Logger::error`). Its e2e host asserts that
    /// on emit.
    ///
    /// Kept columns are re-encoded in the negotiated position encoding.
    ///
    /// Unused / dead-code warnings are applied here (not baked into the
    /// snapshot, so [`Engine::set_unused_diagnostics`] stays live).
    pub async fn diagnostics<H: CompilerHost>(&self, uri: &str, host: &H) -> Vec<Diagnostic> {
        let Some(snapshot) = self.snapshot(uri, host).await else {
            return Vec::new();
        };
        let filename = Uri::new(uri).to_filename();
        let encoding = self.position_encoding;
        let lines = self
            .documents
            .get(uri)
            .map(|d| text::LineIndex::new(&d.text));
        // A bundled module opened as a document is reported under its bundled
        // identity once it is loaded, and under its path before.
        let entry = snapshot.sem.entry_module_source.source_path();
        let convert = |d: &CompilerDiagnostic| {
            let span = d.span.as_ref();
            if span.is_some_and(|s| s.file != filename && s.file != entry) {
                return None;
            }
            diagnostics::from_compiler_diagnostic(d, lines.as_ref(), encoding)
        };
        let semantic = snapshot.semantic_diagnostics();
        let lints = wado_compiler::lint_diagnostics(
            &snapshot.sem,
            wado_compiler::Lints::default(),
            self.unused_diagnostics,
            false,
        );
        snapshot
            .diagnostics
            .iter()
            .chain(semantic.iter())
            .chain(lints.iter())
            .filter_map(&convert)
            .collect()
    }
}

impl Default for Engine {
    fn default() -> Self {
        Self::new()
    }
}

/// A `CompilerHost` wrapper that forwards file loading and diagnostic
/// emission to an inner host, while also capturing every emitted
/// diagnostic into an internal buffer. Forwarding preserves the inner
/// host's side effects (logging, error counting) so wrapping is
/// observationally invisible to it — unless it was built by
/// [`DiagnosticCollector::silencing`].
pub(crate) struct DiagnosticCollector<'a, H> {
    inner: &'a H,
    diagnostics: std::sync::Mutex<Vec<CompilerDiagnostic>>,
    forward: bool,
}

impl<'a, H> DiagnosticCollector<'a, H> {
    fn new(inner: &'a H) -> Self {
        Self {
            inner,
            diagnostics: std::sync::Mutex::new(Vec::new()),
            forward: true,
        }
    }

    /// Collect without forwarding: the wrapped host never learns of a
    /// diagnostic emitted through this one.
    pub(crate) fn silencing(inner: &'a H) -> Self {
        Self {
            forward: false,
            ..Self::new(inner)
        }
    }

    fn take_diagnostics(self) -> Vec<CompilerDiagnostic> {
        // Recover from poisoning: a panic inside the inner host's
        // `emit_diagnostic` would otherwise propagate via `unwrap()`
        // and kill every subsequent snapshot build for the rest of the
        // process — fatal for a long-running LSP server.
        self.diagnostics
            .into_inner()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

// Delegate every non-diagnostic capability to the wrapped host — the collector
// only intercepts diagnostics. Falling back to the trait defaults would silently
// drop the host's dependency index (path *and* component deps), so
// `use { … } from "<dep>"` would fail to resolve on the LSP path, and would turn
// `source_exists`'s stat back into a full read.
#[deny(clippy::missing_trait_methods)]
impl<H: CompilerHost> CompilerHost for DiagnosticCollector<'_, H> {
    async fn load_source(&self, path: &str) -> Result<Vec<u8>, wado_compiler::SourceError> {
        self.inner.load_source(path).await
    }

    async fn source_exists(&self, path: &str) -> bool {
        self.inner.source_exists(path).await
    }

    async fn open_source(
        &self,
        path: &str,
        integrity: Option<wado_compiler::remote::Integrity>,
    ) -> Result<std::sync::Arc<dyn wado_compiler::SourceReader>, wado_compiler::SourceError> {
        self.inner.open_source(path, integrity).await
    }

    async fn load_source_prefix(
        &self,
        path: &str,
        extent: Option<u64>,
    ) -> Result<Vec<u8>, wado_compiler::SourceError> {
        self.inner.load_source_prefix(path, extent).await
    }

    async fn load_remote(
        &self,
        url: &str,
        extent: Option<u64>,
        integrity: Option<wado_compiler::remote::Integrity>,
    ) -> Result<Vec<u8>, wado_compiler::SourceError> {
        self.inner.load_remote(url, extent, integrity).await
    }

    async fn load_file(
        &self,
        path: &str,
        extent: Option<u64>,
        integrity: Option<wado_compiler::remote::Integrity>,
    ) -> Result<Vec<u8>, wado_compiler::SourceError> {
        self.inner.load_file(path, extent, integrity).await
    }

    fn save_internal_artifact(&self, file_stem: &str, bytes: &[u8]) -> Option<String> {
        self.inner.save_internal_artifact(file_stem, bytes)
    }

    fn emit_diagnostic(&self, diagnostic: CompilerDiagnostic) {
        // Capture for the snapshot cache, then forward so the inner host's
        // own side effects (e.g. CLI stderr logging) still happen.
        // Recover from a poisoned lock so a panic in a prior `inner.emit_diagnostic`
        // call doesn't take down every subsequent capture.
        self.diagnostics
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(diagnostic.clone());
        if self.forward {
            self.inner.emit_diagnostic(diagnostic);
        }
    }

    fn phase_starting(&self) {
        self.inner.phase_starting();
    }

    fn dependency_index(&self) -> wado_compiler::DependencyIndex {
        self.inner.dependency_index()
    }

    fn serves_core(&self) -> bool {
        self.inner.serves_core()
    }

    fn module_dir(&self, path: &str) -> wado_compiler::ModuleDir {
        self.inner.module_dir(path)
    }

    fn package_index(&self, root: &str) -> wado_compiler::DependencyIndex {
        self.inner.package_index(root)
    }

    fn unpackaged_index(&self) -> wado_compiler::DependencyIndex {
        self.inner.unpackaged_index()
    }

    fn env_var(&self, name: &str) -> Option<String> {
        self.inner.env_var(name)
    }

    fn stdlib_module_read(&self, import_path: &str) {
        self.inner.stdlib_module_read(import_path);
    }

    fn run_generator(
        &self,
        component_wasm: &[u8],
        request: wado_compiler::GeneratorRequest,
    ) -> impl std::future::Future<
        Output = Result<wado_compiler::GeneratorResponse, wado_compiler::GeneratorRunnerError>,
    > + Send {
        self.inner.run_generator(component_wasm, request)
    }

    fn probe_generator(
        &self,
        component_wasm: &[u8],
        request: &wado_compiler::ProbeRequest,
    ) -> impl std::future::Future<
        Output = Result<Vec<Option<u64>>, wado_compiler::GeneratorRunnerError>,
    > + Send {
        self.inner.probe_generator(component_wasm, request)
    }
}

/// The text of each module of the entry's package `sem` loads, what a rename
/// may edit: the entry's from `entry_text`, the rest as `host` reads them.
async fn package_texts<H: CompilerHost>(
    sem: &Semantics,
    entry_text: &str,
    host: &H,
) -> Result<IndexMap<ModuleSource, String>, RenameError> {
    let entry = &sem.entry_module_source;
    let mut texts: IndexMap<ModuleSource, String> = IndexMap::new();
    for module in sem.modules.keys().filter(|m| m.is_entry_package()) {
        let text = if module == entry {
            entry_text.to_string()
        } else if let Some(path) = module.file() {
            // The analysis just read it, so a failure here is the file
            // changing underneath: refuse rather than miss its references.
            let unreadable = |reason: String| RenameError::Incomplete {
                errors: vec![format!("{path}: {reason}")],
            };
            let bytes = host
                .load_source(&path)
                .await
                .map_err(|e| unreadable(e.to_string()))?;
            String::from_utf8(bytes).map_err(|e| unreadable(e.to_string()))?
        } else {
            continue;
        };
        texts.insert(module.clone(), text);
    }
    Ok(texts)
}

/// Drive the compiler frontend's three stages — `parse`, `load`,
/// `semantics_of` — over `source`, interleaving kiln invocation
/// discovery between parse and load so the entry AST is shared instead
/// of parsed twice.
///
/// `supplied` is the document's precomputed [`InvocationIndex`], which
/// [`kiln::prepare_invocations`] completes from the outputs on disk.
///
/// Every failure path emits its diagnostic directly through `host` and
/// returns [`Semantics::empty`], so callers see a uniformly-shaped
/// (possibly empty) snapshot regardless of which stage bailed.
async fn build_semantics<H: CompilerHost>(
    source: &str,
    filename: &str,
    supplied: InvocationIndex,
    host: &H,
) -> Semantics {
    let parsed = wado_compiler::parse(source);
    // Report each recovered lex/parse error, then continue with the partial
    // AST so position queries resolve in the regions outside the error. A
    // load/bind failure on the partial AST still degrades to
    // `Semantics::empty()` below; recovery helps only when binding succeeds.
    // `tests/parse_error.rs` pins this.
    for d in parsed.diagnostics(Some(filename)) {
        host.emit_diagnostic(d);
    }
    let invocations = kiln::prepare_invocations(filename, &parsed.ast, supplied, host).await;
    match wado_compiler::load(
        parsed,
        Some(filename),
        host,
        invocations,
        LogLevel::default(),
    )
    .await
    {
        Ok(loaded) => wado_compiler::semantics_of(loaded, host, LogLevel::default()),
        Err(e) => {
            host.emit_diagnostic(e.into());
            Semantics::empty()
        }
    }
}

#[cfg(test)]
mod version_tests {
    use super::*;

    /// A version is found under any spelling of the document's URI: the
    /// client may escape what the server leaves as it is.
    #[test]
    fn a_version_is_kept_by_the_document_not_its_spelling() {
        let mut engine = Engine::new();
        engine.set_document_version("file:///tmp/a%40b/README.md", 3);
        assert_eq!(
            engine.document_version("file:///tmp/a@b/README.md"),
            Some(3)
        );
        engine.close_document("file:///tmp/a@b/README.md");
        assert_eq!(engine.document_version("file:///tmp/a%40b/README.md"), None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::in_memory_host;
    use futures::executor::block_on;

    #[test]
    fn test_open_and_close_document() {
        let mut engine = Engine::new();
        engine.open_document("file:///test.wado", "fn run() {}".to_string());
        assert_eq!(
            engine.get_document("file:///test.wado"),
            Some("fn run() {}")
        );
        engine.close_document("file:///test.wado");
        assert_eq!(engine.get_document("file:///test.wado"), None);
    }

    #[test]
    fn test_update_document() {
        let mut engine = Engine::new();
        engine.open_document("file:///test.wado", "let x = 1;".to_string());
        engine.update_document("file:///test.wado", "let x = 2;".to_string());
        assert_eq!(engine.get_document("file:///test.wado"), Some("let x = 2;"));
    }

    #[test]
    fn test_update_invalidates_snapshot_cache() {
        // Populate the cache via snapshot() first, then verify
        // update_document drops it. Without populating, a tautological
        // assertion would pass even if the invalidation logic were
        // removed.
        let mut engine = Engine::new();
        engine.open_document("file:///t.wado", "fn a() {}".to_string());
        let host = in_memory_host(&[]);
        let _ = block_on(engine.snapshot("file:///t.wado", &host)).expect("snapshot");
        assert!(
            engine
                .documents
                .get("file:///t.wado")
                .unwrap()
                .snapshot
                .borrow()
                .is_some(),
            "snapshot should populate the cache",
        );
        engine.update_document("file:///t.wado", "fn b() {}".to_string());
        assert!(
            engine
                .documents
                .get("file:///t.wado")
                .unwrap()
                .snapshot
                .borrow()
                .is_none(),
            "update should invalidate the cache",
        );
    }

    #[test]
    fn test_update_invalidates_cross_document_snapshots() {
        // Cross-file imports mean a cached Semantics for foo.wado may
        // depend on bar.wado's text. Editing bar.wado must invalidate
        // foo.wado's cache, otherwise hover/definition return stale
        // type info indefinitely.
        let mut engine = Engine::new();
        engine.open_document("file:///foo.wado", "fn a() {}".to_string());
        engine.open_document("file:///bar.wado", "fn b() {}".to_string());
        let host = in_memory_host(&[]);
        let _ = block_on(engine.snapshot("file:///foo.wado", &host)).expect("foo snapshot");
        let _ = block_on(engine.snapshot("file:///bar.wado", &host)).expect("bar snapshot");
        engine.update_document("file:///bar.wado", "fn bb() {}".to_string());
        assert!(
            engine
                .documents
                .get("file:///foo.wado")
                .unwrap()
                .snapshot
                .borrow()
                .is_none(),
            "editing bar.wado must invalidate foo.wado's snapshot",
        );
    }

    #[test]
    fn diagnostic_collector_forwards_to_inner_host() {
        // The collector wraps the user-provided host. Inner host's
        // emit_diagnostic must still receive every diagnostic — its
        // side effects (logging, error counting) would otherwise vanish
        // silently when Engine::snapshot wraps the host.
        let text = "fn f() -> i32 { return \"oops\"; }";
        let host = in_memory_host(&[("/t.wado", text)]);
        let mut engine = Engine::new();
        engine.open_document("file:///t.wado", text.to_string());
        let _ = block_on(engine.snapshot("file:///t.wado", &host)).expect("snapshot");
        assert!(
            !host.diagnostics().is_empty(),
            "inner host should have received forwarded diagnostics",
        );
    }

    #[test]
    fn text_document_content_resolves_core_module() {
        let engine = Engine::new();
        let text = engine.text_document_content("core:cli").unwrap();
        assert!(text.contains("println"));
    }

    #[test]
    fn text_document_content_resolves_wasi_interface() {
        let engine = Engine::new();
        let text = engine
            .text_document_content("wasi:filesystem/types.wado")
            .unwrap();
        assert!(text.contains("Descriptor"));
    }

    #[test]
    fn text_document_content_tolerates_normalized_uri() {
        let engine = Engine::new();
        assert!(engine.text_document_content("core:/cli").is_some());
    }

    #[test]
    fn text_document_content_rejects_unknown_scheme() {
        let engine = Engine::new();
        assert!(engine.text_document_content("file:///etc/passwd").is_none());
    }

    #[test]
    fn text_document_content_rejects_unknown_module() {
        let engine = Engine::new();
        assert!(engine.text_document_content("core:nonexistent").is_none());
    }
}
