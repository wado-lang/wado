//! Developer tracing. [`DeveloperOptions::trace`] selects a compile's targets;
//! the host selects where they land, by installing a [`TraceSink`].
//!
//! [`DeveloperOptions::trace`]: crate::developer::DeveloperOptions::trace

use std::fmt::Arguments;
use std::sync::OnceLock;

use crate::developer::with_active;

/// Whether the compile running on this thread prints traces tagged `target`.
pub fn enabled(target: &str) -> bool {
    with_active(|active| active.options.traces(target))
}

/// Where a developer trace lands. A host installs one with [`set_sink`].
pub trait TraceSink: Send + Sync {
    /// Write one trace line. The newline is the sink's to add.
    fn trace(&self, line: &str);
}

static SINK: OnceLock<&'static dyn TraceSink> = OnceLock::new();

/// Install the process-wide trace sink. The first host to call wins, so a
/// process running many compiles keeps one destination.
pub fn set_sink(sink: &'static dyn TraceSink) {
    let _ = SINK.set(sink);
}

/// Write one line to the installed sink, dropping it when no host installed
/// one. The caller has already decided the line is wanted.
pub fn write(line: &str) {
    if let Some(sink) = SINK.get() {
        sink.trace(line);
    }
}

/// Write one trace line for `target`, which [`compiler_trace!`] found enabled.
/// It names the entry compiled, since the compiles of one run share the sink.
#[doc(hidden)]
pub fn emit(target: &str, args: Arguments<'_>) {
    debug_assert!(enabled(target), "trace target `{target}` is off");
    let line = with_active(|active| format!("[{target}] {}: {args}", active.entry));
    write(&line);
}

/// Emit a developer trace if the compile prints the given target.
///
/// The target is asked before the arguments are evaluated: `format_args!`
/// evaluates them where it is written, and an argument that renders a type
/// would otherwise run on every compile.
///
/// ```ignore
/// compiler_trace!("sroa_variant_return", "rewrite return at {span:?}");
/// ```
#[macro_export]
macro_rules! compiler_trace {
    ($target:expr, $($arg:tt)*) => {{
        let target = $target;
        if $crate::trace::enabled(target) {
            $crate::trace::emit(target, format_args!($($arg)*));
        }
    }};
}
