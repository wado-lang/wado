//! Compiler host abstraction for I/O operations
//!
//! This module provides the `CompilerHost` trait that abstracts source loading
//! and diagnostic output, enabling the compiler to run in different environments:
//! - CLI with filesystem access
//! - Browser with in-memory sources
//! - LSP with editor buffers
//!
//! Loading and diagnostics are one trait because a host without I/O of its own
//! always supplies both, and no caller pairs one host's sources with another's
//! diagnostics. Loading is async so a host can fetch over HTTP or yield to a
//! browser's event loop.
//!
//! The compiler serves the standard library itself. A host that served it
//! would have to know `core:*` and `wasi:*`, and every host would carry a copy.

use std::future::Future;
use std::sync::Arc;

use crate::ast::AstIdSpace;
use crate::hashmap;
use crate::kiln::options_check::CanonicalOptions;
use crate::module_path::module_parent_dir;
use crate::remote::{Integrity, PinMismatch, PinnedBy, held_to_use, is_remote};
use crate::token::{Span, widen};
use wado_path_pattern::WadoPath;

/// Log level for filtering diagnostics and log messages
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub enum LogLevel {
    /// Show all messages including debug
    Debug,
    /// Show info, warnings, and errors
    #[default]
    Info,
    /// Show only warnings and errors
    Warn,
    /// Show only errors
    Error,
    /// Show nothing
    Off,
}

/// Severity level for diagnostics
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    /// Fatal error (immediately stops compilation, e.g., too many errors)
    Fatal,
    /// Compilation error (prevents successful compilation)
    Error,
    /// Warning (compilation continues but may indicate issues)
    Warning,
    /// Informational message
    Info,
    /// Debug message
    Debug,
}

impl std::fmt::Display for Severity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Severity::Fatal => write!(f, "fatal"),
            Severity::Error => write!(f, "error"),
            Severity::Warning => write!(f, "warning"),
            Severity::Info => write!(f, "info"),
            Severity::Debug => write!(f, "debug"),
        }
    }
}

/// Diagnostic code for categorizing messages
///
/// Named codes without payloads for clear categorization.
/// The actual details go in the `Diagnostic::message` field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Code {
    // Lexer and parser errors
    /// Source the lexer or the parser could not read as Wado
    InvalidSyntax,

    // Name resolution and binding errors
    /// A name that reaches no declaration, binding, or labeled block
    UndefinedVariable,
    /// A receiver type that has no member by the name the call spells
    MethodNotFound,
    /// A `use` naming a symbol its module does not export
    ImportNotFound,
    /// Duplicate definition
    DuplicateDefinition,
    /// Cannot assign to immutable variable
    ImmutableAssignment,
    /// Variable used before it was definitely initialized
    UninitializedVariable,
    /// Function declared without a body where nothing supplies one
    MissingFunctionBody,
    /// An `#[unavailable]` that cannot report what it was written to report
    MalformedUnavailable,
    /// A site naming a declaration that reports a reason instead of a body
    Unavailable,

    // Type errors
    /// A value whose type is not the one the position requires
    TypeMismatch,
    /// A count the declaration does not take: arguments, type arguments, or a
    /// trait method's parameters
    ArityMismatch,
    /// A callee whose type is not a function
    NotCallable,
    /// Inference has nothing to settle a type from, so the site must spell it
    NeedsTypeAnnotation,
    /// A type that does not implement a trait a bound requires
    TraitBoundNotSatisfied,
    /// More than one candidate applies, and nothing ranks them
    AmbiguousCandidate,
    /// A method reached through a trait that is not imported here
    TraitNotImported,
    /// A trait or `impl` declaration that cannot stand as written
    TraitDeclInvalid,
    /// A declaration whose `affine` mark disagrees with what it holds
    AffineDeclaration,
    /// An affine type argument for a type parameter not declared `affine`
    AffineArgument,
    /// A receiver whose mode or presence does not match the declaration
    ReceiverMismatch,
    /// A struct literal whose fields do not match the declaration
    StructFieldMismatch,
    /// A path that must deliver a value and does not
    MissingReturn,
    /// A closure written where its form is not admitted
    ClosureInvalid,
    /// A type with no representation at the Component Model boundary
    CmBoundaryType,
    /// A `with ... do` whose handler does not implement the effect, or a
    /// handler method body that breaks a rule of `resume`
    EffectHandlerInvalid,
    /// A body that breaks a rule of `yield`
    ProjectionInvalid,
    /// A call or a handler install demanding an effect the position does not hold
    MissingEffect,
    /// An impl method declaring an effect its trait method leaves out
    EffectNotInTrait,
    /// A default value, a global initializer or a contract clause that performs
    /// an effect
    EffectNotAllowed,
    /// A contract clause that writes, or hands a callee the means to write,
    /// state it did not create
    ContractWrite,
    /// Unknown type name
    UnknownType,
    /// A generic type whose instances name ever larger instances of
    /// themselves, so a program would need infinitely many types
    ExpandingRecursion,
    /// A generic function instantiated at a type argument deeper or larger
    /// than the compiler takes
    InstanceTypeLimit,
    /// Invalid type cast
    InvalidCast,
    /// Generic function reference cannot be typed at this position:
    /// missing or mismatching turbofish, no usable expected type, or
    /// arity mismatch against an expected `fn(...)` signature.
    GenericFunctionRef,
    /// A `vouched` whose operand is not a call to a function with a
    /// `contract` clause
    VouchedInvalid,

    // Module errors
    /// An import path that resolves to no module
    ModuleNotFound,
    /// Circular dependency detected
    CircularDependency,
    /// A `#![stdlib]` that does not name a bundled stdlib module
    StdlibAttr,
    /// Import of a symbol that is not visible at the import site
    /// (file-private, or `internal` reached from another package).
    PrivateSymbol,
    /// A path in `internal(…)` or `#![internal(…)]` that names no place in
    /// the package.
    InvalidReachPath,
    /// A path in `internal(…)` or `#![internal(…)]`, holding no `*`, that
    /// names no file.
    ReachPathNamesNoFile,
    /// An `internal(…)` or `#![internal(…)]` that, its bound applied, admits no
    /// module but its own file.
    ReachNoFurtherThanFile,
    /// A `use ... with { ... }` key nothing reads, or a value of the wrong kind.
    ImportAttrInvalid,

    // I/O errors
    /// File read error
    FileReadError,
    /// A remote file whose content hashes to something other than its pin, or
    /// that nothing pins.
    RemoteIntegrity,

    // Coherence errors
    /// Orphan rule violation
    OrphanRule,

    // Codegen errors
    /// Code generation failed
    CodegenError,
    /// Unsupported feature
    UnsupportedFeature,

    // Span tracking codes (for logging/profiling)
    /// Start of a span (phase, operation, etc.)
    SpanStart,
    /// End of a span (phase, operation, etc.)
    SpanEnd,

    // General logging
    /// Generic log message (info, debug, etc.)
    Log,
    /// Optimizer remark (residual cost that survived optimization).
    Remark,
    /// The applied profile lists functions that changed since it was recorded.
    OutdatedProfile,

    // Unused diagnostics (lints)
    /// A function is never reached from the export boundary.
    DeadFunction,
    /// A global is never reached from the export boundary.
    DeadGlobal,
    /// A function is reached only from `test` blocks, never from production.
    TestOnlyFunction,
    /// A global is reached only from `test` blocks, never from production.
    TestOnlyGlobal,
    /// A `use` brings in a name its module never refers to.
    UnusedImport,
    /// A local variable is never read.
    UnusedVariable,
    /// A function or closure parameter is never read.
    UnusedParameter,
    /// A statement discards a value of a type declared `#[must_use]`.
    UnusedMustUse,
    /// A binder takes a name that already reaches a declaration or an enclosing
    /// binding.
    ShadowedName,
    /// A trait head says nothing about the effects its impls may declare.
    UndecidedEffects,
    /// A program hides an effect from its callers with `#[ambient]`.
    UndeclaredEffects,
    /// A handler scope leaves out an operation its body reaches through the
    /// `extends` family of a resource it handles.
    UnhandledOperation,
    /// A `&` or `&mut` stands where nothing bounds the lend.
    MisplacedLend,
    /// A method takes `self` by value on a type every value of which is
    /// copyable, so each call copies the receiver.
    SelfByValue,
    /// A comparison of an expression with itself, which has one answer: `x == x`.
    SelfComparison,
    /// Integer literals alone overflow their type, `200 as u8 + 100`, or a
    /// literal shift amount lies outside the bit width, `x << 9` on a `u8`.
    ArithmeticOverflow,
    /// An integer `/` or `%` that always traps: `x / 0`.
    UnconditionalTrap,
    /// A hex literal ending in digits that read as a float type: `0x1_f32`.
    HexSuffixLookalike,
    /// A `let … else` whose pattern binds no name: `let == X = y else { … }`.
    BindingFreeLetElse,
    /// A pattern naming one float a rounding step can miss: `1.5 =>`.
    FloatLiteralPattern,
    /// A use of a closure or a slice after a write to what it was made from.
    StaleReference,
    /// A write that may reach what is lent of a cell or a `global`.
    LentWrite,
    /// A `use` of a module only a `wado` host the component is not built for
    /// links.
    UnportableImport,
    /// A use of a variable that conflicts with a lend of a place in it, or a
    /// write to what a guard tests.
    LentPlaceUse,

    // Kiln errors
    /// A generator's `Options` struct uses a shape not supported by Kiln.
    GeneratorOptionsUnsupported,
    /// A generator invocation's options value failed typed validation.
    GeneratorOptionsInvalid,
    /// Generator cache is stale and host cannot re-run generators (consume-only mode).
    KilnStaleCache,
    /// A generator's `probe` takes a parameter no host supplies, or answers
    /// something other than an extent.
    KilnProbeSignature,
    /// A function an entry reaches brings in a CM interface that a world the
    /// entry targets cannot import.
    WorldImport,
    /// A package member that exports a function and that nothing gives a
    /// world, or whose `export(World::name)` names a world it was not given.
    MemberWorld,
    /// An entry does not provide what a world it targets exports: an export
    /// with no function or with two, an `export(World::name)` naming a world
    /// or export there is none of, or a signature the world does not accept.
    WorldConformance,
    /// A `use ... from "<path>"` names a generator, but no invocation produced a
    /// module for it, so there is nothing to import.
    KilnNoGeneratedModule,
    /// A generated `.wado` file on disk has been modified after generation
    /// (cache key matches the per-invocation `<primary>.kiln.json` cache file
    /// but on-disk content does not). The edit is honored — compilation
    /// proceeds against the on-disk content.
    KilnGeneratedModified,
    /// A generated file's `#![generated]` header names a generator or inputs
    /// other than the run that wrote it. The file is written as returned.
    KilnHeaderMismatch,
    /// On a cache miss, the generator produced bytes that differ from the
    /// pre-existing file at the same path. The new bytes overwrite the old.
    KilnGeneratedRegenerated,
    /// Two distinct generator invocations resolve to the same loader identity
    /// and `from` schema but redirect to different generated modules. The
    /// redirect index cannot represent both, so the conflict is reported
    /// instead of silently dropping one.
    KilnRedirectConflict,
    /// A generated module writes an import that would add to the dependency
    /// graph the build resolved before running its generator.
    KilnGeneratedImport,
    /// An attribute no schema in `crate::attribute` describes.
    UnknownAttr,
    /// An attribute written where it does not belong, or with arguments its
    /// schema does not admit.
    AttrMisuse,
    /// A `#[compiler_item("...")]` attribute is malformed — the name
    /// is unknown, the attribute is attached to the wrong declaration
    /// kind, or it appears outside a `core::*` stdlib module.
    CompilerItemAttr,
    /// A `#[storage(...)]` attribute is missing, malformed, or contradicts the
    /// signature it sits on.
    StorageAttr,
    /// An `#[immediate(...)]` attribute is malformed, names something that is
    /// not a parameter, or sits on a declaration with a body.
    ImmediateAttr,
    /// A `#[side_effect(...)]` attribute is missing, malformed, or contradicts
    /// the signature it sits on.
    SideEffectAttr,
    ResourceExtends,
    /// A resource's `#[cm(..., classes = ...)]` does not number its `extends`
    /// tree, or a type pattern narrows to a resource that declares none.
    ResourceClasses,

    // Compile-time parameters (`#[param]`)
    /// A `#[param]` attribute is malformed (on a mutable global, an unknown
    /// argument, an empty `name`, or a non-built-in type in v1).
    ParamAttr,
    /// A `-D NAME=value` override matched no `#[param]` declaration.
    ParamUnknown,
    /// A resolved parameter override could not be converted to the declared type.
    ParamInvalid,
    /// A `#[param]` declaration received no override; the initializer is used.
    ParamMissing,
}

impl Code {
    pub fn is_unused_lint(&self) -> bool {
        matches!(
            self,
            Code::DeadFunction
                | Code::DeadGlobal
                | Code::TestOnlyFunction
                | Code::TestOnlyGlobal
                | Code::UnusedImport
                | Code::UnusedVariable
                | Code::UnusedParameter
        )
    }

    /// Whether only a compile of the whole package decides it: what one module
    /// leaves unused, and what gives a member its world.
    pub fn is_package_judgement(&self) -> bool {
        self.is_unused_lint() || *self == Code::MemberWorld
    }
}

impl std::fmt::Display for Code {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let name = match self {
            Code::InvalidSyntax => "INVALID_SYNTAX",
            Code::UndefinedVariable => "UNDEFINED_VARIABLE",
            Code::MethodNotFound => "METHOD_NOT_FOUND",
            Code::ImportNotFound => "IMPORT_NOT_FOUND",
            Code::DuplicateDefinition => "DUPLICATE_DEFINITION",
            Code::ImmutableAssignment => "IMMUTABLE_ASSIGNMENT",
            Code::UninitializedVariable => "UNINITIALIZED_VARIABLE",
            Code::MissingFunctionBody => "MISSING_FUNCTION_BODY",
            Code::MalformedUnavailable => "MALFORMED_UNAVAILABLE",
            Code::Unavailable => "UNAVAILABLE",
            Code::TypeMismatch => "TYPE_MISMATCH",
            Code::ArityMismatch => "ARITY_MISMATCH",
            Code::NotCallable => "NOT_CALLABLE",
            Code::NeedsTypeAnnotation => "NEEDS_TYPE_ANNOTATION",
            Code::TraitBoundNotSatisfied => "TRAIT_BOUND_NOT_SATISFIED",
            Code::AmbiguousCandidate => "AMBIGUOUS_CANDIDATE",
            Code::TraitNotImported => "TRAIT_NOT_IMPORTED",
            Code::TraitDeclInvalid => "TRAIT_DECL_INVALID",
            Code::AffineDeclaration => "AFFINE_DECLARATION",
            Code::AffineArgument => "AFFINE_ARGUMENT",
            Code::ReceiverMismatch => "RECEIVER_MISMATCH",
            Code::StructFieldMismatch => "STRUCT_FIELD_MISMATCH",
            Code::MissingReturn => "MISSING_RETURN",
            Code::ClosureInvalid => "CLOSURE_INVALID",
            Code::CmBoundaryType => "CM_BOUNDARY_TYPE",
            Code::EffectHandlerInvalid => "EFFECT_HANDLER_INVALID",
            Code::ProjectionInvalid => "PROJECTION_INVALID",
            Code::MissingEffect => "MISSING_EFFECT",
            Code::EffectNotInTrait => "EFFECT_NOT_IN_TRAIT",
            Code::EffectNotAllowed => "EFFECT_NOT_ALLOWED",
            Code::ContractWrite => "CONTRACT_WRITE",
            Code::UnknownType => "UNKNOWN_TYPE",
            Code::ExpandingRecursion => "EXPANDING_RECURSION",
            Code::InstanceTypeLimit => "INSTANCE_TYPE_LIMIT",
            Code::InvalidCast => "INVALID_CAST",
            Code::ModuleNotFound => "MODULE_NOT_FOUND",
            Code::CircularDependency => "CIRCULAR_DEPENDENCY",
            Code::StdlibAttr => "STDLIB_ATTR",
            Code::PrivateSymbol => "PRIVATE_SYMBOL",
            Code::InvalidReachPath => "INVALID_REACH_PATH",
            Code::ReachPathNamesNoFile => "REACH_PATH_NAMES_NO_FILE",
            Code::ReachNoFurtherThanFile => "REACH_NO_FURTHER_THAN_FILE",
            Code::ImportAttrInvalid => "IMPORT_ATTR_INVALID",
            Code::FileReadError => "FILE_READ_ERROR",
            Code::RemoteIntegrity => "REMOTE_INTEGRITY",
            Code::OrphanRule => "ORPHAN_RULE",
            Code::CodegenError => "CODEGEN_ERROR",
            Code::UnsupportedFeature => "UNSUPPORTED_FEATURE",
            Code::SpanStart => "SPAN_START",
            Code::SpanEnd => "SPAN_END",
            Code::Log => "LOG",
            Code::Remark => "REMARK",
            Code::OutdatedProfile => "OUTDATED_PROFILE",
            Code::DeadFunction => "DEAD_FUNCTION",
            Code::DeadGlobal => "DEAD_GLOBAL",
            Code::TestOnlyFunction => "TEST_ONLY_FUNCTION",
            Code::TestOnlyGlobal => "TEST_ONLY_GLOBAL",
            Code::UnusedImport => "UNUSED_IMPORT",
            Code::UnusedVariable => "UNUSED_VARIABLE",
            Code::UnusedParameter => "UNUSED_PARAMETER",
            Code::ShadowedName => "SHADOWED_NAME",
            Code::UndecidedEffects => "UNDECIDED_EFFECTS",
            Code::UndeclaredEffects => "UNDECLARED_EFFECTS",
            Code::UnhandledOperation => "UNHANDLED_OPERATION",
            Code::MisplacedLend => "MISPLACED_LEND",
            Code::SelfByValue => "SELF_BY_VALUE",
            Code::SelfComparison => "SELF_COMPARISON",
            Code::ArithmeticOverflow => "ARITHMETIC_OVERFLOW",
            Code::UnconditionalTrap => "UNCONDITIONAL_TRAP",
            Code::HexSuffixLookalike => "HEX_SUFFIX_LOOKALIKE",
            Code::BindingFreeLetElse => "BINDING_FREE_LET_ELSE",
            Code::UnusedMustUse => "UNUSED_MUST_USE",
            Code::FloatLiteralPattern => "FLOAT_LITERAL_PATTERN",
            Code::StaleReference => "STALE_REFERENCE",
            Code::LentWrite => "LENT_WRITE",
            Code::UnportableImport => "UNPORTABLE_IMPORT",
            Code::LentPlaceUse => "LENT_PLACE_USE",
            Code::GeneratorOptionsUnsupported => "GENERATOR_OPTIONS_UNSUPPORTED",
            Code::GeneratorOptionsInvalid => "GENERATOR_OPTIONS_INVALID",
            Code::KilnStaleCache => "KILN_STALE_CACHE",
            Code::KilnProbeSignature => "KILN_PROBE_SIGNATURE",
            Code::WorldImport => "WORLD_IMPORT",
            Code::MemberWorld => "MEMBER_WORLD",
            Code::WorldConformance => "WORLD_CONFORMANCE",
            Code::KilnNoGeneratedModule => "KILN_NO_GENERATED_MODULE",
            Code::KilnGeneratedModified => "KILN_GENERATED_MODIFIED",
            Code::KilnHeaderMismatch => "KILN_HEADER_MISMATCH",
            Code::KilnGeneratedRegenerated => "KILN_GENERATED_REGENERATED",
            Code::KilnRedirectConflict => "KILN_REDIRECT_CONFLICT",
            Code::KilnGeneratedImport => "KILN_GENERATED_IMPORT",
            Code::UnknownAttr => "UNKNOWN_ATTR",
            Code::AttrMisuse => "ATTR_MISUSE",
            Code::CompilerItemAttr => "COMPILER_ITEM_ATTR",
            Code::StorageAttr => "STORAGE_ATTR",
            Code::ImmediateAttr => "IMMEDIATE_ATTR",
            Code::SideEffectAttr => "SIDE_EFFECT_ATTR",
            Code::ResourceExtends => "RESOURCE_EXTENDS",
            Code::ResourceClasses => "RESOURCE_CLASSES",
            Code::ParamAttr => "PARAM_ATTR",
            Code::ParamUnknown => "PARAM_UNKNOWN",
            Code::ParamInvalid => "PARAM_INVALID",
            Code::ParamMissing => "PARAM_MISSING",
            Code::GenericFunctionRef => "GENERIC_FUNCTION_REF",
            Code::VouchedInvalid => "VOUCHED_INVALID",
        };
        write!(f, "{name}")
    }
}

/// A compiler diagnostic (error, warning, etc.)
#[derive(Debug, Clone)]
pub struct Diagnostic {
    /// Severity level
    pub severity: Severity,
    /// Code categorizing the diagnostic
    pub code: Code,
    /// Human-readable message
    pub message: String,
    /// Source location (if available)
    pub span: Option<DiagnosticSpan>,
}

impl Severity {
    /// Whether a diagnostic of this severity fails the compile.
    pub fn is_error(self) -> bool {
        matches!(self, Self::Fatal | Self::Error)
    }
}

impl Diagnostic {
    /// The message prefixed with `file:line:column: `, where it has a span.
    pub fn located_message(&self) -> String {
        match &self.span {
            Some(span) => format!(
                "{}:{}:{}: {}",
                span.file, span.line, span.column, self.message
            ),
            None => self.message.clone(),
        }
    }
}

/// Source location for a diagnostic
#[derive(Debug, Clone)]
pub struct DiagnosticSpan {
    /// File path or module name
    pub file: String,
    /// Line number (1-based)
    pub line: usize,
    /// Column number (1-based)
    pub column: usize,
    /// Optional end position for ranges
    pub end_line: Option<usize>,
    pub end_column: Option<usize>,
    /// The parse these coordinates index, carried from the [`Span`].
    /// [`crate::logger::Logger`] renders `file` from it, so the location stays
    /// whole however far the diagnostic travels from the walk that raised it.
    pub space: AstIdSpace,
}

impl DiagnosticSpan {
    /// Create a `DiagnosticSpan` from a Span and optional filename
    pub fn from_span(span: &Span, filename: Option<&str>) -> Self {
        DiagnosticSpan {
            file: filename.unwrap_or_default().to_string(),
            line: widen(span.line),
            column: widen(span.column),
            end_line: Some(widen(span.end_line)),
            end_column: Some(widen(span.end_column)),
            space: span.space,
        }
    }
}

impl std::fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(span) = &self.span {
            // A span whose file the reporter did not know still places the
            // error in a source; naming no file beats a leading colon.
            let file = if span.file.is_empty() {
                String::new()
            } else {
                format!("{}:", span.file)
            };
            write!(
                f,
                "{file}{}:{}: {}: {}",
                span.line, span.column, self.severity, self.message
            )
        } else {
            write!(f, "{}: {}", self.severity, self.message)
        }
    }
}

/// Error returned when source loading fails
#[derive(Debug, Clone)]
pub enum SourceError {
    /// Module/file was not found
    NotFound { path: String },
    /// I/O error reading the source
    IoError { path: String, message: String },
    /// Fetching a remote file failed
    NetworkError { url: String, message: String },
    /// A remote file hashes to something other than its pin; boxed, since its
    /// two digests would triple the size of every `Result` carrying the error
    IntegrityMismatch(Box<PinMismatch>),
    /// A remote file nothing pins, where no lock file can record it
    Unpinned { url: String, actual: Integrity },
}

impl std::fmt::Display for SourceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SourceError::NotFound { path } => write!(f, "file not found: '{path}'"),
            SourceError::IoError { path, message } => {
                write!(f, "error reading '{path}': {message}")
            }
            SourceError::NetworkError { url, message } => {
                write!(f, "network error fetching '{url}': {message}")
            }
            SourceError::IntegrityMismatch(mismatch) => {
                let PinMismatch {
                    url,
                    expected,
                    actual,
                    pinned_by,
                } = mismatch.as_ref();
                let accept = match pinned_by {
                    PinnedBy::Use => format!("write `integrity: \"{actual}\"`"),
                    PinnedBy::Lock => "run `wado update`".to_string(),
                };
                write!(
                    f,
                    "'{url}' does not match its integrity: {pinned_by} pins {expected}, \
                     and the content is {actual}; to accept the content, {accept}"
                )
            }
            SourceError::Unpinned { url, actual } => write!(
                f,
                "'{url}' is not pinned, and no `wado.lock` governs this module to record \
                 a pin: add `integrity: \"{actual}\"`"
            ),
        }
    }
}

impl std::error::Error for SourceError {}

/// Minimal trait for emitting span start/end events during optimization.
///
/// This enables optimization passes to emit profiling spans without depending
/// on the full `Logger` type. The CLI host adds timestamps to measure duration.
pub trait SpanEmitter {
    fn span_start(&self, name: &str);
    fn span_end(&self, name: &str);
    fn debug(&self, message: &str);
}

pub fn in_span<T>(profiler: &dyn SpanEmitter, name: &str, f: impl FnOnce() -> T) -> T {
    profiler.span_start(name);
    let result = f();
    profiler.span_end(name);
    result
}

/// No-op implementation for when profiling is not needed.
pub struct NullSpanEmitter;

impl SpanEmitter for NullSpanEmitter {
    fn span_start(&self, _name: &str) {}
    fn span_end(&self, _name: &str) {}
    fn debug(&self, _message: &str) {}
}

/// Abstraction for compiler I/O, letting the compiler run under a filesystem,
/// in-memory, browser, or LSP host. Standard library paths (`core:*`, `wasi:*`)
/// never reach `load_source`; the compiler serves them from embedded sources.
pub trait CompilerHost: Send + Sync {
    /// Load a file as raw bytes — the compiler's single I/O primitive, used for
    /// both `.wado` sources and `#include_bytes` assets, with the compiler
    /// interpreting them as UTF-8 where appropriate. `path` is a local path or a
    /// remote URL; stdlib paths never arrive here.
    fn load_source(&self, path: &str) -> impl Future<Output = Result<Vec<u8>, SourceError>> + Send;

    /// Whether `path` names something this host can load, without loading it.
    ///
    /// The default *does* load; a filesystem host overrides it with a stat so a
    /// presence check does not pay for the bytes.
    fn source_exists(&self, path: &str) -> impl Future<Output = bool> + Send {
        async move { self.load_source(path).await.is_ok() }
    }

    /// `path` opened to be read a range at a time, for a reader that learns how
    /// far to read only by reading, as a Kiln probe does. What is read through
    /// it is no dependency of the compile: the part one depends on is read again
    /// through [`Self::load_file`]. `integrity` is the pin the import site
    /// wrote, as [`Self::load_file`] takes it, so a host keeping pinned bytes
    /// serves them rather than fetching the file again.
    ///
    /// The default loads the file whole; a filesystem host overrides it, so a
    /// probe of a checkpoint reads the header rather than the payloads.
    fn open_source(
        &self,
        path: &str,
        _integrity: Option<Integrity>,
    ) -> impl Future<Output = Result<Arc<dyn SourceReader>, SourceError>> + Send {
        async move {
            let bytes = self.load_source(path).await?;
            Ok(Arc::new(bytes) as Arc<dyn SourceReader>)
        }
    }

    /// The first `extent` bytes of `path`, or all of it at `None`: the part of
    /// a Kiln input its output depends on. The default loads the file whole and
    /// cuts it; a filesystem host overrides it to read the prefix alone.
    fn load_source_prefix(
        &self,
        path: &str,
        extent: Option<u64>,
    ) -> impl Future<Output = Result<Vec<u8>, SourceError>> + Send {
        async move {
            let mut bytes = self.load_source(path).await?;
            if let Some(n) = extent {
                bytes.truncate(usize::try_from(n).unwrap_or(usize::MAX));
            }
            Ok(bytes)
        }
    }

    /// [`Self::load_source_prefix`] for a remote file, which must hash to
    /// `integrity`. A host with a lock file pins what the import site leaves
    /// unpinned; the default has none, so it refuses such a file.
    fn load_remote(
        &self,
        url: &str,
        extent: Option<u64>,
        integrity: Option<Integrity>,
    ) -> impl Future<Output = Result<Vec<u8>, SourceError>> + Send {
        async move { held_to_use(url, self.load_source_prefix(url, extent).await?, integrity) }
    }

    /// The first `extent` bytes of `path`, or all of it, whichever kind of path
    /// it is: a URL through [`Self::load_remote`], held to `integrity`, and
    /// anything else through [`Self::load_source_prefix`].
    fn load_file(
        &self,
        path: &str,
        extent: Option<u64>,
        integrity: Option<Integrity>,
    ) -> impl Future<Output = Result<Vec<u8>, SourceError>> + Send {
        async move {
            if is_remote(path) {
                self.load_remote(path, extent, integrity).await
            } else {
                self.load_source_prefix(path, extent).await
            }
        }
    }

    /// Emit a diagnostic (error, warning, etc.)
    ///
    /// This method is called synchronously by the compiler whenever a diagnostic
    /// needs to be reported. Implementations can print to stderr, collect into
    /// a list, send to an LSP client, etc.
    fn emit_diagnostic(&self, diagnostic: Diagnostic);

    /// A phase or pass of the compile is about to start. The compile goes on
    /// when this returns, so a host may hold it here, as one running several
    /// compiles does while memory is short.
    fn phase_starting(&self) {}

    /// Save bytes the compiler produced but cannot explain, under a name of
    /// the host's choosing carrying `file_stem`, and answer where they landed.
    /// The default keeps none: a host with no filesystem has nowhere to put
    /// them.
    fn save_internal_artifact(&self, _file_stem: &str, _bytes: &[u8]) -> Option<String> {
        None
    }

    /// Execute a Kiln generator component and return its response. The host
    /// instantiates `component_wasm` and reports each line it writes to
    /// stdout or stderr as a diagnostic. The default `Unsupported`
    /// drives consume-only mode, reusing cached outputs and warning on drift;
    /// a host with a Wasm runtime overrides it. Protocol: WEP 2026-04-12.
    fn run_generator(
        &self,
        _component_wasm: &[u8],
        _request: GeneratorRequest,
    ) -> impl Future<Output = Result<GeneratorResponse, GeneratorRunnerError>> + Send {
        async move { Err(GeneratorRunnerError::Unsupported) }
    }

    /// Ask a generator how many leading bytes of each input determine its
    /// output, one answer per file in declaration order: an extent shorter than
    /// the file, or `None` for the whole file. A generator exporting no `probe`
    /// answers empty, as the default does, which is every file whole. A host
    /// opens the files with [`Self::open_source`] only once it knows the
    /// generator probes them. Protocol: WEP 2026-04-12.
    fn probe_generator(
        &self,
        _component_wasm: &[u8],
        _request: &ProbeRequest,
    ) -> impl Future<Output = Result<Vec<Option<u64>>, GeneratorRunnerError>> + Send {
        async move { Ok(Vec::new()) }
    }

    /// Resolve the dependencies the build imports, for `use { … } from "<key>"`.
    /// Consulted once when the module loader is created; empty by default
    /// (single-file and in-memory hosts have no manifest).
    fn dependency_index(&self) -> DependencyIndex {
        DependencyIndex::default()
    }

    /// Whether the sources this host serves are the stdlib's own `core` tree,
    /// as a stdlib test's are. The entry point and its local modules then
    /// belong to `core:*`'s package, and reach its `internal` items. Consulted
    /// once, when the module loader is created; `false` by default.
    fn serves_core(&self) -> bool {
        false
    }

    /// Where the directory of the module at `path` lies: the package it is in,
    /// if any, and its path from this host's base. The answer depends on the
    /// directory alone, so the loader asks once per directory, and a module's
    /// name is made of it.
    ///
    /// Required, as is [`Self::package_index`]: a host wrapping another that
    /// left either to a default would place every module outside its package.
    fn module_dir(&self, path: &str) -> ModuleDir;

    /// The index of the package rooted at `root`, as [`PackageDir::root`]
    /// names it, built as [`Self::dependency_index`] builds the entry's. Asked
    /// for a package a module lies in that no manifest declares, once per
    /// package.
    fn package_index(&self, root: &str) -> DependencyIndex;

    /// The index the modules in no package resolve against where the entry is
    /// in one: what their inline sources give. Required for the reason
    /// [`Self::package_index`] is.
    fn unpackaged_index(&self) -> DependencyIndex;

    /// Read an environment variable at compile time, for `#[param(from_env =
    /// "...")]` resolution (see `wep-2026-04-26-compile-time-params.md`).
    ///
    /// Kept on the host because reading process env is impure and unavailable
    /// on `wasm32` targets; the CLI host forwards to `std::env::var`, while
    /// pure hosts (LSP, in-memory) return `None`. The `-D` overrides travel
    /// with `CompilerOptions`, not here, since the resolution pass enumerates
    /// them to detect unknown names.
    fn env_var(&self, _name: &str) -> Option<String> {
        None
    }

    /// The compile took the stdlib module `import_path` (`"core:json"`), which
    /// reaches no [`Self::load_source`], so a host recording what a compile
    /// depends on hears of it here. Required, so a wrapping host cannot drop
    /// it by leaving it out.
    fn stdlib_module_read(&self, import_path: &str);
}

pub(crate) use erased::{ErasedHost, LocalBoxFuture};

// A module of its own, so `DynCompilerHost`'s methods, which every host has,
// are in scope nowhere but here.
mod erased {
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::Arc;

    use super::{
        CompilerHost, DependencyIndex, Diagnostic, GeneratorRequest, GeneratorResponse,
        GeneratorRunnerError, ModuleDir, ProbeRequest, SourceError, SourceReader,
    };
    use crate::remote::Integrity;

    type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

    /// A compile's future behind a pointer. An `async fn`'s body is generated in
    /// the crate that awaits it, so an entry point hands its body out as this,
    /// which is generated where it is boxed. A compile holds `Rc`s across its
    /// awaits, so this one is not `Send`.
    pub(crate) type LocalBoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + 'a>>;

    /// [`CompilerHost`] with its futures boxed, so one trait object stands for any
    /// host.
    trait DynCompilerHost: Send + Sync {
        fn load_source<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<Vec<u8>, SourceError>>;
        fn source_exists<'a>(&'a self, path: &'a str) -> BoxFuture<'a, bool>;
        fn open_source<'a>(
            &'a self,
            path: &'a str,
            integrity: Option<Integrity>,
        ) -> BoxFuture<'a, Result<Arc<dyn SourceReader>, SourceError>>;
        fn load_source_prefix<'a>(
            &'a self,
            path: &'a str,
            extent: Option<u64>,
        ) -> BoxFuture<'a, Result<Vec<u8>, SourceError>>;
        fn load_remote<'a>(
            &'a self,
            url: &'a str,
            extent: Option<u64>,
            integrity: Option<Integrity>,
        ) -> BoxFuture<'a, Result<Vec<u8>, SourceError>>;
        fn load_file<'a>(
            &'a self,
            path: &'a str,
            extent: Option<u64>,
            integrity: Option<Integrity>,
        ) -> BoxFuture<'a, Result<Vec<u8>, SourceError>>;
        fn emit_diagnostic(&self, diagnostic: Diagnostic);
        fn phase_starting(&self);
        fn save_internal_artifact(&self, file_stem: &str, bytes: &[u8]) -> Option<String>;
        fn run_generator<'a>(
            &'a self,
            component_wasm: &'a [u8],
            request: GeneratorRequest,
        ) -> BoxFuture<'a, Result<GeneratorResponse, GeneratorRunnerError>>;
        fn probe_generator<'a>(
            &'a self,
            component_wasm: &'a [u8],
            request: &'a ProbeRequest,
        ) -> BoxFuture<'a, Result<Vec<Option<u64>>, GeneratorRunnerError>>;
        fn dependency_index(&self) -> DependencyIndex;
        fn serves_core(&self) -> bool;
        fn module_dir(&self, path: &str) -> ModuleDir;
        fn package_index(&self, root: &str) -> DependencyIndex;
        fn unpackaged_index(&self) -> DependencyIndex;
        fn env_var(&self, name: &str) -> Option<String>;
        fn stdlib_module_read(&self, import_path: &str);
    }

    impl<H: CompilerHost> DynCompilerHost for H {
        fn load_source<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<Vec<u8>, SourceError>> {
            Box::pin(CompilerHost::load_source(self, path))
        }
        fn source_exists<'a>(&'a self, path: &'a str) -> BoxFuture<'a, bool> {
            Box::pin(CompilerHost::source_exists(self, path))
        }
        fn open_source<'a>(
            &'a self,
            path: &'a str,
            integrity: Option<Integrity>,
        ) -> BoxFuture<'a, Result<Arc<dyn SourceReader>, SourceError>> {
            Box::pin(CompilerHost::open_source(self, path, integrity))
        }
        fn load_source_prefix<'a>(
            &'a self,
            path: &'a str,
            extent: Option<u64>,
        ) -> BoxFuture<'a, Result<Vec<u8>, SourceError>> {
            Box::pin(CompilerHost::load_source_prefix(self, path, extent))
        }
        fn load_remote<'a>(
            &'a self,
            url: &'a str,
            extent: Option<u64>,
            integrity: Option<Integrity>,
        ) -> BoxFuture<'a, Result<Vec<u8>, SourceError>> {
            Box::pin(CompilerHost::load_remote(self, url, extent, integrity))
        }
        fn load_file<'a>(
            &'a self,
            path: &'a str,
            extent: Option<u64>,
            integrity: Option<Integrity>,
        ) -> BoxFuture<'a, Result<Vec<u8>, SourceError>> {
            Box::pin(CompilerHost::load_file(self, path, extent, integrity))
        }
        fn emit_diagnostic(&self, diagnostic: Diagnostic) {
            CompilerHost::emit_diagnostic(self, diagnostic);
        }
        fn phase_starting(&self) {
            CompilerHost::phase_starting(self);
        }
        fn save_internal_artifact(&self, file_stem: &str, bytes: &[u8]) -> Option<String> {
            CompilerHost::save_internal_artifact(self, file_stem, bytes)
        }
        fn run_generator<'a>(
            &'a self,
            component_wasm: &'a [u8],
            request: GeneratorRequest,
        ) -> BoxFuture<'a, Result<GeneratorResponse, GeneratorRunnerError>> {
            Box::pin(CompilerHost::run_generator(self, component_wasm, request))
        }
        fn probe_generator<'a>(
            &'a self,
            component_wasm: &'a [u8],
            request: &'a ProbeRequest,
        ) -> BoxFuture<'a, Result<Vec<Option<u64>>, GeneratorRunnerError>> {
            Box::pin(CompilerHost::probe_generator(self, component_wasm, request))
        }
        fn dependency_index(&self) -> DependencyIndex {
            CompilerHost::dependency_index(self)
        }
        fn serves_core(&self) -> bool {
            CompilerHost::serves_core(self)
        }
        fn module_dir(&self, path: &str) -> ModuleDir {
            CompilerHost::module_dir(self, path)
        }
        fn package_index(&self, root: &str) -> DependencyIndex {
            CompilerHost::package_index(self, root)
        }
        fn unpackaged_index(&self) -> DependencyIndex {
            CompilerHost::unpackaged_index(self)
        }
        fn env_var(&self, name: &str) -> Option<String> {
            CompilerHost::env_var(self, name)
        }
        fn stdlib_module_read(&self, import_path: &str) {
            CompilerHost::stdlib_module_read(self, import_path);
        }
    }

    /// Any host, as one type. The compiler is generic over its host, and a crate
    /// instantiating it for a host of its own generates the whole compiler again:
    /// each public entry point takes the host as this instead, so the compiler is
    /// generated once, here, whatever host calls it.
    #[derive(Clone, Copy)]
    pub(crate) struct ErasedHost<'a>(&'a dyn DynCompilerHost);

    impl<'a> ErasedHost<'a> {
        pub(crate) fn new<H: CompilerHost>(host: &'a H) -> Self {
            Self(host)
        }
    }

    #[deny(clippy::missing_trait_methods)]
    impl CompilerHost for ErasedHost<'_> {
        async fn load_source(&self, path: &str) -> Result<Vec<u8>, SourceError> {
            self.0.load_source(path).await
        }
        async fn source_exists(&self, path: &str) -> bool {
            self.0.source_exists(path).await
        }
        async fn open_source(
            &self,
            path: &str,
            integrity: Option<Integrity>,
        ) -> Result<Arc<dyn SourceReader>, SourceError> {
            self.0.open_source(path, integrity).await
        }
        async fn load_source_prefix(
            &self,
            path: &str,
            extent: Option<u64>,
        ) -> Result<Vec<u8>, SourceError> {
            self.0.load_source_prefix(path, extent).await
        }
        async fn load_remote(
            &self,
            url: &str,
            extent: Option<u64>,
            integrity: Option<Integrity>,
        ) -> Result<Vec<u8>, SourceError> {
            self.0.load_remote(url, extent, integrity).await
        }
        async fn load_file(
            &self,
            path: &str,
            extent: Option<u64>,
            integrity: Option<Integrity>,
        ) -> Result<Vec<u8>, SourceError> {
            self.0.load_file(path, extent, integrity).await
        }
        fn emit_diagnostic(&self, diagnostic: Diagnostic) {
            self.0.emit_diagnostic(diagnostic);
        }
        fn phase_starting(&self) {
            self.0.phase_starting();
        }
        fn save_internal_artifact(&self, file_stem: &str, bytes: &[u8]) -> Option<String> {
            self.0.save_internal_artifact(file_stem, bytes)
        }
        async fn run_generator(
            &self,
            component_wasm: &[u8],
            request: GeneratorRequest,
        ) -> Result<GeneratorResponse, GeneratorRunnerError> {
            self.0.run_generator(component_wasm, request).await
        }
        async fn probe_generator(
            &self,
            component_wasm: &[u8],
            request: &ProbeRequest,
        ) -> Result<Vec<Option<u64>>, GeneratorRunnerError> {
            self.0.probe_generator(component_wasm, request).await
        }
        fn dependency_index(&self) -> DependencyIndex {
            self.0.dependency_index()
        }
        fn serves_core(&self) -> bool {
            self.0.serves_core()
        }
        fn module_dir(&self, path: &str) -> ModuleDir {
            self.0.module_dir(path)
        }
        fn package_index(&self, root: &str) -> DependencyIndex {
            self.0.package_index(root)
        }
        fn unpackaged_index(&self) -> DependencyIndex {
            self.0.unpackaged_index()
        }
        fn env_var(&self, name: &str) -> Option<String> {
            self.0.env_var(name)
        }
        fn stdlib_module_read(&self, import_path: &str) {
            self.0.stdlib_module_read(import_path);
        }
    }
}

/// Where a module's directory lies, as [`CompilerHost::module_dir`] answers it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleDir {
    /// The package the directory lies in, `None` in no package.
    pub package: Option<PackageDir>,
    /// The directory, relative to the host's base.
    pub path: String,
}

impl ModuleDir {
    /// The directory of `path` on a host that puts no module in a package:
    /// its lexical parent.
    #[must_use]
    pub fn unpackaged(path: &str) -> Self {
        Self {
            package: None,
            path: module_parent_dir(path).to_string(),
        }
    }
}

/// A directory inside a package.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageDir {
    /// The package root: the directory of the nearest `wado.toml` above, short
    /// of a `wado-workspace.toml`, in whatever form the host names directories.
    /// Two modules share a package exactly when they answer the same root.
    pub root: String,
    /// The package as its manifest's `[package]` names it,
    /// `namespace:name@version` or `name@version`; `None` where it has no
    /// `[package]`.
    pub coordinate: Option<String>,
    /// The directory, relative to the root; empty at the root itself.
    pub dir: String,
}

/// The dependencies the build imports, resolved for imports of their keys.
#[derive(Debug, Clone, Default)]
pub struct DependencyIndex {
    /// name → entry-module path (the dependency's `[package].lib`), relative
    /// to the host base. These are *source* (path) dependencies, compiled into
    /// the consuming component.
    pub resolved: hashmap::IndexMap<String, String>,
    /// name → local `.wasm` path of a *prebuilt component* dependency (a
    /// registry dependency fetched by the CLI), relative to the host base.
    /// Imported across the Component Model boundary, like a
    /// `with { type: "wasm" }` asset, rather than compiled from source.
    pub components: hashmap::IndexMap<String, String>,
    /// name → human-readable reason a *declared* dependency could not be
    /// resolved (e.g. its package declares no `[package].lib`). Surfaced at
    /// the `use` site instead of a generic "invalid module path".
    pub unresolved: hashmap::IndexMap<String, String>,
    /// The `wado.toml` these entries were read from, named where an import
    /// finds no entry. `None` when no manifest governs the entry module.
    pub manifest: Option<DependencyManifest>,
    /// Each source dependency reachable at any depth, by its entry module as
    /// `resolved` names it → the index its own `wado.toml` declares, against
    /// which its modules' imports of dependency keys resolve. Flat: an inner index's
    /// own `packages` is empty.
    pub packages: hashmap::IndexMap<String, DependencyIndex>,
    /// The files the package's own `[package].exports` offers, each
    /// NFC-normalized entry → its path relative to the host base.
    pub exports: hashmap::IndexMap<String, String>,
    /// The package's dev-dependencies this build does not import, named so
    /// an import of one says why it finds nothing.
    pub excluded_dev: hashmap::IndexSet<String>,
}

/// The `wado.toml` a [`DependencyIndex`] was read from.
#[derive(Debug, Clone)]
pub struct DependencyManifest {
    /// The manifest's path, as diagnostics name it.
    pub path: String,
    /// Why it could not be read, for a host that degrades on an invalid
    /// manifest rather than failing (the language server): the index is then
    /// empty, and each import that needed an entry reports this.
    pub error: Option<String>,
}

/// Request handed to a Kiln generator by the compiler.
///
/// Carries the `generate(primary, inputs, module, options)` arguments in a
/// wasmtime-independent form; the host lifts/lowers at its own boundary.
#[derive(Debug, Clone)]
pub struct GeneratorRequest {
    /// The schema file named by `from` in the invocation.
    pub primary: GeneratorInputFile,
    /// Supplementary schema files.
    pub inputs: Vec<GeneratorInputFile>,
    /// How the use site named the generator: the invocation's `invoked_as`.
    pub module: String,
    /// The validated, typed options for this invocation. The host builds a
    /// Component-Model value from it — shaped by the generator component's own
    /// introspected `generate` options parameter — and passes it as a typed
    /// argument, so the generator receives its `Options` directly. Empty when
    /// the generator takes no options.
    pub options: CanonicalOptions,
}

/// What a Kiln generator's `probe` is asked about: every input file, primary
/// first. The host serves each a range at a time, from
/// [`CompilerHost::open_source`], as the probe pulls it.
pub struct ProbeRequest {
    pub files: Vec<ProbeInput>,
    /// The invocation's options, as [`GeneratorRequest::options`].
    pub options: CanonicalOptions,
}

/// One file a probe reads.
pub struct ProbeInput {
    /// The file as the generator is told it, as [`GeneratorInputFile::path`].
    pub path: String,
    /// Where the host opens it: [`Self::path`] itself, except for a file a
    /// dependency exports, which the generator knows by its package reference.
    pub read_at: String,
    /// As [`GeneratorInputFile::use_type`], since how far a generator reads a
    /// file depends on what kind of file it is.
    pub use_type: Option<String>,
    /// The pin the import site wrote, as [`CompilerHost::open_source`] takes it.
    pub integrity: Option<Integrity>,
}

/// A file read a range at a time. See [`CompilerHost::open_source`].
pub trait SourceReader: Send + Sync {
    /// The file's length in bytes when it was opened.
    fn byte_len(&self) -> u64;

    /// Fill `buf` from `start`, answering how many bytes were read: fewer than
    /// `buf` holds only where the file ends first, which is its end now rather
    /// than [`Self::byte_len`]'s.
    fn read_at(&self, start: u64, buf: &mut [u8]) -> Result<usize, SourceError>;
}

/// A file already held whole.
impl SourceReader for Vec<u8> {
    fn byte_len(&self) -> u64 {
        self.len() as u64
    }

    fn read_at(&self, start: u64, buf: &mut [u8]) -> Result<usize, SourceError> {
        let start = usize::try_from(start).unwrap_or(usize::MAX).min(self.len());
        let n = buf.len().min(self.len() - start);
        buf[..n].copy_from_slice(&self[start..start + n]);
        Ok(n)
    }
}

/// One schema file passed to a Kiln generator.
#[derive(Debug, Clone)]
pub struct GeneratorInputFile {
    pub path: String,
    /// Raw bytes of the file. A checkpoint is not text, and the generator
    /// receives these as a `stream<u8>` it reads only as far as it needs.
    pub content: Vec<u8>,
    /// The `type` the use site gave the file, which says how the generator
    /// reads it.
    pub use_type: Option<String>,
}

/// Response returned by a Kiln generator.
#[derive(Debug, Clone)]
pub struct GeneratorResponse {
    /// Generated Wado source files.
    pub files: Vec<GeneratorOutputFile>,
}

/// One file produced by a Kiln generator.
#[derive(Debug, Clone)]
pub struct GeneratorOutputFile {
    /// Path relative to the invocation's output directory.
    pub path: String,
    /// UTF-8 source contents.
    pub content: String,
    /// Whether this file is the invocation's entry module.
    pub is_entry: bool,
}

/// Generator-side error, mirroring `core:kiln/types::error`.
#[derive(Debug, Clone)]
pub enum GeneratorError {
    /// The generator rejected the schema it was given.
    InvalidSchema(String),
    /// The schema used a feature the generator does not (yet) handle.
    Unsupported(String),
    /// Catch-all generator-produced error.
    Other(String),
}

impl std::fmt::Display for GeneratorError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GeneratorError::InvalidSchema(msg) => write!(f, "invalid schema: {msg}"),
            GeneratorError::Unsupported(msg) => write!(f, "unsupported: {msg}"),
            GeneratorError::Other(msg) => write!(f, "{msg}"),
        }
    }
}

impl std::error::Error for GeneratorError {}

/// Outcome of calling `CompilerHost::run_generator`.
#[derive(Debug, Clone)]
pub enum GeneratorRunnerError {
    /// The host has no Wasm runtime available — trigger consume-only mode.
    Unsupported,
    /// The generator returned a typed error.
    Generator(GeneratorError),
    /// The host failed (instantiation, import linking, fuel, timeout, …).
    Host(String),
    /// An input file the generator is handed could not be read.
    LoadInput { path: String, source: SourceError },
}

impl std::fmt::Display for GeneratorRunnerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GeneratorRunnerError::Unsupported => {
                write!(f, "generator execution is not supported by this host")
            }
            GeneratorRunnerError::Generator(e) => write!(f, "generator error: {e}"),
            GeneratorRunnerError::Host(msg) => write!(f, "generator host error: {msg}"),
            GeneratorRunnerError::LoadInput { path, source } => {
                write!(f, "failed to load input {path:?}: {source}")
            }
        }
    }
}

impl std::error::Error for GeneratorRunnerError {}

/// The Kiln WIT world, embedded so the compiler can treat its byte identity
/// as part of every cache key. The single source of truth; `wado-cli` reads
/// the same file via `wasmtime::component::bindgen!(path = "...")`.
pub const KILN_GENERATOR_WIT: &str = include_str!("../lib/core/kiln/generator.wit");

/// A compiler host that holds its sources in memory and collects the
/// diagnostics it is sent. With no sources, it compiles one module that reads
/// nothing, as `core:eval` does.
#[derive(Debug, Default)]
pub struct InMemoryCompilerHost {
    /// Source files by path (stored as raw bytes)
    sources: hashmap::IndexMap<String, Vec<u8>>,
    /// Collected diagnostics
    diagnostics: std::sync::Mutex<Vec<Diagnostic>>,
}

impl InMemoryCompilerHost {
    /// Create a new empty in-memory host
    pub fn new() -> Self {
        Self::default()
    }

    /// A host serving each `(path, source)` pair; a later pair replaces an
    /// earlier one at the same path.
    pub fn with_files(files: &[(&str, &str)]) -> Self {
        let mut host = Self::new();
        for (path, source) in files {
            host.add_source(path, *source);
        }
        host
    }

    /// Add a source file (text), served at `path` folded.
    pub fn add_source(&mut self, path: &str, source: impl Into<String>) {
        self.add_bytes(path, source.into().into_bytes());
    }

    /// Add a binary file, served at `path` folded.
    pub fn add_bytes(&mut self, path: &str, bytes: Vec<u8>) {
        let key = WadoPath::parse(path).expect("a host serves a path that folds");
        self.sources.insert(key.into_string(), bytes);
    }

    /// Get all collected diagnostics
    pub fn diagnostics(&self) -> Vec<Diagnostic> {
        self.diagnostics.lock().unwrap().clone()
    }

    /// Check if any errors were reported
    pub fn has_errors(&self) -> bool {
        self.diagnostics
            .lock()
            .unwrap()
            .iter()
            .any(|d| d.severity == Severity::Error)
    }

    /// Clear all diagnostics
    pub fn clear_diagnostics(&self) {
        self.diagnostics.lock().unwrap().clear();
    }
}

impl CompilerHost for InMemoryCompilerHost {
    async fn load_source(&self, path: &str) -> Result<Vec<u8>, SourceError> {
        WadoPath::parse(path)
            .ok()
            .and_then(|key| self.sources.get(key.as_str()))
            .cloned()
            .ok_or_else(|| SourceError::NotFound {
                path: path.to_string(),
            })
    }

    fn emit_diagnostic(&self, diagnostic: Diagnostic) {
        self.diagnostics.lock().unwrap().push(diagnostic);
    }

    /// Nothing caches what an in-memory compile depended on.
    fn stdlib_module_read(&self, _import_path: &str) {}

    /// No manifest is served from memory, so no module lies in a package.
    fn module_dir(&self, path: &str) -> ModuleDir {
        ModuleDir::unpackaged(path)
    }

    fn package_index(&self, root: &str) -> DependencyIndex {
        unreachable!("no module lies in a package, so none is asked for: {root}")
    }

    fn unpackaged_index(&self) -> DependencyIndex {
        unreachable!("the entry is in no package, so its modules share its scope")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::AstIdSpace;
    use crate::kiln::options_check::CanonicalOptions;
    use std::assert_matches;

    #[test]
    fn test_in_memory_host() {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let mut host = InMemoryCompilerHost::new();
                host.add_source("./test.wado", "fn run() {}");

                // Test load_source returns bytes
                let result = host.load_source("./test.wado").await;
                assert!(result.is_ok());
                assert_eq!(result.unwrap(), b"fn run() {}");

                // Test not found
                let result = host.load_source("./missing.wado").await;
                assert_matches!(result, Err(SourceError::NotFound { .. }));
            });
    }

    #[test]
    fn default_run_generator_is_unsupported() {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let host = InMemoryCompilerHost::new();
                let req = GeneratorRequest {
                    primary: GeneratorInputFile {
                        path: "schema.proto".to_string(),
                        content: b"syntax = \"proto3\";".to_vec(),
                        use_type: None,
                    },
                    inputs: vec![],
                    module: "ns:proto@1.0.0".to_string(),
                    options: CanonicalOptions::default(),
                };
                let result = host.run_generator(b"\0asm", req).await;
                assert_matches!(result, Err(GeneratorRunnerError::Unsupported));
            });
    }

    #[test]
    fn kiln_generator_wit_is_embedded() {
        assert!(KILN_GENERATOR_WIT.contains("package core:kiln"));
        assert!(KILN_GENERATOR_WIT.contains("world generator"));
        // Import-only: each generator synthesizes its own world with a typed
        // `generate`.
        assert!(!KILN_GENERATOR_WIT.contains("export generate"));
        assert!(!KILN_GENERATOR_WIT.contains("raw-request"));
    }

    #[test]
    fn test_diagnostic_display() {
        let diag = Diagnostic {
            severity: Severity::Error,
            code: Code::InvalidSyntax,
            message: "expected ';' but found '}'".to_string(),
            span: Some(DiagnosticSpan {
                file: "test.wado".to_string(),
                line: 10,
                column: 5,
                end_line: None,
                end_column: None,
                space: AstIdSpace::FRESH,
            }),
        };

        let display = format!("{diag}");
        assert!(display.contains("test.wado:10:5"));
        assert!(display.contains("error"));
        assert!(display.contains("expected ';'"));
    }

    #[test]
    fn unused_lint_codes_are_classified() {
        for code in [
            Code::DeadFunction,
            Code::DeadGlobal,
            Code::TestOnlyFunction,
            Code::TestOnlyGlobal,
            Code::UnusedImport,
            Code::UnusedVariable,
            Code::UnusedParameter,
        ] {
            assert!(code.is_unused_lint(), "{code} should be an unused lint");
        }
        for code in [Code::TypeMismatch, Code::InvalidSyntax, Code::Log] {
            assert!(!code.is_unused_lint(), "{code} is not an unused lint");
        }
    }
}
