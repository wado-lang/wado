//! Running one test export, on every host that runs tests: its deadline, which
//! counts the test's own time, its call, and how it ended. What the end means,
//! such as a trap passing a `#[expect_trap]` test, is the caller's to judge.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::time::Instant;
use wasmtime::component::{Component, Linker};
use wasmtime::{Engine, GuestProfiler, Store, Trap, UpdateDeadline};

#[cfg(feature = "cranelift")]
use crate::guest::create_config;
use crate::guest::fuel_spent;
#[cfg(feature = "cranelift")]
use crate::options::{ProfileMode, RuntimeKnobs};
use crate::sync::lock;
use crate::test_host::{FuelRegion, Tested};
use crate::ticker::Ticker;
use crate::worker_host::{WorkerState, WorkersCtx};

/// The period of the epoch a test's deadline counts in. Coarse, to keep thread
/// wake-ups down: a deadline overshoots by up to one period, which is fine
/// because it only ends a runaway test.
pub const EPOCH_INTERVAL: Duration = Duration::from_secs(1);

/// The engine a test runs on, at `opt_level` under `knobs`: its deadline counts
/// in epochs, which `--profile` samples on.
///
/// # Errors
///
/// Returns an error if the engine cannot be created with the given configuration.
#[cfg(feature = "cranelift")]
pub fn test_engine(
    opt_level: wasmtime::OptLevel,
    profile: &ProfileMode,
    knobs: &RuntimeKnobs,
) -> anyhow::Result<Engine> {
    let mut config = create_config(opt_level, profile, knobs);
    config.epoch_interruption(true);
    Ok(Engine::new(&config)?)
}

/// The epoch ticks `span` takes, rounded up and never zero.
fn epoch_ticks(span: Duration) -> u64 {
    let ticks = span.as_millis().div_ceil(EPOCH_INTERVAL.as_millis()).max(1);
    u64::try_from(ticks).expect("a timeout fits in u64 ticks")
}

/// A test's own time, which its deadline counts: the time since it started,
/// less the time inside `eval`. It reads tokio's clock, which a paused test
/// runtime advances.
pub struct TestClock {
    start: Instant,
    eval: Mutex<EvalTime>,
}

#[derive(Default)]
struct EvalTime {
    paused: Duration,
    /// When the `eval` the test is inside began, where it is inside one.
    entered: Option<Instant>,
}

impl TestClock {
    #[must_use]
    pub fn new(start: Instant) -> Self {
        Self {
            start,
            eval: Mutex::default(),
        }
    }

    #[must_use]
    pub fn own(&self) -> Duration {
        let eval = lock(&self.eval);
        let inside = eval
            .entered
            .map_or(Duration::ZERO, |entered| entered.elapsed());
        self.start.elapsed().saturating_sub(eval.paused + inside)
    }

    /// Stop the clock: the test entered `eval`.
    pub fn enter_eval(&self) {
        lock(&self.eval).entered = Some(Instant::now());
    }

    /// Restart the clock: the test left the `eval` it entered.
    pub fn leave_eval(&self) {
        let mut eval = lock(&self.eval);
        let entered = eval
            .entered
            .take()
            .expect("a test leaves only the eval it entered");
        eval.paused += entered.elapsed();
    }
}

/// Increments the wasmtime epoch on every registered engine. The registry
/// holds `Weak<Engine>`, so an engine is freed once the last test module on
/// it drops, and the next tick prunes its entry: a run loading many modules
/// does not accumulate engines.
pub struct EpochTicker {
    engines: Arc<Mutex<Vec<Weak<Engine>>>>,
    _ticker: Ticker,
}

impl EpochTicker {
    /// `interval` is [`EPOCH_INTERVAL`] under a plain run and the profiler's
    /// sampling period under `--profile`, the two sharing one epoch.
    #[must_use]
    pub fn start(interval: Duration) -> Self {
        let engines: Arc<Mutex<Vec<Weak<Engine>>>> = Arc::new(Mutex::new(Vec::new()));
        let ticker = Ticker::start(interval, {
            let engines = Arc::clone(&engines);
            move || {
                // Increment outside the lock: `register` takes it too, and
                // must not wait on per-engine work.
                let live: Vec<Arc<Engine>> = {
                    let mut guard = lock(&engines);
                    guard.retain(|w| w.strong_count() > 0);
                    guard.iter().filter_map(Weak::upgrade).collect()
                };
                for engine in &live {
                    engine.increment_epoch();
                }
            }
        });
        Self {
            engines,
            _ticker: ticker,
        }
    }

    pub fn register(&self, engine: &Arc<Engine>) {
        lock(&self.engines).push(Arc::downgrade(engine));
    }
}

/// The `GuestProfiler` between the stores that sample into it and the run that
/// takes it back out to write.
pub type GuestProfilerSlot = Arc<Mutex<Option<GuestProfiler>>>;

/// What each epoch tick does to a running test.
pub enum Deadline {
    /// Count toward the timeout, which fails the test once its own time passes
    /// it.
    Timeout(Duration),
    /// `--profile`: sample the test at the period given, and never end it.
    Sampled(GuestProfilerSlot, Duration),
}

/// How a test's call ended.
#[derive(Debug, Serialize, Deserialize)]
pub enum Ended {
    /// The component did not instantiate, with wasmtime's reason.
    NotInstantiated(String),
    /// The component has no such test function, with wasmtime's reason.
    NoFunction(String),
    /// The test function returned: `Err` is a failure the test reported.
    Returned(Result<(), ()>),
    /// The test's own time passed its timeout.
    TimedOut,
    /// It trapped, with the error's message.
    Trapped(String),
}

/// What running a test gave.
pub struct Ran {
    pub ended: Ended,
    /// Fuel the store spent, instantiation included, on a metering engine.
    pub fuel: Option<u64>,
    /// The regions the test measured through `core:fuel`.
    pub fuel_regions: Vec<FuelRegion>,
    /// The runs of each region the test and its workers counted through
    /// `core:coverage`; `None` where the component did not instantiate.
    pub coverage: Option<BTreeMap<u32, i64>>,
}

/// Run the test function `export` of `component` in `store`, which offers the
/// test `workers`. A store sharing its engine with an [`EpochTicker`] keeps to
/// `deadline`.
pub async fn run_test<T: Tested + WorkerState>(
    mut store: Store<T>,
    linker: &Linker<T>,
    component: &Component,
    workers: WorkersCtx,
    export: &str,
    deadline: Deadline,
    clock: Arc<TestClock>,
) -> Ran {
    let (workers, workers_ended) = workers.joined();
    store.data_mut().guest_mut().offer_workers(workers);

    let timeout = match deadline {
        // Profiling samples on every epoch tick, so it takes the deadline the
        // timeout was counted in.
        Deadline::Sampled(slot, interval) => {
            store.epoch_deadline_callback(move |store_ctx| {
                if let Some(profiler) = lock(&slot).as_mut() {
                    profiler.sample(&store_ctx, interval);
                }
                Ok(UpdateDeadline::Continue(1))
            });
            store.set_epoch_deadline(1);
            None
        }
        // Reaching the deadline grants what is left of the test's own time.
        // It counts from the current epoch, which an `eval` may have carried
        // far past the deadline.
        Deadline::Timeout(timeout) => {
            let own = Arc::clone(&clock);
            store.epoch_deadline_callback(move |_| {
                let left = timeout.saturating_sub(own.own());
                if left.is_zero() {
                    return Err(Trap::Interrupt.into());
                }
                Ok(UpdateDeadline::Continue(epoch_ticks(left)))
            });
            store.set_epoch_deadline(epoch_ticks(timeout));
            Some(timeout)
        }
    };

    let instance = match linker.instantiate_async(&mut store, component).await {
        Ok(instance) => instance,
        Err(e) => {
            return Ran {
                ended: Ended::NotInstantiated(format!("{e:#}")),
                fuel: fuel_spent(&store),
                fuel_regions: Vec::new(),
                coverage: None,
            };
        }
    };

    let ended = match instance.get_typed_func::<(), (Result<(), ()>,)>(&mut store, export) {
        // An epoch interrupts only running wasm, so a guest blocked on a host
        // future is ended by the clock instead.
        Ok(func) => match tokio::select! {
            called = func.call_async(&mut store, ()) => called,
            () = past(&clock, timeout) => Err(Trap::Interrupt.into()),
        } {
            Ok((returned,)) => Ended::Returned(returned),
            Err(e) if e.downcast_ref::<Trap>() == Some(&Trap::Interrupt) => Ended::TimedOut,
            Err(e) => Ended::Trapped(format!("{e:#}")),
        },
        Err(e) => Ended::NoFunction(format!("{e:#}")),
    };

    let fuel = fuel_spent(&store);
    let fuel_regions = std::mem::take(store.data_mut().test_state().fuel_regions());
    store.data_mut().report();
    let coverage = store.data_mut().test_state().tree_coverage();
    // The test's workers end with its store, and what they ran and held is
    // whole and released once they have.
    drop(store);
    workers_ended.wait().await;
    let coverage = std::mem::take(&mut *lock(&coverage));
    Ran {
        ended,
        fuel,
        fuel_regions,
        coverage: Some(coverage),
    }
}

/// Resolves once `clock` passes `timeout`; never without one.
async fn past(clock: &TestClock, timeout: Option<Duration>) {
    let Some(timeout) = timeout else {
        return std::future::pending().await;
    };
    loop {
        let left = timeout.saturating_sub(clock.own());
        if left.is_zero() {
            return;
        }
        tokio::time::sleep(left).await;
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::time::Instant;

    use super::TestClock;

    #[test]
    fn time_inside_eval_is_not_the_tests_own() {
        let inside = Duration::from_millis(500);
        let clock = TestClock::new(Instant::now());
        clock.enter_eval();
        std::thread::sleep(inside);
        clock.leave_eval();
        // Counted, the time inside would put the clock past it on its own.
        let own = clock.own();
        assert!(own < inside, "{own:?}");
    }
}
