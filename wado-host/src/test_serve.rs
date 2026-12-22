//! A runner's end of [`crate::test_protocol`]: started with its `--test-protocol`
//! flag, it loads each component `wado test` sends, runs each test it is asked
//! to on the runner's own host, and there too each program a test evaluates,
//! once `wado` has compiled it.
//!
//! The tests run one at a time, so a device is never shared between two.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io;
use std::slice;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use lexopt::Arg::{Long, Short};
use lexopt::Parser;
use tokio::io::{Stdin, Stdout, stdin, stdout};
use tokio::sync::{Mutex as AsyncMutex, mpsc};
use tokio::task::{JoinHandle, spawn_blocking};
use tokio::time;
use wasmtime::Engine;
use wasmtime::component::{Component, Linker};

use crate::eval_program::{self, Link, Outcome, ProgramRunner, eval_host};
use crate::file_identity::running_binary;
use crate::guest::{GuestState, host_linker, new_store};
use crate::options::{
    CliExit, LogLevel, OptLevel, ProfileMode, RuntimeKnobOpt, RuntimeKnobs, match_opt, next_arg,
    parse_log_level_arg, parse_opt_level_arg, unexpected_arg,
};
use crate::sync::joined;
use crate::test_host::{self, TestState, Tested};
use crate::test_protocol::{
    EVAL_WITHIN, EvalAnswer, FromRunner, HELLO_WITHIN, Interface, Pending, RanTest, SILENCE,
    ToRunner, VERSION, broken, heartbeat, receive_within, send,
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
    /// The store's handle on `core:eval`.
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
    evals: Pending<EvalAnswer>,
}

impl Wire {
    /// Send `message` to `wado`. A `wado` that is gone ends the runner with it.
    async fn send(&self, message: &FromRunner) {
        if let Err(e) = send(&mut *self.out.lock().await, message).await {
            end(&CliExit::error(format!("writing to wado test: {e}")));
        }
    }
}

/// What runs a compiled program on some fuel: [`ProgramRunner::run`] on the
/// runner's own host, whatever its store data.
type RunProgram = Arc<dyn Fn(&[u8], u64) -> Outcome + Send + Sync>;

/// A test store's handle on `core:eval`: `wado` compiles the program, and the
/// runner runs it.
pub struct RemoteEval {
    wire: Arc<Wire>,
    run_program: RunProgram,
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
            run_program: Arc::clone(&self.run_program),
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
        let by_test = self.clock.is_some();
        let (eval, answered) = self.wire.evals.wait();
        let request = FromRunner::Eval {
            eval,
            module: self.module,
            by_test,
            source,
            fuel,
        };
        let asked = async {
            self.wire.send(&request).await;
            answered.await
        };
        // Nothing is left to run a test for once `wado` is gone.
        let answer = time::timeout(EVAL_WITHIN, asked)
            .await
            .unwrap_or_else(|_| {
                end(&CliExit::error(format!(
                    "wado test did not answer core:eval within {}s",
                    EVAL_WITHIN.as_secs()
                )))
            })
            .unwrap_or_else(|reason| panic!("core:eval: {reason}"));
        let outcome = match answer {
            EvalAnswer::Settled(outcome) => outcome,
            EvalAnswer::Run { program, wasm } => {
                let run_program = Arc::clone(&self.run_program);
                // `wado` gives the runner up if this takes too long.
                let outcome = joined(spawn_blocking(move || run_program(&wasm, fuel)).await);
                self.wire
                    .send(&FromRunner::EvalRan {
                        program,
                        by_test,
                        outcome: outcome.clone(),
                    })
                    .await;
                outcome
            }
        };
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
                end(&match forward(&mut input, &wire.evals, &jobs).await {
                    Ok(()) => CliExit::success(),
                    Err(e) => protocol_error(e),
                })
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
/// runner. `device` tells what the host serves from any other device. `make`
/// builds store data over a guest state: a test's with its [`TestParts`], and
/// without any an evaluated program's. `link` adds what the runner serves
/// beyond every guest's imports.
///
/// # Errors
///
/// Returns an error if the engine cannot be built.
pub async fn serve<T: TestGuest>(
    session: Session,
    device: &str,
    make: impl Fn(GuestState, Option<TestParts>) -> T + Send + Sync + 'static,
    link: Link<T>,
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
    let make = Arc::new(make);
    let programs = ProgramRunner::serving(
        options.opt_level,
        Arc::new({
            let make = Arc::clone(&make);
            move |guest| make(guest, None)
        }),
        link,
    );
    let run_program: RunProgram = Arc::new(move |wasm, fuel| programs.run(wasm, fuel));
    wire.send(&FromRunner::Ready {
        host: format!("{} {device}", running_binary()),
    })
    .await;

    let mut modules: BTreeMap<u32, Module<T>> = BTreeMap::new();
    while let Some(job) = queued.recv().await {
        match job {
            ToRunner::Load {
                module,
                path,
                wasm,
                grants,
            } => {
                let loaded = load(&engine, &wasm, link, options.knobs.max_memory);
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
                let eval = RemoteEval {
                    wire: Arc::clone(&wire),
                    run_program: Arc::clone(&run_program),
                    module,
                    clock: None,
                };
                let ran = run(
                    &engine,
                    &options.knobs,
                    eval,
                    &modules[&module],
                    make.as_ref(),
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
    joined(reader.await);
    unreachable!("the reader ends the runner once wado is gone")
}

/// End the runner with `exit`, whatever its other threads are doing. A native
/// call may hold the main thread for good, and the read of stdin holds the
/// runtime's shutdown until `wado` closes it, so the runner never returns. Nor
/// does it run the exit handlers: a GPU driver's deadlock with a call still in
/// it.
pub(crate) fn end(exit: &CliExit) -> ! {
    eprint!("{}", exit.message);
    // SAFETY: `_exit` takes any status and does not return.
    unsafe { libc::_exit(exit.exit_code) }
}

/// Answer each `eval` in `evals` as `wado` does, and queue each job on `jobs`,
/// until `wado` closes the pipe or the jobs are no longer taken.
async fn forward(
    input: &mut Stdin,
    evals: &Pending<EvalAnswer>,
    jobs: &mpsc::UnboundedSender<ToRunner>,
) -> io::Result<()> {
    while let Some(message) = receive_within(input, SILENCE).await? {
        match message {
            ToRunner::Alive => {}
            ToRunner::Evaluated { eval, answer } => {
                if !evals.answer(eval, answer) {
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
    link: Link<T>,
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

/// Run the test function `export` of `module`, whose handle on `core:eval` is
/// `eval`, stopping the test's clock, or say why it could not start.
async fn run<T: TestGuest>(
    engine: &Engine,
    knobs: &RuntimeKnobs,
    eval: RemoteEval,
    module: &Module<T>,
    make: &impl Fn(GuestState, Option<TestParts>) -> T,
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
            clock: Some(Arc::clone(&clock)),
            ..eval
        },
    };
    let store = new_store(engine, make(guest, Some(parts)), knobs.max_memory);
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
    use super::ServeOptions;
    use crate::options::{LogLevel, OptLevel, RuntimeKnobs};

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
