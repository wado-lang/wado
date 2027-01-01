//! Gives back the arena slots a rewrite orphaned.
//!
//! A pass drops a node by leaving it where it is, and a clone pushes past it,
//! so a body's arenas run to several times its live tree within one round. What
//! a pass keys by arena position is as large as the arenas are.

use crate::nir::FuncRef;
use crate::parallel::Executor;

/// Which functions a sweep has left compact.
#[derive(Default)]
pub(super) struct Compaction {
    /// Each function's write count when its body was last compacted.
    writes: Vec<u64>,
}

impl Compaction {
    /// Compact every body written since the last sweep. No node id outlives
    /// the call.
    pub(super) fn sweep(&mut self, functions: &[FuncRef], exec: &Executor) {
        self.writes.resize(functions.len(), 0);
        let written: Vec<usize> = (functions.iter().zip(&self.writes).enumerate())
            .filter(|(_, (func, seen))| func.writes() != **seen)
            .map(|(i, _)| i)
            .collect();
        exec.for_each(&written, |&i| {
            if let Some(parts) = functions[i].borrow_mut().parts() {
                parts.body.compact();
            }
        });
        for i in written {
            self.writes[i] = functions[i].writes();
        }
    }
}
