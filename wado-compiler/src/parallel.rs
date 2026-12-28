//! The threads the optimizer visits functions on. The host picks how many
//! (`CompilerOptions::parallelism`); the compiler never does. One thread, or a
//! `wasm32` build, runs the same visits in order, and either way a result list
//! comes back in item order, so the output never depends on the thread count
//! (WEP: Parallel Optimizer).

#[cfg(not(target_arch = "wasm32"))]
use std::cell::RefCell;
#[cfg(not(target_arch = "wasm32"))]
use std::collections::BTreeMap;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Arc;
use std::sync::{Mutex, MutexGuard, PoisonError};

#[cfg(not(target_arch = "wasm32"))]
use rayon::prelude::*;

#[cfg(not(target_arch = "wasm32"))]
use crate::optimize::pass_dump::SkipScope;

/// What enters, on the thread that calls it, the skip list of this thread.
/// Called before `install`, which runs its closure on a pool thread. A visit
/// enters it once per run of items a thread takes, not once per item: the list
/// is shared, so entering it writes a count every thread writes.
#[cfg(not(target_arch = "wasm32"))]
fn carried_skips() -> impl Fn() -> SkipScope + Sync + Send {
    let skips = SkipScope::current();
    move || SkipScope::resume(&skips)
}

/// The stack of every thread that compiles, the optimizer's included: the
/// compiler recurses as deep as the source nests.
pub const STACK_SIZE: usize = 64 * 1024 * 1024;

/// One pool per thread count, built on first use and kept for the process, so
/// a compile does not pay for starting its threads.
#[cfg(not(target_arch = "wasm32"))]
static POOLS: Mutex<BTreeMap<usize, Arc<rayon::ThreadPool>>> = Mutex::new(BTreeMap::new());

#[cfg(not(target_arch = "wasm32"))]
thread_local! {
    /// The pool [`join_own_pool`] made this thread one of the threads of.
    static OWN_POOL: RefCell<Option<Arc<rayon::ThreadPool>>> = const { RefCell::new(None) };
}

#[cfg(not(target_arch = "wasm32"))]
fn start_pool(
    threads: usize,
    configure: fn(rayon::ThreadPoolBuilder) -> rayon::ThreadPoolBuilder,
) -> Arc<rayon::ThreadPool> {
    let pool = configure(rayon::ThreadPoolBuilder::new())
        .num_threads(threads)
        .stack_size(STACK_SIZE)
        .thread_name(|i| format!("wado-opt-{i}"))
        .build()
        .expect("the optimizer's thread pool starts");
    Arc::new(pool)
}

/// Make this thread one of `threads` in a pool of its own, which its compiles
/// on that many threads then fan out on. Such a thread starts on the items
/// itself, and waits on no other thread's compile.
///
/// For a thread that does nothing but compile, kept for many compiles. The
/// thread never leaves the pool, so any other `rayon` work on it, such as
/// Cranelift's, is held to the pool's threads too, and `rayon` never frees the
/// pool's registry.
///
/// # Panics
///
/// If this thread is in a pool already.
#[cfg(not(target_arch = "wasm32"))]
pub fn join_own_pool(threads: usize) {
    OWN_POOL.set(Some(start_pool(
        threads,
        rayon::ThreadPoolBuilder::use_current_thread,
    )));
}

/// The pool a compile on this thread fans out on.
#[cfg(not(target_arch = "wasm32"))]
fn pool_of(threads: usize) -> Arc<rayon::ThreadPool> {
    let own = OWN_POOL
        .with_borrow(Clone::clone)
        .filter(|pool| pool.current_num_threads() == threads);
    own.unwrap_or_else(|| {
        let mut pools = lock(&POOLS);
        let pool = pools
            .entry(threads)
            .or_insert_with(|| start_pool(threads, |builder| builder));
        Arc::clone(pool)
    })
}

/// Lock a memo the visits share. A visit that panics fails the whole compile,
/// so nothing reads what a poisoned lock holds.
pub fn lock<T>(cell: &Mutex<T>) -> MutexGuard<'_, T> {
    cell.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Runs a visit per item on a pool of `threads`, or in order without one.
pub struct Executor {
    #[cfg(not(target_arch = "wasm32"))]
    pool: Option<Arc<rayon::ThreadPool>>,
}

impl Executor {
    /// An executor running on `threads` threads; one or fewer runs in order.
    #[must_use]
    pub fn new(threads: usize) -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        {
            Self {
                pool: (threads > 1).then(|| pool_of(threads)),
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = threads;
            Self {}
        }
    }

    /// The pool to visit `len` items on: none for one item, which the calling
    /// thread visits without a round trip through the pool.
    #[cfg(not(target_arch = "wasm32"))]
    fn pool_for(&self, len: usize) -> Option<&rayon::ThreadPool> {
        self.pool.as_deref().filter(|_| len > 1)
    }

    /// `f` of each item, in item order.
    pub fn map<T: Sync, R: Send>(&self, items: &[T], f: impl Fn(&T) -> R + Sync + Send) -> Vec<R> {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(pool) = self.pool_for(items.len()) {
            let enter = carried_skips();
            return pool.install(|| {
                items
                    .par_iter()
                    .map_init(enter, |_scope, item| f(item))
                    .collect()
            });
        }
        items.iter().map(f).collect()
    }

    /// [`Self::map`], each thread handing `f` one scratch state made by
    /// `init` and reused across the items it visits. What `f` returns must not
    /// depend on what an earlier item left in the state.
    pub fn map_init<T: Sync, S, R: Send>(
        &self,
        items: &[T],
        init: impl Fn() -> S + Sync + Send,
        f: impl Fn(&mut S, &T) -> R + Sync + Send,
    ) -> Vec<R> {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(pool) = self.pool_for(items.len()) {
            let enter = carried_skips();
            let entered = || {
                let scope = enter();
                (init(), scope)
            };
            return pool.install(|| {
                items
                    .par_iter()
                    .map_init(entered, |(state, _scope), item| f(state, item))
                    .collect()
            });
        }
        let mut state = init();
        items.iter().map(|item| f(&mut state, item)).collect()
    }

    /// `f` of each index below `len`, in index order.
    pub fn map_indices<R: Send>(&self, len: usize, f: impl Fn(usize) -> R + Sync + Send) -> Vec<R> {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(pool) = self.pool_for(len) {
            let enter = carried_skips();
            return pool.install(|| {
                (0..len)
                    .into_par_iter()
                    .map_init(enter, |_scope, i| f(i))
                    .collect()
            });
        }
        (0..len).map(f).collect()
    }

    /// [`Self::map`] keeping the `Some`s, in item order.
    pub fn filter_map<T: Sync, R: Send>(
        &self,
        items: &[T],
        f: impl Fn(&T) -> Option<R> + Sync + Send,
    ) -> Vec<R> {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(pool) = self.pool_for(items.len()) {
            let enter = carried_skips();
            return pool.install(|| {
                items
                    .par_iter()
                    .map_init(enter, |_scope, item| f(item))
                    .flatten_iter()
                    .collect()
            });
        }
        items.iter().filter_map(f).collect()
    }

    /// [`Self::map_indices`] keeping the `Some`s, in index order.
    pub fn filter_map_indices<R: Send>(
        &self,
        len: usize,
        f: impl Fn(usize) -> Option<R> + Sync + Send,
    ) -> Vec<R> {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(pool) = self.pool_for(len) {
            let enter = carried_skips();
            return pool.install(|| {
                (0..len)
                    .into_par_iter()
                    .map_init(enter, |_scope, i| f(i))
                    .flatten_iter()
                    .collect()
            });
        }
        (0..len).filter_map(f).collect()
    }

    /// `f` on each item, for what it does to the state the items reach.
    pub fn for_each<T: Sync>(&self, items: &[T], f: impl Fn(&T) + Sync + Send) {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(pool) = self.pool_for(items.len()) {
            let enter = carried_skips();
            pool.install(|| {
                items
                    .par_iter()
                    .for_each_init(enter, |_scope, item| f(item));
            });
            return;
        }
        items.iter().for_each(f);
    }

    /// `f` on each item in place, for a visit that rewrites only its own item.
    pub fn for_each_mut<T: Send>(&self, items: &mut [T], f: impl Fn(&mut T) + Sync + Send) {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(pool) = self.pool_for(items.len()) {
            let enter = carried_skips();
            pool.install(|| {
                items
                    .par_iter_mut()
                    .for_each_init(enter, |_scope, item| f(item));
            });
            return;
        }
        items.iter_mut().for_each(f);
    }

    /// [`Self::for_each`] over the indices below `len`.
    pub fn for_each_index(&self, len: usize, f: impl Fn(usize) + Sync + Send) {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(pool) = self.pool_for(len) {
            let enter = carried_skips();
            pool.install(|| {
                (0..len)
                    .into_par_iter()
                    .for_each_init(enter, |_scope, i| f(i));
            });
            return;
        }
        (0..len).for_each(f);
    }

    /// Drop `items` on the pool. A table the visits built, such as copies of
    /// whole functions, takes as long to free as to build, and the calling
    /// thread would free it alone.
    pub fn drop_all<T: Send>(&self, items: impl IntoIterator<Item = T>) {
        let items: Vec<T> = items.into_iter().collect();
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(pool) = self.pool_for(items.len()) {
            pool.install(|| items.into_par_iter().for_each(drop));
            return;
        }
        drop(items);
    }

    /// The indices below `len` where `f` holds, in index order.
    pub fn indices_where(&self, len: usize, f: impl Fn(usize) -> bool + Sync + Send) -> Vec<usize> {
        self.filter_map_indices(len, |i| f(i).then_some(i))
    }
}

impl Default for Executor {
    fn default() -> Self {
        Self::new(1)
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use crate::optimize::pass_dump::decides;

    /// The pool a compile on a thread of its own fans out on, and whether that
    /// thread is one of the pool's.
    fn on_new_thread(prepare: fn()) -> (Arc<rayon::ThreadPool>, bool) {
        std::thread::spawn(move || {
            prepare();
            let pool = Executor::new(3).pool.expect("three threads take a pool");
            (pool, rayon::current_thread_index().is_some())
        })
        .join()
        .expect("the thread ends")
    }

    #[test]
    fn compiles_share_a_pool_and_leave_their_threads_out_of_it() {
        let (first, first_joined) = on_new_thread(|| {});
        let (second, second_joined) = on_new_thread(|| {});
        assert!(Arc::ptr_eq(&first, &second));
        assert!(!first_joined && !second_joined);
        let (own, own_joined) = on_new_thread(|| join_own_pool(3));
        assert!(!Arc::ptr_eq(&first, &own));
        assert!(own_joined);
    }

    #[test]
    fn every_visit_skips_what_its_caller_skips() {
        let _scope = SkipScope::enter(&["x".to_string()]);
        let executor = Executor::new(4);
        let mut items: Vec<u32> = (0..64).collect();
        let skips = |_: &u32| !decides("x");
        let indexed = |_: usize| !decides("x");
        assert!(executor.map(&items, skips).into_iter().all(|s| s));
        assert!(
            executor
                .map_init(&items, || (), |(), i| skips(i))
                .into_iter()
                .all(|s| s)
        );
        assert!(executor.map_indices(64, indexed).into_iter().all(|s| s));
        assert_eq!(
            executor
                .filter_map(&items, |i| skips(i).then_some(()))
                .len(),
            64
        );
        assert_eq!(executor.indices_where(64, indexed).len(), 64);
        let unskipped = std::sync::atomic::AtomicUsize::new(0);
        let count = |skipped: bool| {
            if !skipped {
                unskipped.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
        };
        executor.for_each(&items, |i| count(skips(i)));
        executor.for_each_index(64, |i| count(indexed(i)));
        executor.for_each_mut(&mut items, |i| count(skips(i)));
        assert_eq!(unskipped.into_inner(), 0);
    }
}
