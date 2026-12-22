//! `wado test --on <command>`: the runner `<command>` starts, the far end of
//! `wado_host::test_protocol`, which loads each component and runs each test,
//! while `wado` compiles, judges and answers each `core:eval`.

use std::collections::BTreeMap;
use std::io;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncWrite};
use tokio::process::Command;
use tokio::sync::{Mutex as AsyncMutex, watch};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::{self, Instant};
use wado_host::eval_program::eval_host::Host as _;
use wado_host::options::{CliExit, LogLevel, OptLevel, RuntimeKnobs};
use wado_host::sync::{joined, lock, next_joined};
use wado_host::test_protocol::{
    FLAG, FromRunner, HELLO_WITHIN, Interface, LOAD_WITHIN, Pending, RUN_GRACE, RanTest,
    SETUP_WITHIN, SILENCE, ToRunner, VERSION, broken, heartbeat, receive_within, send,
};
use wado_host::test_run::{EPOCH_INTERVAL, Ended, TestClock};
use wado_host::test_serve::ServeOptions;
use wado_manifest::DevDependencies;

use crate::eval_host::{Caller, EvalHost, EvalSession};

type Reader = Box<dyn AsyncRead + Send + Unpin>;
type Writer = Box<dyn AsyncWrite + Send + Unpin>;

/// A runner running a run's tests.
pub(crate) struct Runner {
    wire: Arc<Wire>,
    /// Held across each load and each test, so the runner has one request at
    /// a time to answer and each deadline counts from its send.
    turn: AsyncMutex<()>,
    /// The task reading what the runner sends, until the first waiter it
    /// failed joins it.
    reader: AsyncMutex<Option<JoinHandle<()>>>,
}

/// `wado`'s side of the pipe: what it writes, and each load and test waiting
/// on the runner's answer.
struct Wire {
    /// Dropped once `wado` gives the runner up, so a runner that `stop` does
    /// not reach, behind a wrapper it kills, reads the end of its input.
    to: AsyncMutex<Option<Writer>>,
    /// Raised once `wado` gives the runner up, which ends every wait on it.
    given_up: watch::Sender<bool>,
    loads: Pending<Result<Interface, String>>,
    runs: Pending<Result<RanTest, String>>,
    /// The file each loaded module was compiled from, which its `eval` calls
    /// are made for.
    paths: Mutex<BTreeMap<u32, String>>,
    /// The clock of the test the runner is running, which the test's own
    /// `eval` calls stop.
    running: Mutex<Option<Arc<TestClock>>>,
    /// Ends the runner.
    stop: Box<dyn Fn() + Send + Sync>,
}

impl Wire {
    /// Send `message`, unless the runner is given up first. A runner that is
    /// gone fails what waits on it instead, once its stdout closes or goes
    /// silent.
    async fn send(&self, message: &ToRunner) {
        tokio::select! {
            () = async {
                if let Some(to) = &mut *self.to.lock().await {
                    let _ = send(to, message).await;
                }
            } => {}
            () = self.given_up() => {}
        }
    }

    /// Once the runner is given up.
    async fn given_up(&self) {
        let mut given_up = self.given_up.subscribe();
        drop(
            given_up
                .wait_for(|given_up| *given_up)
                .await
                .expect("the wire holds the sender"),
        );
    }

    /// End the runner, which can no longer be trusted to answer, for `reason`:
    /// fail what waits on it, end every wait, stop it and close its input.
    fn give_up(self: &Arc<Self>, reason: &str) {
        self.loads.close(reason);
        self.runs.close(reason);
        self.given_up.send_replace(true);
        (self.stop)();
        // Each write in flight ends with the wait, so the lock comes free.
        let wire = Arc::clone(self);
        tokio::spawn(async move { drop(wire.to.lock().await.take()) });
    }
}

/// Why a module or a test fails that waited on a runner that exited.
const EXITED: &str = "the runner exited";

impl Runner {
    /// Start `command`, words split at whitespace, as a runner for tests
    /// compiled at `opt_level`, run under `knobs`, whose `core:eval` calls
    /// `eval_host` answers.
    ///
    /// # Errors
    ///
    /// Fails if the runner does not start, or is another version of Wado.
    pub(crate) async fn start(
        command: &str,
        opt_level: OptLevel,
        log_level: LogLevel,
        knobs: &RuntimeKnobs,
        eval_host: Arc<EvalHost>,
    ) -> Result<Self, CliExit> {
        let mut words = command.split_whitespace();
        let program = words
            .next()
            .ok_or_else(|| CliExit::error("--on needs a command"))?;
        let mut child = Command::new(program)
            .args(words)
            .arg(FLAG)
            .args(ServeOptions::args(opt_level, log_level, knobs))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| CliExit::error(format!("--on {command}: {e}")))?;
        let from = child.stdout.take().expect("stdout is piped");
        let to = child.stdin.take().expect("stdin is piped");
        let child = Mutex::new(child);
        // A runner that has exited already is ended.
        let stop = move || drop(lock(&child).start_kill());
        Self::over(Box::new(from), Box::new(to), Box::new(stop), eval_host)
            .await
            .map_err(|e| CliExit::error(format!("--on {command}: {e}")))
    }

    /// The runner at the far end of `from` and `to`, which `stop` ends, once
    /// it has answered `Hello` as this version of Wado and set up its host.
    async fn over(
        mut from: Reader,
        to: Writer,
        stop: Box<dyn Fn() + Send + Sync>,
        eval_host: Arc<EvalHost>,
    ) -> Result<Self, String> {
        let wire = Arc::new(Wire {
            to: AsyncMutex::new(Some(to)),
            given_up: watch::Sender::new(false),
            loads: Pending::default(),
            runs: Pending::default(),
            paths: Mutex::default(),
            running: Mutex::default(),
            stop,
        });
        wire.send(&ToRunner::Hello {
            version: VERSION.to_string(),
        })
        .await;
        let hello = receive_within(&mut from, HELLO_WITHIN)
            .await
            .map_err(|e| format!("reading the runner's Hello: {e}"))?;
        match hello {
            Some(FromRunner::Hello { version }) if version == VERSION => {}
            Some(FromRunner::Hello { version }) => {
                return Err(format!(
                    "the runner is Wado {version}, and this wado {VERSION}"
                ));
            }
            Some(
                FromRunner::Alive
                | FromRunner::Ready
                | FromRunner::Loaded { .. }
                | FromRunner::Eval { .. }
                | FromRunner::Ran { .. },
            )
            | None => return Err("the runner did not answer with Hello".to_owned()),
        }
        time::timeout(SETUP_WITHIN, set_up(&mut from))
            .await
            .unwrap_or_else(|_| {
                Err(format!(
                    "the runner did not set up within {}s",
                    SETUP_WITHIN.as_secs()
                ))
            })?;
        let reader = tokio::spawn(read(from, Arc::clone(&wire), eval_host));
        tokio::spawn({
            let wire = Arc::clone(&wire);
            async move {
                let mut every = heartbeat();
                tokio::select! {
                    () = async {
                        loop {
                            every.tick().await;
                            wire.send(&ToRunner::Alive).await;
                        }
                    } => {}
                    () = wire.given_up() => {}
                }
            }
        });
        Ok(Self {
            wire,
            turn: AsyncMutex::new(()),
            reader: AsyncMutex::new(Some(reader)),
        })
    }

    /// Load `wasm`, compiled from `path`, for tests granted `grants`: the
    /// module, and its interface or why it did not load.
    pub(crate) async fn load(
        self: &Arc<Self>,
        path: &str,
        wasm: Vec<u8>,
        grants: Vec<(String, String)>,
    ) -> (RemoteModule, Result<Interface, String>) {
        let _turn = self.turn.lock().await;
        let (module, answered) = self.wire.loads.wait();
        lock(&self.wire.paths).insert(module, path.to_string());
        let clock = TestClock::new(Instant::now());
        self.wire
            .send(&ToRunner::Load {
                module,
                path: path.to_string(),
                wasm,
                grants,
            })
            .await;
        let loaded = match self.answer(answered, &clock, LOAD_WITHIN, "a load").await {
            Answered::Answer(loaded) => loaded,
            Answered::Missed(reason) => Err(reason),
        };
        let module = RemoteModule {
            runner: Arc::clone(self),
            module,
        };
        (module, loaded)
    }

    /// What the runner answered while `clock` was within `within`. Past that,
    /// `what` missed its deadline and the runner is stopped. Where it can no
    /// longer answer, why: a panic that ended the reading continues here
    /// first, ending the run.
    async fn answer<T>(
        &self,
        answered: impl Future<Output = Result<Result<T, String>, String>>,
        clock: &TestClock,
        within: Duration,
        what: &str,
    ) -> Answered<T> {
        let answered = tokio::select! {
            answered = answered => answered,
            () = passed(clock, within) => {
                let reason = format!(
                    "the runner was stopped: {what} did not end within {}s",
                    within.as_secs()
                );
                self.wire.give_up(&reason);
                return Answered::Missed(reason);
            }
        };
        if answered.is_err()
            && let Some(reader) = self.reader.lock().await.take()
        {
            joined(reader.await);
        }
        Answered::Answer(answered.and_then(|answer| answer))
    }
}

/// What a request to the runner came to.
enum Answered<T> {
    /// The runner's answer, or why it can no longer give one.
    Answer(Result<T, String>),
    /// The request missed its deadline, for this reason, and the runner was
    /// stopped.
    Missed(String),
}

impl Drop for Runner {
    fn drop(&mut self) {
        self.wire.give_up("the run is over");
    }
}

/// Once the runner on `from` says it is `Ready`, or why it never will.
async fn set_up(from: &mut Reader) -> Result<(), String> {
    loop {
        match receive_within(from, SILENCE).await {
            Ok(Some(FromRunner::Alive)) => {}
            Ok(Some(FromRunner::Ready)) => return Ok(()),
            Ok(Some(
                FromRunner::Hello { .. }
                | FromRunner::Loaded { .. }
                | FromRunner::Eval { .. }
                | FromRunner::Ran { .. },
            )) => return Err("the runner broke the protocol: it answered before Ready".to_owned()),
            Ok(None) => return Err("the runner exited while setting up".to_owned()),
            Err(e) => return Err(format!("setting up the runner: {e}")),
        }
    }
}

/// Once `clock` has passed `within`.
async fn passed(clock: &TestClock, within: Duration) {
    let mut every = time::interval(EPOCH_INTERVAL);
    while clock.own() <= within {
        every.tick().await;
    }
}

/// A module the runner holds, until this drops.
pub(crate) struct RemoteModule {
    runner: Arc<Runner>,
    module: u32,
}

impl RemoteModule {
    /// Run the test function `export`, failing it once its own time passes
    /// `timeout`: how it went, or why it could not start.
    pub(crate) async fn run(&self, export: &str, timeout: Duration) -> Result<RanTest, String> {
        let runner = &self.runner;
        let wire = &runner.wire;
        let _turn = runner.turn.lock().await;
        let (test, answered) = wire.runs.wait();
        let clock = Arc::new(TestClock::new(Instant::now()));
        *lock(&wire.running) = Some(Arc::clone(&clock));
        wire.send(&ToRunner::Run {
            test,
            module: self.module,
            export: export.to_string(),
            timeout_ms: u64::try_from(timeout.as_millis()).expect("a timeout fits in u64 ms"),
        })
        .await;
        let answered = runner
            .answer(answered, &clock, timeout + RUN_GRACE, "the test")
            .await;
        *lock(&wire.running) = None;
        match answered {
            Answered::Answer(ran) => ran,
            // Stuck past its timeout, as a test that a plain run times out.
            Answered::Missed(_) => Ok(RanTest {
                ended: Ended::TimedOut,
                fuel: None,
                fuel_regions: Vec::new(),
                coverage: None,
                stdout: Vec::new(),
                stderr: Vec::new(),
                duration: clock.own(),
            }),
        }
    }
}

impl Drop for RemoteModule {
    fn drop(&mut self) {
        let wire = Arc::clone(&self.runner.wire);
        let module = self.module;
        lock(&wire.paths).remove(&module);
        tokio::spawn(async move { wire.send(&ToRunner::Unload { module }).await });
    }
}

/// Route what the runner sends until it closes: answers to their waiters, and
/// each `eval` to `eval_host`. Ending, by a panic too, fails every waiter.
async fn read(from: Reader, wire: Arc<Wire>, eval_host: Arc<EvalHost>) {
    let _closing = (wire.loads.closing(EXITED), wire.runs.closing(EXITED));
    // Joined here, so a panic answering an `eval` ends the run.
    let mut evals = JoinSet::new();
    // Kept across an `eval` ending, which would otherwise drop a message
    // half read.
    let mut receiving = Box::pin(next_message(from));
    let ended = loop {
        let (from, message) = tokio::select! {
            received = &mut receiving => received,
            () = next_joined(&mut evals) => continue,
            () = wire.given_up() => break None,
        };
        receiving = Box::pin(next_message(from));
        break Some(match message {
            Ok(Some(message)) => match route(message, &wire, &eval_host, &mut evals) {
                Ok(()) => continue,
                Err(broken) => format!("the runner broke the protocol: {broken}"),
            },
            Ok(None) => EXITED.to_owned(),
            Err(e) if e.kind() == io::ErrorKind::TimedOut => format!("the runner went silent: {e}"),
            Err(e) => format!("the runner broke the protocol: {e}"),
        });
    };
    if let Some(reason) = ended {
        wire.give_up(&reason);
    }
    // What answers an `eval` the runner no longer waits on still ends, and
    // its panic still ends the run.
    while !evals.is_empty() {
        next_joined(&mut evals).await;
    }
}

/// The next message on `from`, and `from` to read the one after.
async fn next_message(mut from: Reader) -> (Reader, io::Result<Option<FromRunner>>) {
    let message = receive_within(&mut from, SILENCE).await;
    (from, message)
}

/// Hand `message` to what waits on it, or say how it breaks the protocol.
fn route(
    message: FromRunner,
    wire: &Arc<Wire>,
    eval_host: &Arc<EvalHost>,
    evals: &mut JoinSet<()>,
) -> io::Result<()> {
    let answered = match message {
        FromRunner::Alive => true,
        FromRunner::Loaded { module, loaded } => wire.loads.answer(module, loaded),
        FromRunner::Ran { test, ran } => wire.runs.answer(test, ran),
        FromRunner::Eval {
            eval,
            module,
            by_test,
            source,
            fuel,
        } => {
            let Some(path) = lock(&wire.paths).get(&module).cloned() else {
                return Err(broken(format!("an eval for module {module}, not loaded")));
            };
            let clock = if by_test {
                let Some(clock) = lock(&wire.running).clone() else {
                    return Err(broken("an eval by a test, while none runs".to_owned()));
                };
                Some(clock)
            } else {
                None
            };
            let wire = Arc::clone(wire);
            let mut session = EvalSession::for_program(
                Arc::clone(eval_host),
                Caller::of_entry(path, DevDependencies::Imported),
            );
            evals.spawn(async move {
                if let Some(clock) = &clock {
                    clock.enter_eval();
                }
                let outcome = session.run(source, fuel).await;
                if let Some(clock) = &clock {
                    clock.leave_eval();
                }
                wire.send(&ToRunner::Evaluated { eval, outcome }).await;
            });
            true
        }
        FromRunner::Hello { .. } => return Err(broken("a second Hello".to_owned())),
        FromRunner::Ready => return Err(broken("a second Ready".to_owned())),
    };
    if answered {
        Ok(())
    } else {
        Err(broken("an answer to nothing sent".to_owned()))
    }
}

#[cfg(test)]
mod tests {
    use std::pin::pin;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use tokio::io::{DuplexStream, duplex};
    use tokio::time;
    use wado_host::test_protocol::{
        FromRunner, HEARTBEAT, HELLO_WITHIN, Interface, LOAD_WITHIN, SILENCE, ToRunner, VERSION,
        receive, send,
    };
    use wado_host::test_run::Ended;

    use super::Runner;
    use crate::eval_host::EvalHost;
    use crate::knobs::CompileKnobs;

    /// A runner over a pipe, whose far end answers `Hello`, beats through a
    /// `setup` of that long, says it is `Ready`, and then hands each message
    /// to `answer`, sending `Alive` where `beating`, until its input ends: the
    /// runner, and whether it was stopped. Stopping it does not end it, as it
    /// does not end a runner behind a wrapper that `stop` kills.
    async fn fake(
        setup: Duration,
        beating: bool,
        answer: fn(ToRunner) -> Option<FromRunner>,
    ) -> (Arc<Runner>, Arc<AtomicBool>) {
        let (to_runner, mut runner_in) = duplex(1 << 16);
        let (mut runner_out, from_runner) = duplex(1 << 16);
        let stopped = Arc::new(AtomicBool::new(false));
        tokio::spawn(async move {
            let hello: Option<ToRunner> = receive(&mut runner_in).await.unwrap();
            assert!(matches!(hello, Some(ToRunner::Hello { .. })));
            let hello = FromRunner::Hello {
                version: VERSION.to_string(),
            };
            send(&mut runner_out, &hello).await.unwrap();
            let mut every = time::interval(HEARTBEAT);
            let mut set_up = pin!(time::sleep(setup));
            loop {
                tokio::select! {
                    () = &mut set_up => break,
                    _ = every.tick() => send(&mut runner_out, &FromRunner::Alive).await.unwrap(),
                }
            }
            send(&mut runner_out, &FromRunner::Ready).await.unwrap();
            serve_fake(runner_in, runner_out, beating, answer).await;
        });
        let stop = {
            let stopped = Arc::clone(&stopped);
            move || stopped.store(true, Ordering::SeqCst)
        };
        let eval_host = Arc::new(EvalHost::for_programs(&CompileKnobs::default()));
        let runner = Runner::over(
            Box::new(from_runner),
            Box::new(to_runner),
            Box::new(stop),
            eval_host,
        )
        .await
        .unwrap();
        (Arc::new(runner), stopped)
    }

    async fn serve_fake(
        mut from: DuplexStream,
        mut to: DuplexStream,
        beating: bool,
        answer: fn(ToRunner) -> Option<FromRunner>,
    ) {
        let mut every = time::interval(HEARTBEAT);
        loop {
            tokio::select! {
                _ = every.tick(), if beating => {
                    // `wado` may no longer read what it gave up on.
                    if send(&mut to, &FromRunner::Alive).await.is_err() {
                        return;
                    }
                }
                message = receive(&mut from) => {
                    let Some(message) = message.unwrap() else { return };
                    if let Some(answer) = answer(message) {
                        send(&mut to, &answer).await.unwrap();
                    }
                }
            }
        }
    }

    fn loads(message: ToRunner) -> Option<FromRunner> {
        match message {
            ToRunner::Load { module, .. } => Some(FromRunner::Loaded {
                module,
                loaded: Ok(Interface {
                    exports: Vec::new(),
                    imports: Vec::new(),
                }),
            }),
            ToRunner::Hello { .. }
            | ToRunner::Alive
            | ToRunner::Run { .. }
            | ToRunner::Unload { .. }
            | ToRunner::Evaluated { .. } => None,
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_runner_gone_silent_fails_what_waits_on_it_and_is_stopped() {
        let (runner, stopped) = fake(Duration::ZERO, false, |_| None).await;
        let (_module, loaded) = runner.load("a_test.wado", Vec::new(), Vec::new()).await;
        assert_eq!(
            loaded.unwrap_err(),
            "the runner went silent: nothing arrived for 15s"
        );
        assert!(stopped.load(Ordering::SeqCst));
    }

    #[tokio::test(start_paused = true)]
    async fn a_test_the_runner_never_reports_times_out_and_stops_the_runner() {
        let (runner, stopped) = fake(Duration::ZERO, true, loads).await;
        let (module, loaded) = runner.load("a_test.wado", Vec::new(), Vec::new()).await;
        loaded.unwrap();
        let ran = module.run("test", Duration::from_secs(1)).await.unwrap();
        assert!(matches!(ran.ended, Ended::TimedOut), "{:?}", ran.ended);
        assert!(stopped.load(Ordering::SeqCst));
        let after = time::timeout(SILENCE, module.run("test", Duration::from_secs(1)))
            .await
            .expect("a runner given up is waited on no more");
        assert_eq!(
            after.unwrap_err(),
            "the runner was stopped: the test did not end within 11s"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_runner_that_beats_is_waited_on() {
        let (runner, stopped) = fake(Duration::ZERO, true, |_| None).await;
        let (_module, loaded) = runner.load("a_test.wado", Vec::new(), Vec::new()).await;
        assert_eq!(
            loaded.unwrap_err(),
            "the runner was stopped: a load did not end within 300s"
        );
        assert!(stopped.load(Ordering::SeqCst));
    }

    #[tokio::test(start_paused = true)]
    async fn a_runner_setting_up_is_waited_on_past_its_hello() {
        let setup = HELLO_WITHIN + LOAD_WITHIN;
        let (runner, stopped) = fake(setup, true, loads).await;
        let (_module, loaded) = runner.load("a_test.wado", Vec::new(), Vec::new()).await;
        loaded.unwrap();
        assert!(!stopped.load(Ordering::SeqCst));
    }
}
