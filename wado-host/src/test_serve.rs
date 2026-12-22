//! A runner's end of [`crate::test_protocol`]: started with its `--test-protocol`
//! flag, it loads each component `wado test` sends, runs each test it is asked
//! to on the runner's own host, and sends each `core:eval` back to `wado`.
//!
//! The tests run one at a time, so a device is never shared between two.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io;
use std::slice;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Result;
use lexopt::Arg::{Long, Short};
use lexopt::Parser;
use tokio::io::{Stdin, Stdout, stdin, stdout};
use tokio::sync::{Mutex as AsyncMutex, Notify, mpsc};
use tokio::task::JoinHandle;
use tokio::time;
use wasmtime::Engine;
use wasmtime::component::{Component, Linker};

use crate::eval_program::{self, Outcome, eval_host};
use crate::guest::{GuestState, host_linker, new_store};
use crate::options::{
    CliExit, LogLevel, OptLevel, ProfileMode, RuntimeKnobOpt, RuntimeKnobs, match_opt, next_arg,
    parse_log_level_arg, parse_opt_level_arg, unexpected_arg,
};
use crate::sync::{joined, lock};
use crate::test_host::{self, TestState, Tested};
use crate::test_protocol::{
    EVAL_WITHIN, FromRunner, HELLO_WITHIN, Interface, Pending, RanTest, SILENCE, ToRunner, VERSION,
    broken, heartbeat, receive_within, send,
};
use crate::test_run::{Deadline, EPOCH_INTERVAL, EpochTicker, TestClock, run_test, test_engine};
use crate::worker_host::{WorkerState, WorkersCtx};

/// How the runner's engine is built, as `wado test` spelled it after the
/// protocol's flag.
#[derive(Debug, PartialEq, Eq)]
pub struct ServeOptions {
    opt_level: OptLevel,
    /// What the runner's host says of itself on stderr.
    pub log_level: LogLevel,
    knobs: RuntimeKnobs,
}

const USAGE: &str = "the arguments `wado test` passes after --test-protocol: -O<level>, \
                     --log-level and the runtime knobs";

impl ServeOptions {
    /// Read the options `wado test` passed after the protocol's flag.
    ///
    /// # Errors
    ///
    /// Returns what `wado test` never passes.
    pub fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Self, CliExit> {
        let mut parser = Parser::from_args(args);
        let mut options = Self {
            opt_level: OptLevel::default(),
            log_level: LogLevel::Warn,
            knobs: RuntimeKnobs::default(),
        };
        while let Some(arg) = next_arg(&mut parser)? {
            if arg == Short('O') {
                options.opt_level = parse_opt_level_arg(&mut parser)?;
            } else if arg == Long(LOG_LEVEL) {
                options.log_level = parse_log_level_arg(&mut parser)?;
            } else if let Some(opt) = match_opt(&arg, RuntimeKnobOpt::ALL, |o| o.spec()) {
                options.knobs.apply(opt, &mut parser)?;
            } else {
                return Err(unexpected_arg(arg, USAGE));
            }
        }
        Ok(options)
    }

    /// The arguments that give `wado test`'s choices to a runner.
    #[must_use]
    pub fn args(opt_level: OptLevel, log_level: LogLevel, knobs: &RuntimeKnobs) -> Vec<OsString> {
        let mut args = vec![
            OsString::from(opt_level.flag()),
            format!("--{LOG_LEVEL}").into(),
            log_level.flag_value().into(),
        ];
        args.extend(knobs.args());
        args
    }
}

const LOG_LEVEL: &str = "log-level";

/// What a runner's store holds for a test beyond what its host serves.
pub struct TestParts {
    pub test: TestState,
    /// The store's handle on `core:eval`, which `wado` answers.
    pub eval: RemoteEval,
}

impl TestParts {
    /// The parts of a worker this store's test starts.
    #[must_use]
    pub fn for_worker(&self) -> Self {
        Self {
            test: self.test.for_worker(),
            eval: self.eval.for_worker(),
        }
    }
}

/// A runner's store data for a test: what its host serves, and its
/// [`TestParts`]. Its [`WorkerState`] hands a worker
/// [`TestParts::for_worker`], and its `report` calls [`TestState::report`].
pub trait TestGuest: WorkerState {
    fn test_parts(&mut self) -> &mut TestParts;
}

impl<T: TestGuest> Tested for T {
    fn test_state(&mut self) -> &mut TestState {
        &mut self.test_parts().test
    }
}

/// The runner's side of the pipe: what it writes to `wado`, and each `eval`
/// waiting on its answer.
struct Wire {
    out: AsyncMutex<Stdout>,
    evals: Pending<Outcome>,
    phase: Mutex<Phase>,
    /// Wakes the main thread waiting for a job once `wado` is gone.
    left: Notify,
}

impl Wire {
    /// Send `message` to `wado`. A `wado` that is gone ends the runner with it.
    async fn send(&self, message: &FromRunner) {
        if let Err(e) = send(&mut *self.out.lock().await, message).await {
            self.gone(CliExit::error(format!("writing to wado test: {e}")));
        }
    }

    /// `wado` is gone, and the runner ends with `exit`: at once where its main
    /// thread is busy, else once that thread next takes a job.
    fn gone(&self, exit: CliExit) {
        if let Some(exit) = lock(&self.phase).gone(exit) {
            end(exit);
        }
        self.left.notify_one();
    }

    /// Move the main thread to `next`, or the exit `wado`'s going left.
    fn enter(&self, next: Phase) -> Result<(), CliExit> {
        lock(&self.phase).enter(next)
    }
}

/// What the runner's main thread is doing, which decides how the runner ends
/// once `wado` is gone.
enum Phase {
    /// Setting up, or doing a job. A native call may hold the thread, so only
    /// exiting ends the runner.
    Working,
    /// Waiting for a job, so the runner can return through its own teardown,
    /// which `wado-run-webgpu`'s poller needs.
    Waiting,
    /// `wado` is gone, and the runner ends with this.
    Gone(CliExit),
}

impl Phase {
    /// `wado` is gone, for `exit`: the exit to end with now, where the main
    /// thread may never look.
    fn gone(&mut self, exit: CliExit) -> Option<CliExit> {
        match self {
            Self::Working => Some(exit),
            Self::Waiting => {
                *self = Self::Gone(exit);
                None
            }
            Self::Gone(_) => None,
        }
    }

    /// Move to `next`, or the exit `wado`'s going left, staying gone.
    fn enter(&mut self, next: Self) -> Result<(), CliExit> {
        if let Self::Gone(exit) = self {
            return Err(exit.clone());
        }
        *self = next;
        Ok(())
    }
}

/// A test store's handle on `core:eval`, which `wado` answers.
pub struct RemoteEval {
    wire: Arc<Wire>,
    module: u32,
    /// The test's clock, which its time inside `eval` stops; `None` for a
    /// worker, whose time no deadline counts.
    clock: Option<Arc<TestClock>>,
}

impl RemoteEval {
    /// The handle of a worker this store's test starts.
    #[must_use]
    pub fn for_worker(&self) -> Self {
        Self {
            wire: Arc::clone(&self.wire),
            module: self.module,
            clock: None,
        }
    }
}

impl eval_host::Host for RemoteEval {
    async fn run(&mut self, source: String, fuel: u64) -> Outcome {
        if let Some(clock) = &self.clock {
            clock.enter_eval();
        }
        let (eval, answered) = self.wire.evals.wait();
        self.wire
            .send(&FromRunner::Eval {
                eval,
                module: self.module,
                by_test: self.clock.is_some(),
                source,
                fuel,
            })
            .await;
        // A test is waiting, so the runner is busy and `gone` ends it.
        let Ok(answered) = time::timeout(EVAL_WITHIN, answered).await else {
            self.wire.gone(CliExit::error(format!(
                "wado test did not answer core:eval within {}s",
                EVAL_WITHIN.as_secs()
            )));
            unreachable!("the runner is busy with the test");
        };
        let outcome = answered.unwrap_or_else(|reason| panic!("core:eval: {reason}"));
        if let Some(clock) = &self.clock {
            clock.leave_eval();
        }
        outcome
    }
}

/// A component loaded for its tests.
struct Module<T: 'static> {
    path: String,
    grants: Vec<(String, String)>,
    component: Component,
    linker: Linker<T>,
    workers: WorkersCtx,
}

/// A runner that has answered `wado test`'s `Hello`, and from then on beats
/// and reads what `wado` sends, while it sets up its host.
pub struct Session {
    options: ServeOptions,
    wire: Arc<Wire>,
    /// Each job `wado` sent, which the reader queues.
    queued: mpsc::UnboundedReceiver<ToRunner>,
    reader: JoinHandle<()>,
}

impl Session {
    /// Answer `wado test`'s `Hello` on stdin and stdout, before the runner
    /// sets up anything: a fetch or a device's start counts against no
    /// deadline of `wado`'s but its setup's.
    ///
    /// # Errors
    ///
    /// Returns an error if `wado` is another version or did not open with
    /// `Hello`.
    pub async fn greet(options: ServeOptions) -> Result<Self, CliExit> {
        let mut input = stdin();
        let wire = Arc::new(Wire {
            out: AsyncMutex::new(stdout()),
            evals: Pending::default(),
            phase: Mutex::new(Phase::Working),
            left: Notify::new(),
        });
        let Some(ToRunner::Hello { version }) = receive_within(&mut input, HELLO_WITHIN)
            .await
            .map_err(protocol_error)?
        else {
            return Err(CliExit::error("wado test did not open with Hello"));
        };
        wire.send(&FromRunner::Hello {
            version: VERSION.to_string(),
        })
        .await;
        if version != VERSION {
            return Err(CliExit::error(format!(
                "wado {version} cannot hand tests to this runner of Wado {VERSION}"
            )));
        }
        tokio::spawn({
            let wire = Arc::clone(&wire);
            async move {
                let mut every = heartbeat();
                loop {
                    every.tick().await;
                    wire.send(&FromRunner::Alive).await;
                }
            }
        });
        // A test waits on its `eval` while the reader goes on, so the reader
        // is a task of its own and the tests take their jobs from it.
        let (jobs, queued) = mpsc::unbounded_channel();
        let reader = tokio::spawn({
            let wire = Arc::clone(&wire);
            async move {
                let _closing = wire.evals.closing("wado test is gone");
                wire.gone(match forward(&mut input, &wire.evals, &jobs).await {
                    Ok(()) => CliExit::success(),
                    Err(e) => CliExit::error(format!("reading from wado test: {e}")),
                });
            }
        });
        Ok(Self {
            options,
            wire,
            queued,
            reader,
        })
    }

    /// What the runner's host says of itself on stderr.
    #[must_use]
    pub fn log_level(&self) -> LogLevel {
        self.options.log_level
    }
}

/// Serve `wado test` on stdin and stdout until it is gone, which ends the
/// runner. `make` builds a test's store data over its guest state and its
/// [`TestParts`], and `link` adds what the runner serves beyond every guest's
/// imports.
///
/// # Errors
///
/// Returns why `wado` is gone, which is a success where it closed stdin, or
/// an error if the engine cannot be built.
pub async fn serve<T: TestGuest>(
    session: Session,
    make: impl Fn(GuestState, TestParts) -> T,
    link: impl Fn(&Engine, &Component, &mut Linker<T>) -> Result<()>,
) -> Result<(), CliExit> {
    let Session {
        options,
        wire,
        mut queued,
        reader,
    } = session;
    let engine = Arc::new(
        test_engine(
            options.opt_level.to_wasmtime(),
            &ProfileMode::None,
            &options.knobs,
        )
        .map_err(|e| CliExit::error(format!("{e:#}")))?,
    );
    let ticker = EpochTicker::start(EPOCH_INTERVAL);
    ticker.register(&engine);
    wire.send(&FromRunner::Ready).await;

    let mut modules: BTreeMap<u32, Module<T>> = BTreeMap::new();
    loop {
        wire.enter(Phase::Waiting)?;
        let job = tokio::select! {
            job = queued.recv() => job,
            () = wire.left.notified() => None,
        };
        wire.enter(Phase::Working)?;
        let Some(job) = job else {
            // The queue closed with `wado` still there: the reader panicked.
            joined(reader.await);
            unreachable!("the reader ends only once wado is gone");
        };
        match job {
            ToRunner::Load {
                module,
                path,
                wasm,
                grants,
            } => {
                let loaded = load(&engine, &wasm, &link, options.knobs.max_memory);
                let interface = loaded.map(|(component, linker, workers, interface)| {
                    modules.insert(
                        module,
                        Module {
                            path,
                            grants,
                            component,
                            linker,
                            workers,
                        },
                    );
                    interface
                });
                wire.send(&FromRunner::Loaded {
                    module,
                    loaded: interface.map_err(|e| format!("{e:#}")),
                })
                .await;
            }
            ToRunner::Run {
                test,
                module,
                export,
                timeout_ms,
            } => {
                let ran = run(
                    &engine,
                    &options.knobs,
                    &wire,
                    module,
                    &modules[&module],
                    &make,
                    &export,
                    Duration::from_millis(timeout_ms),
                )
                .await;
                wire.send(&FromRunner::Ran { test, ran }).await;
            }
            ToRunner::Unload { module } => {
                modules.remove(&module);
            }
            ToRunner::Hello { .. } | ToRunner::Alive | ToRunner::Evaluated { .. } => {
                unreachable!("the reader keeps these")
            }
        }
    }
}

/// End the runner with `exit`, `wado` gone or broken while a job or the setup
/// holds the main thread. A native call, such as one into a device, may hold
/// it for good, so nothing short of exiting ends the process.
fn end(exit: CliExit) -> ! {
    exit.exit()
}

/// Answer each `eval` in `evals` as `wado` does, and queue each job on `jobs`,
/// until `wado` closes the pipe or the jobs are no longer taken.
async fn forward(
    input: &mut Stdin,
    evals: &Pending<Outcome>,
    jobs: &mpsc::UnboundedSender<ToRunner>,
) -> io::Result<()> {
    while let Some(message) = receive_within(input, SILENCE).await? {
        match message {
            ToRunner::Alive => {}
            ToRunner::Evaluated { eval, outcome } => {
                if !evals.answer(eval, outcome) {
                    return Err(broken(format!("an answer to eval {eval}, never sent")));
                }
            }
            job @ (ToRunner::Load { .. } | ToRunner::Run { .. } | ToRunner::Unload { .. }) => {
                if jobs.send(job).is_err() {
                    return Ok(());
                }
            }
            ToRunner::Hello { .. } => return Err(broken("a second Hello".to_owned())),
        }
    }
    Ok(())
}

fn protocol_error(error: io::Error) -> CliExit {
    CliExit::error(format!("reading from wado test: {error}"))
}

/// The component `wasm` on `engine`, linked for a test, and its interface.
fn load<T: TestGuest>(
    engine: &Engine,
    wasm: &[u8],
    link: &impl Fn(&Engine, &Component, &mut Linker<T>) -> Result<()>,
    max_memory: Option<u64>,
) -> Result<(Component, Linker<T>, WorkersCtx, Interface)> {
    let component = Component::new(engine, wasm)?;
    let mut linker = host_linker(engine)?;
    eval_program::add_to_linker(&mut linker, |data: &mut T| &mut data.test_parts().eval)?;
    test_host::add_to_linker(&mut linker)?;
    link(engine, &component, &mut linker)?;
    linker.define_unknown_imports_as_traps(&component)?;
    let workers = WorkersCtx::new(&linker, &component, max_memory)?;
    let interface = Interface::of(&component, engine);
    Ok((component, linker, workers, interface))
}

/// Run the test function `export` of `module`, numbered `id` on `wire`, or say
/// why it could not start.
async fn run<T: TestGuest>(
    engine: &Engine,
    knobs: &RuntimeKnobs,
    wire: &Arc<Wire>,
    id: u32,
    module: &Module<T>,
    make: &impl Fn(GuestState, TestParts) -> T,
    export: &str,
    timeout: Duration,
) -> Result<RanTest, String> {
    let start = Instant::now();
    let clock = Arc::new(TestClock::new(start.into()));
    let (guest, stdout, stderr) = GuestState::new_capturing_stdio(
        &module.grants,
        slice::from_ref(&module.path),
        knobs.process.clone(),
    )
    .map_err(|e| format!("failed to set up store: {e:#}"))?;
    let parts = TestParts {
        test: TestState::default(),
        eval: RemoteEval {
            wire: Arc::clone(wire),
            module: id,
            clock: Some(Arc::clone(&clock)),
        },
    };
    let store = new_store(engine, make(guest, parts), knobs.max_memory);
    let ran = run_test(
        store,
        &module.linker,
        &module.component,
        module.workers.clone(),
        export,
        Deadline::Timeout(timeout),
        clock,
    )
    .await;
    Ok(RanTest::new(ran, start, &stdout, &stderr))
}

#[cfg(test)]
mod tests {
    use super::{Phase, ServeOptions};
    use crate::options::{CliExit, LogLevel, OptLevel, RuntimeKnobs};

    #[test]
    fn wado_gone_while_the_runner_works_ends_it_at_once() {
        let mut phase = Phase::Working;
        let exit = phase.gone(CliExit::error("gone")).unwrap();
        assert_eq!(exit.message, "Error: gone\n");
    }

    #[test]
    fn wado_gone_while_the_runner_waits_ends_it_once_it_looks() {
        let mut phase = Phase::Waiting;
        assert!(phase.gone(CliExit::error("gone")).is_none());
        assert_eq!(
            phase.enter(Phase::Working).unwrap_err().message,
            "Error: gone\n"
        );
        // Left as it was: the runner, returning, is not ended in its teardown.
        assert!(phase.gone(CliExit::error("again")).is_none());
        assert_eq!(
            phase.enter(Phase::Working).unwrap_err().message,
            "Error: gone\n"
        );
    }

    #[test]
    fn options_given_as_args_read_back_as_themselves() {
        let given = ServeOptions {
            opt_level: OptLevel::O2,
            log_level: LogLevel::Info,
            knobs: RuntimeKnobs {
                report_fuel: true,
                max_memory: Some(1 << 30),
                ..RuntimeKnobs::default()
            },
        };
        let args = ServeOptions::args(given.opt_level, given.log_level, &given.knobs);
        assert_eq!(ServeOptions::parse(args).unwrap(), given);
    }
}
