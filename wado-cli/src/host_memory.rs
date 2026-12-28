//! Whether the allocator keeps the memory it freed, rather than handing it
//! back to the OS.
//!
//! mimalloc purges a freed page after a short delay, and a compile frees and
//! reallocates enough that building those pages again cost Gale's
//! `codegen_test` a sixteenth of its wall time and a quarter of its kernel time.
//! A long-running `serve` or `lsp` purges, so its resident set falls after a
//! compile.
//!
//! What stays resident is not what the process uses. After a compile of Loam's
//! generator, 190 MiB in use kept 1.7 GiB resident even with purging on: a
//! purge takes a range of a huge page only by splitting it, and one that waits
//! finds part of it in use again. So `wado test` hands freed memory back at
//! once, in small pages, where memory is what bounds its workers.
//!
//! The setting is process-wide. A page freed while memory is retained is never
//! queued for a purge: it stays resident until it is reused.

/// What the allocator does with the memory it frees.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FreedMemory {
    /// Kept resident for reuse.
    Retain,
    /// Handed back to the OS on mimalloc's own delay.
    Return,
    /// Handed back to the OS at once, and never held in a huge page.
    ReturnAtOnce,
}

pub fn set_freed_memory(policy: FreedMemory) {
    #[cfg(target_os = "linux")]
    if policy == FreedMemory::ReturnAtOnce {
        // SAFETY: `PR_SET_THP_DISABLE` reads one flag and three zeros, and
        // changes only how later page faults are served, here and in the
        // programs this process starts, which inherit it. A kernel that
        // refuses it leaves huge pages on, which costs memory alone.
        unsafe { libc::prctl(libc::PR_SET_THP_DISABLE, 1, 0, 0, 0) };
    }
    #[cfg(feature = "mimalloc")]
    mimalloc_purge::set_freed_memory(policy);
    #[cfg(not(feature = "mimalloc"))]
    let _ = policy;
}

#[cfg(feature = "mimalloc")]
mod mimalloc_purge {
    use std::ffi::c_long;
    use std::sync::OnceLock;

    use libmimalloc_sys::{mi_option_get, mi_option_set, mi_option_t};

    use super::FreedMemory;

    /// `mi_option_purge_delay` in mimalloc.h, v2 and v3 alike; the binding
    /// names no constant for it.
    const PURGE_DELAY: mi_option_t = 15;
    /// A delay below zero purges nothing.
    const NEVER: c_long = -1;
    const AT_ONCE: c_long = 0;

    /// The delay mimalloc started with, which purging restores.
    static DEFAULT_DELAY: OnceLock<c_long> = OnceLock::new();

    pub(super) fn set_freed_memory(policy: FreedMemory) {
        // SAFETY: an option is a word mimalloc reads at each purge decision.
        let default = *DEFAULT_DELAY.get_or_init(|| unsafe { mi_option_get(PURGE_DELAY) });
        let delay = match policy {
            FreedMemory::Retain => NEVER,
            FreedMemory::Return => default,
            FreedMemory::ReturnAtOnce => AT_ONCE,
        };
        // SAFETY: as above; setting one is allowed at any time.
        unsafe { mi_option_set(PURGE_DELAY, delay) };
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn purging_restores_the_starting_delay() {
            // SAFETY: as in `set_freed_memory`.
            let start = unsafe { mi_option_get(PURGE_DELAY) };
            set_freed_memory(FreedMemory::Retain);
            assert_eq!(unsafe { mi_option_get(PURGE_DELAY) }, NEVER);
            set_freed_memory(FreedMemory::ReturnAtOnce);
            assert_eq!(unsafe { mi_option_get(PURGE_DELAY) }, AT_ONCE);
            set_freed_memory(FreedMemory::Return);
            assert_eq!(unsafe { mi_option_get(PURGE_DELAY) }, start);
        }
    }
}
