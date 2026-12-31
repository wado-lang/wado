//! What whoever develops the compiler asks one compile to show or leave out.
//! The host passes [`DeveloperOptions`] with the compile, and they are in force
//! while it runs, on every thread it uses.

use std::cell::RefCell;
use std::future::poll_fn;
use std::sync::{Arc, Mutex};

use crate::compiler_host::LocalBoxFuture;
use crate::hashmap::{IndexMap, IndexSet};
use crate::module_source::UNNAMED_ENTRY;
use crate::parallel::lock;

/// A pass is named as [`Self::list_optimizer_passes`] lists it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeveloperOptions {
    /// The developer traces to print, by target; `*` is every one.
    pub trace: Vec<String>,
    /// Print each optimizer pass as it runs, and each decision that can be
    /// skipped like one.
    pub list_optimizer_passes: bool,
    /// The passes and decisions to skip. `<pass>@<n>` skips the `<n>`th run of
    /// the pass in the compile, counted from 1, so bisection can target one.
    pub skip_optimizer_passes: Vec<String>,
    /// The passes to print the IR before.
    pub dump_before_optimizer_passes: Vec<String>,
    /// The passes to print the IR after.
    pub dump_after_optimizer_passes: Vec<String>,
}

impl DeveloperOptions {
    /// Whether a compile has to run under them: what a cache answers for
    /// prints nothing.
    pub fn needs_compile(&self) -> bool {
        *self != Self::default()
    }

    /// Whether the code a compile generates may differ under them.
    pub fn changes_code(&self) -> bool {
        !self.skip_optimizer_passes.is_empty()
    }

    pub(crate) fn traces(&self, target: &str) -> bool {
        self.trace.iter().any(|t| t == "*" || t == target)
    }
}

/// The entries of a comma-separated list, trimmed, the empty ones dropped.
pub fn comma_list(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// One compile's options, and what they count over it.
#[derive(Default)]
pub(crate) struct Active {
    pub(crate) options: DeveloperOptions,
    /// The entry the compile is of. One run may compile several programs.
    pub(crate) entry: String,
    /// How many times each pass has run.
    runs: Mutex<IndexMap<String, u32>>,
    /// The decisions listed so far.
    listed: Mutex<IndexSet<String>>,
}

impl Active {
    fn new(options: &DeveloperOptions, entry: &str) -> Arc<Self> {
        Arc::new(Self {
            options: options.clone(),
            entry: entry.to_string(),
            ..Self::default()
        })
    }

    /// Count a run of the pass `name`, and answer which one it is.
    pub(crate) fn count_run(&self, name: &str) -> u32 {
        let mut runs = lock(&self.runs);
        let n = runs.entry(name.to_string()).or_insert(0);
        *n += 1;
        *n
    }

    /// Whether the decision `name` is listed for the first time.
    pub(crate) fn lists_first(&self, name: &str) -> bool {
        lock(&self.listed).insert(name.to_string())
    }
}

thread_local! {
    static ACTIVE: RefCell<Arc<Active>> = RefCell::default();
}

/// Ask the options in force on this thread.
pub(crate) fn with_active<R>(ask: impl FnOnce(&Active) -> R) -> R {
    ACTIVE.with_borrow(|active| ask(active))
}

/// While it lives, one compile's options are in force on this thread. A compile
/// nested inside another counts its own passes, and the outer one's options
/// come back when it ends.
pub(crate) struct Scope {
    outer: Arc<Active>,
}

impl Scope {
    pub(crate) fn enter(options: &DeveloperOptions, entry: &str) -> Self {
        Self::resume(&Active::new(options, entry))
    }

    /// The scope `current` returned on another thread, its counts shared.
    /// It runs once per visited function, so it allocates nothing.
    pub(crate) fn resume(active: &Arc<Active>) -> Self {
        let outer = ACTIVE.replace(Arc::clone(active));
        Self { outer }
    }

    /// What is in force on this thread, for another thread to resume.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn current() -> Arc<Active> {
        ACTIVE.with_borrow(Arc::clone)
    }
}

impl Drop for Scope {
    fn drop(&mut self) {
        ACTIVE.with_borrow_mut(|active| std::mem::swap(active, &mut self.outer));
    }
}

/// `compile`, of `entry`, with `options` in force whenever it runs, and not
/// while it waits, when its thread may run another compile.
pub(crate) fn scoped<'a, T: 'a>(
    options: &DeveloperOptions,
    entry: Option<&str>,
    mut compile: LocalBoxFuture<'a, T>,
) -> LocalBoxFuture<'a, T> {
    let active = Active::new(options, entry.unwrap_or(UNNAMED_ENTRY));
    Box::pin(poll_fn(move |cx| {
        let _scope = Scope::resume(&active);
        compile.as_mut().poll(cx)
    }))
}

#[cfg(test)]
mod tests {
    use std::future::pending;
    use std::task::{Context, Waker};

    use super::*;

    fn tracing(targets: &str) -> DeveloperOptions {
        DeveloperOptions {
            trace: comma_list(targets),
            ..DeveloperOptions::default()
        }
    }

    #[test]
    fn a_trace_is_printed_for_the_targets_named() {
        assert!(!tracing("").traces("inline"));
        assert!(tracing("*").traces("inline"));
        let two = tracing(" sroa ,, inline ");
        assert!(two.traces("sroa") && two.traces("inline"));
        assert!(!two.traces("dce"));
    }

    #[test]
    fn a_waiting_compile_leaves_its_thread_to_another() {
        let mut compile = scoped(
            &tracing("inline"),
            None,
            Box::pin(async {
                assert!(with_active(|a| a.options.traces("inline")));
                pending::<()>().await;
            }),
        );
        let mut cx = Context::from_waker(Waker::noop());
        assert!(compile.as_mut().poll(&mut cx).is_pending());
        assert!(!with_active(|a| a.options.traces("inline")));
    }
}
