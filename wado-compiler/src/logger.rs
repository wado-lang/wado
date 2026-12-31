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
    /// What the innermost [`Logger::withholding`] scope has kept back.
    withheld: std::cell::RefCell<Option<Withheld>>,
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
    /// The files another compile of the same run reports on. See
    /// [`Logger::defer_to_other_compiles`].
    judged_elsewhere: std::cell::RefCell<hashmap::IndexSet<String>>,
    /// Nesting depth of [`Logger::judged_here`] scopes. While non-zero, no
    /// diagnostic is left to another compile.
    judged_here_depth: Cell<usize>,
}

/// The errors one [`Logger::withholding`] scope kept back.
struct Withheld {
    /// The scope's own quiet depth. A [`Logger::quiet`] query nested in it
    /// answers by erring, so what that drops is no fault of the scope's.
    depth: usize,
    faults: hashmap::IndexSet<String>,
}

/// Holds a [`Logger::quiet`] or [`Logger::judged_here`] open for as long as it
/// lives.
pub struct DepthScope<'l> {
    depth: &'l Cell<usize>,
}

impl Drop for DepthScope<'_> {
    fn drop(&mut self) {
        self.depth.set(self.depth.get() - 1);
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
            withheld: std::cell::RefCell::default(),
            reported: std::cell::RefCell::default(),
            parses: std::cell::RefCell::default(),
            asset_origins: std::cell::RefCell::default(),
            judged_elsewhere: std::cell::RefCell::default(),
            judged_here_depth: Cell::new(0),
        }
    }

    /// Report every diagnostic until the returned scope is dropped, wherever it
    /// lies: what is judged inside it, no other compile judges.
    pub fn judged_here(&self) -> DepthScope<'_> {
        self.judged_here_depth.set(self.judged_here_depth.get() + 1);
        DepthScope {
            depth: &self.judged_here_depth,
        }
    }

    /// Leave the diagnostics located in `files` to the compiles that judge
    /// them, all but what only this compile decides
    /// ([`Code::is_package_judgement`]). A diagnostic judges the source as written, so the other
    /// compile reports the same one. An error still counts here.
    pub fn defer_to_other_compiles(&self, files: impl IntoIterator<Item = String>) {
        self.judged_elsewhere.borrow_mut().extend(files);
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
    pub fn quiet(&self) -> DepthScope<'_> {
        self.quiet_depth.set(self.quiet_depth.get() + 1);
        DepthScope {
            depth: &self.quiet_depth,
        }
    }

    /// Run `body` in a [`Self::quiet`] scope, and answer the faults it kept
    /// back as well: each by its place and its code, since the message names
    /// types that a later run of the same walk may read differently.
    pub fn withholding<R>(&self, body: impl FnOnce() -> R) -> (R, hashmap::IndexSet<String>) {
        let _quiet = self.quiet();
        let outer = self.withheld.replace(Some(Withheld {
            depth: self.quiet_depth.get(),
            faults: hashmap::IndexSet::default(),
        }));
        let answer = body();
        let own = self.withheld.replace(outer);
        (answer, own.expect("the scope set it").faults)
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
        let diag = self.attributed(diag);
        let judged_elsewhere = self.judged_here_depth.get() == 0
            && (diag.span.as_ref())
                .is_some_and(|span| self.judged_elsewhere.borrow().contains(&span.file));
        if judged_elsewhere && !diag.code.is_package_judgement() {
            return;
        }
        self.host.emit_diagnostic(diag);
    }

    /// Count the diagnostic, emit it, and signal `Bail` at `MAX_ERRORS`.
    fn emit_error(&self, diag: Diagnostic) -> Result<(), Bail> {
        // Attributed up front: `identity` dedups on the file, so it has to be
        // the resolved one.
        let diag = self.attributed(diag);
        if self.quiet_depth.get() > 0 {
            if let Some(withheld) = self.withheld.borrow_mut().as_mut()
                && withheld.depth == self.quiet_depth.get()
            {
                withheld.faults.insert(Self::place(&diag));
            }
            return Ok(());
        }
        self.offered_error_count
            .set(self.offered_error_count.get() + 1);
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
        diag.span.as_ref().filter(|span| !span.file.is_empty())?;
        Some(format!(
            "{}\u{1}{:?}\u{1}{}",
            Self::place(diag),
            diag.severity,
            diag.message
        ))
    }

    /// Where `diag` lies, and under which code.
    fn place(diag: &Diagnostic) -> String {
        let at = (diag.span.as_ref())
            .map(|span| format!("{}:{}:{}", span.file, span.line, span.column))
            .unwrap_or_default();
        format!("{at}\u{1}{:?}", diag.code)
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
        self.error_count.set(self.error_count.get() + 1);
        self.offered_error_count
            .set(self.offered_error_count.get() + 1);
        self.emit(err.into());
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

    /// Log an info carrying a source span, as [`Self::warn_at`] does a warning.
    pub fn info_at(&self, code: Code, message: impl Into<String>, span: DiagnosticSpan) {
        if self.should_log(Severity::Info) {
            self.emit(Diagnostic {
                severity: Severity::Info,
                code,
                message: message.into(),
                span: Some(span),
            });
        }
    }

    /// Emit an optimizer remark at info level, carrying a source span.
    ///
    /// A remark tells whoever writes the program what the optimizer left (see
    /// WEP `wep-2026-06-03-optimizer-remarks.md`). They are gated at `Info`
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
        self.host.phase_starting();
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
