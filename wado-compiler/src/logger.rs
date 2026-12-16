//! A `Logger` wrapping `CompilerHost` as the pipeline's single error-reporting
//! channel: every phase's `logger.error_in(module, typed_error)?` converts the
//! typed error to a `Diagnostic`, stamps the module's file onto a span carrying
//! none, emits it, and bails once the count reaches `MAX_ERRORS`. Emitting
//! immediately gives IDEs real-time errors and keeps the compiler syscall-free.

use std::cell::Cell;

use crate::ast::AstIdSpace;
use crate::compiler_host::{
    Code, CompilerHost, Diagnostic, DiagnosticSpan, LogLevel, Severity, SpanEmitter,
};
use crate::hashmap;
use crate::loader::PathSite;
use crate::module_source::{ModuleSource, ParseModules};

/// Maximum number of errors before compilation is aborted
pub const MAX_ERRORS: usize = 100;

/// Signal that compilation has been aborted (too many errors or fatal error).
///
/// Propagated via `Result<T, Bail>` and the `?` operator through internal
/// compiler methods. Caught at phase boundaries in the pipeline.
///
/// `Bail` carries no error information — all error details have already been
/// emitted to the `CompilerHost` via the `Logger` before `Bail` is returned.
#[derive(Debug, Clone, Copy)]
pub struct Bail;

impl std::fmt::Display for Bail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "compilation failed")
    }
}

impl std::error::Error for Bail {}

/// Logger for the compilation pipeline: the unified channel every error and
/// informational message goes through, bailing at `MAX_ERRORS`. A diagnostic's
/// file is stamped from the module the caller holds (`error_in` / `error_at`),
/// never from ambient state, so no phase can forget it; `error(err)` is for one
/// that already carries its own location.
pub struct Logger<'a, H: CompilerHost> {
    host: &'a H,
    level: LogLevel,
    error_count: Cell<usize>,
    /// Faults offered, counting the ones the dedup swallowed.
    offered_error_count: Cell<usize>,
    /// Nesting depth of [`Logger::quiet`] scopes. While non-zero, an error is
    /// dropped instead of emitted and does not count.
    quiet_depth: Cell<usize>,
    /// The errors each open [`Logger::defer`] scope holds back, innermost
    /// last.
    deferred: std::cell::RefCell<Vec<Vec<Diagnostic>>>,
    /// Error diagnostics already emitted. A signature is walked by more than
    /// one phase, and the same message at the same place is the same fault —
    /// saying it twice gives the reader nothing to act on.
    reported: std::cell::RefCell<hashmap::IndexSet<String>>,
    /// Which module's parse minted each id space, over the loaded set. What
    /// turns a span's [`crate::ast::AstIdSpace`] into the file it indexes.
    parses: std::cell::RefCell<ParseModules>,
    /// Each wasm asset's file -> the path of the `use` where a diagnostic in
    /// its bindings is reported. The bindings are synthesized, so a location in
    /// them indexes no text.
    asset_origins: std::cell::RefCell<hashmap::IndexMap<String, PathSite>>,
}

/// Drops error diagnostics for as long as it lives. See [`Logger::quiet`].
pub struct QuietScope<'l> {
    depth: &'l Cell<usize>,
}

impl Drop for QuietScope<'_> {
    fn drop(&mut self) {
        self.depth.set(self.depth.get() - 1);
    }
}

/// Holds error diagnostics back for as long as it lives. See [`Logger::defer`].
pub struct DeferScope<'l> {
    deferred: &'l std::cell::RefCell<Vec<Vec<Diagnostic>>>,
    depth: usize,
}

impl DeferScope<'_> {
    /// Close the scope, answering what it held.
    pub fn finish(self) -> Vec<Diagnostic> {
        let mut deferred = self.deferred.borrow_mut();
        assert_eq!(
            deferred.len(),
            self.depth,
            "defer scopes close innermost first"
        );
        deferred.pop().expect("an open scope holds its entry")
    }
}

impl<'a, H: CompilerHost> Logger<'a, H> {
    /// Create a new logger with the given host and log level
    pub fn new(host: &'a H, level: LogLevel) -> Self {
        Self {
            host,
            level,
            error_count: Cell::new(0),
            offered_error_count: Cell::new(0),
            quiet_depth: Cell::new(0),
            deferred: std::cell::RefCell::default(),
            reported: std::cell::RefCell::default(),
            parses: std::cell::RefCell::default(),
            asset_origins: std::cell::RefCell::default(),
        }
    }

    /// Record where each asset's bindings report ([`crate::loader::LoadResult::asset_origins`]).
    pub fn register_asset_origins(&self, origins: impl IntoIterator<Item = (String, PathSite)>) {
        self.asset_origins.borrow_mut().extend(origins);
    }

    /// Record which module each loaded parse belongs to, so a diagnostic's span
    /// can name its own file. Called once the loader has the set; a span from a
    /// parse not in it falls back to the reporting caller's module.
    pub fn register_parses(&self, parses: &ParseModules) {
        self.parses.borrow_mut().extend(parses);
    }

    /// The file a span's own parse indexes, if that parse is a loaded module
    /// with a loadable path. A synthetic entry (`<stdin>`, `<entry>`) has none,
    /// and answering with its empty path would blank a file the caller knew.
    fn file_of_parse(&self, space: AstIdSpace) -> Option<String> {
        let file = self.parses.borrow().module_of_space(space)?.source_path();
        (!file.is_empty()).then_some(file)
    }

    /// Access the underlying `CompilerHost` for callers that need to
    /// relay pre-built diagnostics without contributing to the error count
    /// (e.g. soft-warn paths like the kiln `Options` descriptor extractor).
    pub fn host(&self) -> &'a H {
        self.host
    }

    // === Compilation error methods (counted, may bail) ===

    /// Drop error diagnostics until the returned scope is dropped, leaving the
    /// error count untouched.
    ///
    /// For a *query* that answers by running machinery which also reports —
    /// argument synthesis walking a nested method call through the lookup the
    /// real elaboration will run anyway. That walk reaches the same node
    /// afterwards and reports there, so emitting from the query would duplicate
    /// the diagnostic. Never use it to silence a decision the compiler commits
    /// to.
    pub fn quiet(&self) -> QuietScope<'_> {
        self.quiet_depth.set(self.quiet_depth.get() + 1);
        QuietScope {
            depth: &self.quiet_depth,
        }
    }

    /// Hold error diagnostics back until the returned scope finishes, counting
    /// each as offered, so a walk asking whether it reported is answered
    /// truly.
    ///
    /// For a pass the compiler commits to unless what it learns sends it to
    /// resolve again under a new expectation: the caller [`Self::replay`]s what
    /// the scope held when it keeps the pass, and drops it when the new pass
    /// will report for itself. A scope opened inside another hands what it
    /// replays to the outer one.
    pub fn defer(&self) -> DeferScope<'_> {
        let mut deferred = self.deferred.borrow_mut();
        deferred.push(Vec::new());
        DeferScope {
            deferred: &self.deferred,
            depth: deferred.len(),
        }
    }

    /// Report what a [`Self::defer`] scope held.
    pub fn replay(&self, diags: Vec<Diagnostic>) -> Result<(), Bail> {
        for diag in diags {
            self.deliver_error(diag)?;
        }
        Ok(())
    }

    /// Whether a [`Self::quiet`] scope is open, so a walk that only reports
    /// can skip the work.
    pub fn is_quiet(&self) -> bool {
        self.quiet_depth.get() > 0
    }

    /// The one way a diagnostic reaches the host, so nothing leaves without the
    /// file its span indexes. Severity decides nothing here: a warning from a
    /// foreign body is as misfiled as an error would be.
    fn emit(&self, diag: Diagnostic) {
        self.host.emit_diagnostic(self.attributed(diag));
    }

    /// Count the diagnostic, emit it, and signal `Bail` at `MAX_ERRORS`.
    fn emit_error(&self, diag: Diagnostic) -> Result<(), Bail> {
        // Attributed up front: `identity` dedups on the file, so it has to be
        // the resolved one.
        let diag = self.attributed(diag);
        if self.quiet_depth.get() > 0 {
            return Ok(());
        }
        self.offered_error_count
            .set(self.offered_error_count.get() + 1);
        self.deliver_error(diag)
    }

    /// `diag` back, or `None` once the innermost open [`Self::defer`] scope
    /// holds it.
    fn unless_held(&self, diag: Diagnostic) -> Option<Diagnostic> {
        match self.deferred.borrow_mut().last_mut() {
            Some(held) => {
                held.push(diag);
                None
            }
            None => Some(diag),
        }
    }

    /// Hold an offered error in the innermost [`Self::defer`] scope, or dedup,
    /// count and emit it.
    fn deliver_error(&self, diag: Diagnostic) -> Result<(), Bail> {
        let Some(diag) = self.unless_held(diag) else {
            return Ok(());
        };
        if let Some(identity) = Self::identity(&diag)
            && !self.reported.borrow_mut().insert(identity)
        {
            return Ok(());
        }
        let count = self.error_count.get() + 1;
        self.error_count.set(count);
        self.emit(diag);
        if count >= MAX_ERRORS {
            Err(Bail)
        } else {
            Ok(())
        }
    }

    /// What makes two diagnostics the same fault: one place, one severity, one
    /// message. `None` where the span names no file — an offset alone is not a
    /// place.
    fn identity(diag: &Diagnostic) -> Option<String> {
        let span = diag.span.as_ref().filter(|span| !span.file.is_empty())?;
        Some(format!(
            "{}:{}:{}\u{1}{:?}\u{1}{:?}\u{1}{}",
            span.file, span.line, span.column, diag.severity, diag.code, diag.message
        ))
    }

    /// Name the file a located diagnostic's coordinates index, from the span's
    /// own parse. This outranks what a caller supplied: a body walked away from
    /// home — a trait's default synthesized into an impl — is where the
    /// reporting walk's module is the wrong answer.
    fn attributed(&self, mut diag: Diagnostic) -> Diagnostic {
        if let Some(span) = diag.span.as_mut()
            && let Some(file) = self.file_of_parse(span.space)
        {
            span.file = file;
        }
        self.at_asset_origin(diag)
    }

    /// A diagnostic in an asset's bindings, moved to the `use` that imported
    /// the asset.
    fn at_asset_origin(&self, mut diag: Diagnostic) -> Diagnostic {
        let Some(span) = diag.span.as_mut() else {
            return diag;
        };
        if let Some(origin) = self.asset_origins.borrow().get(&span.file) {
            diag.message = format!("in the bindings of `{}`: {}", origin.written, diag.message);
            *span = origin.at.clone();
        }
        diag
    }

    /// Stamp `file` onto a diagnostic's span when neither the span's parse nor
    /// an earlier caller named one.
    fn with_file(mut diag: Diagnostic, file: &str) -> Diagnostic {
        if let Some(span) = diag.span.as_mut()
            && span.file.is_empty()
        {
            span.file = file.to_string();
        }
        diag
    }

    /// Report a compilation error attributed to `module`'s source file.
    pub fn error_in(&self, module: &ModuleSource, err: impl Into<Diagnostic>) -> Result<(), Bail> {
        self.error_at(&module.source_path(), err)
    }

    /// Like [`Self::error_in`], for callers that hold a display filename
    /// rather than a [`ModuleSource`].
    pub fn error_at(&self, file: &str, err: impl Into<Diagnostic>) -> Result<(), Bail> {
        self.emit_error(Self::with_file(err.into(), file))
    }

    /// Report an error whose diagnostic already carries its own location
    /// (parser/lexer errors) or has none.
    pub fn error(&self, err: impl Into<Diagnostic>) -> Result<(), Bail> {
        self.emit_error(err.into())
    }

    /// Report a fatal compilation error. Always returns `Err(Bail)`.
    ///
    /// Use for errors that make it impossible to continue the current phase.
    pub fn fatal(&self, err: impl Into<Diagnostic>) -> Result<(), Bail> {
        // A quiet scope drops the report, not the bail: the query that opened
        // it must still unwind, and the real walk reaches the same node and
        // reports there.
        if self.quiet_depth.get() > 0 {
            return Err(Bail);
        }
        self.offered_error_count
            .set(self.offered_error_count.get() + 1);
        let Some(diag) = self.unless_held(err.into()) else {
            return Err(Bail);
        };
        self.error_count.set(self.error_count.get() + 1);
        self.emit(diag);
        Err(Bail)
    }

    /// Report multiple errors from an external source.
    /// Returns `Err(Bail)` if the error limit is reached.
    pub fn extend(
        &self,
        errors: impl IntoIterator<Item = impl Into<Diagnostic>>,
    ) -> Result<(), Bail> {
        for err in errors {
            self.error(err)?;
        }
        Ok(())
    }

    /// Check if any errors have been reported
    pub fn has_errors(&self) -> bool {
        self.error_count.get() > 0
    }

    /// Get the number of errors reported
    pub fn error_count(&self) -> usize {
        self.error_count.get()
    }

    /// Faults offered, the already-said among them included. A walk asking
    /// whether it reported reads this; the dedup holds `error_count` still.
    pub fn offered_error_count(&self) -> usize {
        self.offered_error_count.get()
    }

    /// Return `Ok(value)` if no errors have been reported, `Err(Bail)` otherwise.
    pub fn ok_or_bail<T>(&self, value: T) -> Result<T, Bail> {
        if self.has_errors() {
            Err(Bail)
        } else {
            Ok(value)
        }
    }

    // === Informational logging (fire-and-forget, filtered by level) ===

    /// Whether a diagnostic of `severity` would be emitted at the current level.
    /// Lets callers skip building a diagnostic that would be filtered out.
    pub fn would_log(&self, severity: Severity) -> bool {
        self.should_log(severity)
    }

    /// Check if the given severity should be logged at the current level
    fn should_log(&self, severity: Severity) -> bool {
        match self.level {
            // Fatal is always logged regardless of level
            LogLevel::Off => severity == Severity::Fatal,
            LogLevel::Error => matches!(severity, Severity::Fatal | Severity::Error),
            LogLevel::Warn => {
                matches!(
                    severity,
                    Severity::Fatal | Severity::Error | Severity::Warning
                )
            }
            LogLevel::Info => {
                matches!(
                    severity,
                    Severity::Fatal | Severity::Error | Severity::Warning | Severity::Info
                )
            }
            LogLevel::Debug => true,
        }
    }

    /// Log a warning (informational, not counted as error)
    pub fn warn(&self, code: Code, message: impl Into<String>) {
        if self.should_log(Severity::Warning) {
            self.emit(Diagnostic {
                severity: Severity::Warning,
                code,
                message: message.into(),
                span: None,
            });
        }
    }

    /// Log a warning carrying a source span.
    ///
    /// Used by span-bearing lints (unused diagnostics). The caller builds the
    /// `DiagnosticSpan` with its own file (`DiagnosticSpan::from_span(span,
    /// Some(file))`); no file is stamped here.
    pub fn warn_at(&self, code: Code, message: impl Into<String>, span: DiagnosticSpan) {
        if self.should_log(Severity::Warning) {
            self.emit(Diagnostic {
                severity: Severity::Warning,
                code,
                message: message.into(),
                span: Some(span),
            });
        }
    }

    /// Log an info message
    pub fn info(&self, message: impl Into<String>) {
        if self.should_log(Severity::Info) {
            self.emit(Diagnostic {
                severity: Severity::Info,
                code: Code::Log,
                message: message.into(),
                span: None,
            });
        }
    }

    /// Emit an optimizer remark at info level, carrying a source span.
    ///
    /// Remarks report residual costs that survived optimization (see WEP
    /// `wep-2026-06-03-optimizer-remarks.md`). They are gated at `Info`
    /// severity; since the CLI is quiet by default (`warn`), seeing them takes
    /// `--log-level info`. The span lets the source location be rendered, and
    /// the `remark:` prefix is added here so call sites pass only the bare
    /// message.
    pub fn remark(&self, message: impl Into<String>, span: DiagnosticSpan) {
        if self.should_log(Severity::Info) {
            self.emit(Diagnostic {
                severity: Severity::Info,
                code: Code::Remark,
                message: format!("remark: {}", message.into()),
                span: Some(span),
            });
        }
    }

    /// Log a debug message
    pub fn debug(&self, message: impl Into<String>) {
        if self.should_log(Severity::Debug) {
            self.emit(Diagnostic {
                severity: Severity::Debug,
                code: Code::Log,
                message: message.into(),
                span: None,
            });
        }
    }

    // === Span tracking ===

    /// Start a span for tracking
    ///
    /// Returns a `SpanGuard` that emits `SpanEnd` when dropped.
    /// The CLI or host implementation can add timestamps to track timing.
    pub fn span(&self, name: &str) -> SpanGuard<'_, 'a, H> {
        self.span_start(name);

        SpanGuard {
            logger: self,
            name: name.to_string(),
        }
    }

    /// Emit a span start marker
    ///
    /// Use this when RAII pattern (`span()`) doesn't work due to borrow conflicts.
    /// Must be paired with a corresponding `span_end()` call.
    pub fn span_start(&self, name: &str) {
        if self.should_log(Severity::Debug) {
            self.emit(Diagnostic {
                severity: Severity::Debug,
                code: Code::SpanStart,
                message: name.to_string(),
                span: None,
            });
        }
    }

    /// Emit a span end marker
    ///
    /// Use this when RAII pattern (`span()`) doesn't work due to borrow conflicts.
    /// Must be paired with a corresponding `span_start()` call.
    pub fn span_end(&self, name: &str) {
        if self.should_log(Severity::Debug) {
            self.emit(Diagnostic {
                severity: Severity::Debug,
                code: Code::SpanEnd,
                message: name.to_string(),
                span: None,
            });
        }
    }
}

/// RAII guard for span tracking
///
/// When dropped, emits a `SpanEnd` diagnostic with the span name.
/// The CLI or host implementation can use timestamps to measure duration.
pub struct SpanGuard<'l, 'a, H: CompilerHost> {
    logger: &'l Logger<'a, H>,
    name: String,
}

impl<H: CompilerHost> Drop for SpanGuard<'_, '_, H> {
    fn drop(&mut self) {
        self.logger.span_end(&self.name);
    }
}

impl<H: CompilerHost> SpanEmitter for Logger<'_, H> {
    fn span_start(&self, name: &str) {
        Logger::span_start(self, name);
    }
    fn span_end(&self, name: &str) {
        Logger::span_end(self, name);
    }
    fn debug(&self, message: &str) {
        Logger::debug(self, message);
    }
}

/// Minimal error-reporting slice of [`Logger`], letting a phase diagnose
/// without taking the host type parameter — the counterpart to [`SpanEmitter`]
/// for profiling.
pub trait ErrorSink {
    /// Report an error that makes it impossible to continue the phase.
    fn fatal_in(&self, module: &ModuleSource, diagnostic: Diagnostic) -> Bail;
}

impl<H: CompilerHost> ErrorSink for Logger<'_, H> {
    fn fatal_in(&self, module: &ModuleSource, diagnostic: Diagnostic) -> Bail {
        let diagnostic = Self::with_file(diagnostic, &module.source_path());
        self.fatal(diagnostic).expect_err("fatal always bails")
    }
}

/// A [`Logger`] bound to one module, so code threading a single `logger`
/// value (recursive validators) need not also thread a [`ModuleSource`].
/// Obtain one with [`Logger::in_module`].
pub struct ModuleDiag<'l, 'a, H: CompilerHost> {
    logger: &'l Logger<'a, H>,
    module: &'l ModuleSource,
}

impl<H: CompilerHost> ModuleDiag<'_, '_, H> {
    /// Report a compilation error attributed to the bound module's file.
    pub fn error(&self, err: impl Into<Diagnostic>) -> Result<(), Bail> {
        self.logger.error_in(self.module, err)
    }
}

impl<'a, H: CompilerHost> Logger<'a, H> {
    /// Bind this logger to `module`, so diagnostics emitted through the
    /// returned [`ModuleDiag`] are attributed to `module`'s file.
    pub fn in_module<'l>(&'l self, module: &'l ModuleSource) -> ModuleDiag<'l, 'a, H> {
        ModuleDiag {
            logger: self,
            module,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::AstIdSpace;
    use crate::compiler_host::{DiagnosticSpan, InMemoryCompilerHost};

    #[test]
    fn test_logger_levels() {
        let host = InMemoryCompilerHost::new();
        let logger = Logger::new(&host, LogLevel::Warn);

        // Debug and info should be filtered out
        logger.debug("debug message");
        logger.info("info message");
        logger.warn(Code::UnsupportedFeature, "warning message");
        // Use a direct Diagnostic for error (not a typed error)
        let _ = logger.error(Diagnostic {
            severity: Severity::Error,
            code: Code::TypeMismatch,
            message: "error message".to_string(),
            span: None,
        });

        let diags = host.diagnostics();
        assert_eq!(diags.len(), 2);
        assert_eq!(diags[0].severity, Severity::Warning);
        assert_eq!(diags[1].severity, Severity::Error);
    }

    #[test]
    fn test_span_guard() {
        let host = InMemoryCompilerHost::new();
        let logger = Logger::new(&host, LogLevel::Debug);

        {
            let _span = logger.span("test_phase");
            // Span is active
        }
        // Span should be closed

        let diags = host.diagnostics();
        assert_eq!(diags.len(), 2);
        assert_eq!(diags[0].code, Code::SpanStart);
        assert_eq!(diags[0].message, "test_phase");
        assert_eq!(diags[1].code, Code::SpanEnd);
        assert_eq!(diags[1].message, "test_phase");
    }

    #[test]
    fn test_log_level_off() {
        let host = InMemoryCompilerHost::new();
        let logger = Logger::new(&host, LogLevel::Off);

        // Warnings and info/debug are filtered
        logger.warn(Code::UnsupportedFeature, "warning");
        logger.info("info");
        logger.debug("debug");

        let diags = host.diagnostics();
        assert!(diags.is_empty());
    }

    #[test]
    fn test_error_counting_and_bail() {
        let host = InMemoryCompilerHost::new();
        let logger = Logger::new(&host, LogLevel::Error);

        // Push MAX_ERRORS - 1 errors (should all succeed)
        for i in 0..MAX_ERRORS - 1 {
            let result = logger.error(Diagnostic {
                severity: Severity::Error,
                code: Code::TypeMismatch,
                message: format!("error {i}"),
                span: None,
            });
            assert!(result.is_ok());
        }

        // The MAX_ERRORS-th error should trigger Bail
        let result = logger.error(Diagnostic {
            severity: Severity::Error,
            code: Code::TypeMismatch,
            message: "final error".to_string(),
            span: None,
        });
        assert!(result.is_err());
        assert_eq!(logger.error_count(), MAX_ERRORS);
    }

    /// The same fault at the same place is printed once, so only the offered
    /// count moves for the second report.
    #[test]
    fn test_dedup_moves_only_the_offered_count() {
        let host = InMemoryCompilerHost::new();
        let logger = Logger::new(&host, LogLevel::Error);
        let twice = || Diagnostic {
            severity: Severity::Error,
            code: Code::TypeMismatch,
            message: "unknown function 'T::default'".to_string(),
            span: Some(DiagnosticSpan {
                file: "a.wado".to_string(),
                line: 3,
                column: 46,
                end_line: None,
                end_column: None,
                space: AstIdSpace::FRESH,
            }),
        };

        let _ = logger.error(twice());
        assert_eq!(logger.error_count(), 1);
        assert_eq!(logger.offered_error_count(), 1);

        let before = logger.offered_error_count();
        let _ = logger.error(twice());
        assert_eq!(logger.error_count(), 1, "the dedup keeps it from printing");
        assert!(
            logger.offered_error_count() > before,
            "but the second walk did report, and must be able to tell"
        );
    }

    /// A deferred error counts as offered at once, prints only when replayed,
    /// and an inner scope's replay lands in the outer one.
    #[test]
    fn test_defer_counts_holds_and_replays() {
        let host = InMemoryCompilerHost::new();
        let logger = Logger::new(&host, LogLevel::Error);
        let error = |message: &str| Diagnostic {
            severity: Severity::Error,
            code: Code::TypeMismatch,
            message: message.to_string(),
            span: None,
        };

        let outer = logger.defer();
        let _ = logger.error(error("outer"));
        let inner = logger.defer();
        let _ = logger.error(error("inner"));
        assert_eq!(logger.offered_error_count(), 2);
        assert_eq!(logger.error_count(), 0, "held, not printed");

        let _ = logger.replay(inner.finish());
        let held = outer.finish();
        assert_eq!(held.len(), 2, "the inner replay went to the outer scope");
        assert_eq!(logger.error_count(), 0);

        let _ = logger.replay(held);
        assert_eq!(logger.error_count(), 2);
        assert_eq!(
            logger.offered_error_count(),
            2,
            "a replay offers nothing new"
        );

        let dropped = logger.defer();
        let _ = logger.error(error("superseded"));
        drop(dropped.finish());
        assert_eq!(
            logger.error_count(),
            2,
            "a finished scope not replayed prints nothing"
        );
    }

    #[test]
    fn test_fatal_always_bails() {
        let host = InMemoryCompilerHost::new();
        let logger = Logger::new(&host, LogLevel::Error);

        let result = logger.fatal(Diagnostic {
            severity: Severity::Fatal,
            code: Code::TypeMismatch,
            message: "fatal error".to_string(),
            span: None,
        });
        assert!(result.is_err());
        assert_eq!(logger.error_count(), 1);
    }

    #[test]
    fn test_ok_or_bail() {
        let host = InMemoryCompilerHost::new();
        let logger = Logger::new(&host, LogLevel::Error);

        // No errors → Ok
        assert!(logger.ok_or_bail(42).is_ok());

        // With errors → Err
        let _ = logger.error(Diagnostic {
            severity: Severity::Error,
            code: Code::TypeMismatch,
            message: "error".to_string(),
            span: None,
        });
        assert!(logger.ok_or_bail(42).is_err());
    }

    #[test]
    fn test_error_at_stamps_empty_span_file() {
        let host = InMemoryCompilerHost::new();
        let logger = Logger::new(&host, LogLevel::Error);

        let _ = logger.error_at(
            "test.wado",
            Diagnostic {
                severity: Severity::Error,
                code: Code::TypeMismatch,
                message: "error".to_string(),
                span: Some(DiagnosticSpan {
                    file: String::new(),
                    line: 10,
                    column: 5,
                    end_line: None,
                    end_column: None,
                    space: AstIdSpace::FRESH,
                }),
            },
        );

        let diags = host.diagnostics();
        assert_eq!(diags[0].span.as_ref().unwrap().file, "test.wado");
    }

    #[test]
    fn test_error_at_does_not_override_existing_file() {
        let host = InMemoryCompilerHost::new();
        let logger = Logger::new(&host, LogLevel::Error);

        let _ = logger.error_at(
            "outer.wado",
            Diagnostic {
                severity: Severity::Error,
                code: Code::TypeMismatch,
                message: "error".to_string(),
                span: Some(DiagnosticSpan {
                    file: "inner.wado".to_string(),
                    line: 10,
                    column: 5,
                    end_line: None,
                    end_column: None,
                    space: AstIdSpace::FRESH,
                }),
            },
        );

        let diags = host.diagnostics();
        assert_eq!(diags[0].span.as_ref().unwrap().file, "inner.wado");
    }

    #[test]
    fn test_a_bindings_diagnostic_lands_on_the_use_that_imported_them() {
        let host = InMemoryCompilerHost::new();
        let logger = Logger::new(&host, LogLevel::Error);
        logger.register_asset_origins([(
            "./sub/c.wasm".to_string(),
            PathSite {
                written: "./c.wasm".to_string(),
                at: DiagnosticSpan {
                    file: "sub/t.wado".to_string(),
                    line: 3,
                    column: 31,
                    end_line: Some(3),
                    end_column: Some(41),
                    space: AstIdSpace::FRESH,
                },
            },
        )]);

        let _ = logger.error_at(
            "./sub/c.wasm",
            Diagnostic {
                severity: Severity::Error,
                code: Code::UnknownType,
                message: "unknown type 'Inner'".to_string(),
                span: Some(DiagnosticSpan {
                    file: String::new(),
                    line: 1,
                    column: 1,
                    end_line: None,
                    end_column: None,
                    space: AstIdSpace::FRESH,
                }),
            },
        );

        let diags = host.diagnostics();
        let span = diags[0].span.as_ref().unwrap();
        assert_eq!(span.file, "sub/t.wado");
        assert_eq!((span.line, span.column), (3, 31));
        assert_eq!(
            diags[0].message,
            "in the bindings of `./c.wasm`: unknown type 'Inner'"
        );
    }

    #[test]
    fn test_fatal_always_logged_even_at_off() {
        let host = InMemoryCompilerHost::new();
        let logger = Logger::new(&host, LogLevel::Off);

        let _ = logger.fatal(Diagnostic {
            severity: Severity::Fatal,
            code: Code::TypeMismatch,
            message: "fatal error".to_string(),
            span: None,
        });

        let diags = host.diagnostics();
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].severity, Severity::Fatal);
    }
}
