//! Keeps the compiles a `wado test` run has under way within the memory the
//! process may hold.
//!
//! How much a file takes to compile shows only as it compiles, from a hundred
//! MiB to five GiB, so a worker count alone lets the large ones meet. Here a
//! compile stops at the start of a phase while memory is short, and holds what
//! it has. The oldest one never stops, so it ends, and what it frees lets the
//! next go on. It must not wait for a younger one: a compile takes its
//! [`Place`] once its generators, which files share, have run.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use wado_host::sync::lock;

use crate::rss::has_room;

/// What a large test file, such as a family of Loam's operators, takes to
/// compile. This much stays free for the oldest compile to grow into.
pub(crate) const MEMORY_OF_LARGE_FILE: u64 = 4 << 30;

/// How often a stopped compile looks again.
const RECHECK: Duration = Duration::from_millis(100);

pub(crate) struct MemoryGate {
    /// Whether memory is short now.
    is_short: Box<dyn Fn() -> bool + Send + Sync>,
    places: Mutex<Places>,
}

#[derive(Default)]
struct Places {
    taken: BTreeSet<u64>,
    next: u64,
}

impl MemoryGate {
    /// A gate for a process that may hold `limit` bytes, or any number.
    pub(crate) fn new(limit: Option<u64>) -> Self {
        Self::shut_while(move || limit.is_some_and(|limit| !has_room(MEMORY_OF_LARGE_FILE, limit)))
    }

    fn shut_while(is_short: impl Fn() -> bool + Send + Sync + 'static) -> Self {
        Self {
            is_short: Box::new(is_short),
            places: Mutex::default(),
        }
    }

    /// Wait until there is room for one more compile, or none is under way.
    pub(crate) async fn opened(&self) {
        while (self.is_short)() && !lock(&self.places).taken.is_empty() {
            tokio::time::sleep(RECHECK).await;
        }
    }

    pub(crate) fn enter(self: &Arc<Self>) -> Place {
        let mut places = lock(&self.places);
        let number = places.next;
        places.next += 1;
        places.taken.insert(number);
        Place {
            gate: Arc::clone(self),
            number,
        }
    }
}

/// A compile's place among those under way, given up on drop.
pub(crate) struct Place {
    gate: Arc<MemoryGate>,
    number: u64,
}

impl Place {
    /// Block this thread while memory is short and an older compile runs.
    pub(crate) fn wait_for_room(&self) {
        while (self.gate.is_short)() && !self.is_oldest() {
            thread::sleep(RECHECK);
        }
    }

    fn is_oldest(&self) -> bool {
        lock(&self.gate.places).taken.first() == Some(&self.number)
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        lock(&self.gate.places).taken.remove(&self.number);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::sync::mpsc;

    use wado_host::sync::current_thread_runtime;

    fn full() -> Arc<MemoryGate> {
        Arc::new(MemoryGate::shut_while(|| true))
    }

    #[test]
    fn a_younger_compile_waits_until_the_oldest_ends() {
        let gate = full();
        let oldest = gate.enter();
        let younger = gate.enter();
        oldest.wait_for_room();

        let (passed, waiting) = mpsc::channel();
        let thread = thread::spawn(move || {
            younger.wait_for_room();
            passed.send(()).expect("the test is still receiving");
        });
        assert!(waiting.recv_timeout(RECHECK * 3).is_err());
        drop(oldest);
        waiting.recv().expect("the younger goes on");
        thread.join().expect("the younger did not panic");
    }

    #[test]
    fn a_file_starts_where_nothing_is_under_way() {
        current_thread_runtime().block_on(full().opened());
    }

    #[test]
    fn nothing_waits_without_a_limit() {
        let gate = Arc::new(MemoryGate::new(None));
        let _oldest = gate.enter();
        gate.enter().wait_for_room();
    }
}
