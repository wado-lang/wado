//! `wado test --on <command>`: the runner `<command>` starts, the far end of
//! `wado_host::test_protocol`, which loads each component and runs each test
//! and each program a test evaluates, while `wado` compiles, judges and caches.

use std::collections::BTreeMap;
use std::io;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncWrite};
use tokio::process::Command;
use tokio::sync::{Mutex as AsyncMutex, MutexGuard, RwLock, watch};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::{self, Instant};
use wado_host::eval_program::Outcome;
use wado_host::options::{CliExit, LogLevel, OptLevel, RuntimeKnobs};
use wado_host::sync::{joined, lock, next_joined};
use wado_host::test_protocol::{
    EVAL_WITHIN, EvalAnswer, FLAG, FromRunner, HELLO_WITHIN, Interface, LOAD_WITHIN, Pending,
    RUN_GRACE, RanTest, SETUP_WITHIN, SILENCE, ToRunner, VERSION, broken, heartbeat,
    receive_within, send,
};
use wado_host::test_run::{EPOCH_INTERVAL, Ended, TestClock};
use wado_host::test_serve::ServeOptions;
use wado_manifest::DevDependencies;

use crate::eval_host::{Caller, EvalHost, Prepared};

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

/// `wado`'s side of the pipe: what it writes, and each load, test and
/// evaluated program waiting on the runner's answer.
struct Wire {
    /// Dropped once `wado` gives the runner up, so a runner that `stop` does
    /// not reach, behind a wrapper it kills, reads the end of its input.
    to: AsyncMutex<Option<Writer>>,
    /// Raised once `wado` gives the runner up, which ends every wait on it.
    given_up: watch::Sender<bool>,
    loads: Pending<Result<Interface, String>>,
    runs: Pending<Result<RanTest, String>>,
    programs: Pending<Option<Outcome>>,
    /// Held for reading while the runner has a program to run, which may be
    /// longer than it runs the test that evaluated it.
    evaluating: RwLock<()>,
    /// The clock of the test that evaluated each program the runner has, which
    /// the program's report restarts. A worker's program stops none.
    stopped: Mutex<BTreeMap<u32, Arc<TestClock>>>,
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
        self.programs.close(reason);
        self.given_up.send_replace(true);
        (self.stop)();
        // Each write in flight ends with the wait, so the lock comes free.
        let wire = Arc::clone(self);
        tokio::spawn(async move { drop(wire.to.lock().await.take()) });
    }

    /// Give the runner up for `what`, which did not end `within`: the reason.
    fn missed(self: &Arc<Self>, what: &str, within: Duration) -> String {
        let reason = format!(
            "the runner was stopped: {what} did not end within {}s",
            within.as_secs()
        );
        self.give_up(&reason);
        reason
    }
}

/// Why a module or a test fails that waited on a runner that exited.
const EXITED: &str = "the runner exited";

impl Runner {
    /// Start `command`, words split at whitespace, as a runner for tests
    /// compiled at `opt_level`, run under `knobs`, the programs they evaluate
    /// compiled by `eval_host`.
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
            programs: Pending::default(),
            evaluating: RwLock::default(),
            stopped: Mutex::default(),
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
                | FromRunner::Ready { .. }
                | FromRunner::Loaded { .. }
                | FromRunner::Eval { .. }
                | FromRunner::EvalRan { .. }
                | FromRunner::Ran { .. },
            )
            | None => return Err("the runner did not answer with Hello".to_owned()),
        }
        // From its Hello on the runner gives up a silent `wado`, so `wado`
        // beats through the setup.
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
        // Dropped by a setup that fails, which gives the runner up.
        let mut runner = Self {
            wire,
            turn: AsyncMutex::new(()),
            reader: AsyncMutex::new(None),
        };
        let host = time::timeout(SETUP_WITHIN, set_up(&mut from))
            .await
            .unwrap_or_else(|_| {
                Err(format!(
                    "the runner did not set up within {}s",
                    SETUP_WITHIN.as_secs()
                ))
            })?;
        let programs = Arc::new(Programs { eval_host, host });
        let reader = tokio::spawn(read(from, Arc::clone(&runner.wire), programs));
        *runner.reader.get_mut() = Some(reader);
        Ok(runner)
    }

    /// The turn to hand the runner a load or a test, once every program an
    /// earlier test left running has ended. Each has a deadline of its own, so
    /// this waits no longer than that. A program still compiling is not waited
    /// for: the test's stores had dropped by its `Ran`, so the runner does not
    /// run it.
    async fn take_turn(&self) -> MutexGuard<'_, ()> {
        let turn = self.turn.lock().await;
        drop(self.wire.evaluating.write().await);
        turn
    }

    /// Load `wasm`, compiled from `path`, for tests granted `grants`: the
    /// module, and its interface or why it did not load.
    pub(crate) async fn load(
        self: &Arc<Self>,
        path: &str,
        wasm: Vec<u8>,
        grants: Vec<(String, String)>,
    ) -> (RemoteModule, Result<Interface, String>) {
        let _turn = self.take_turn().await;
        let (module, answered) = self.wire.loads.wait();
        lock(&self.wire.paths).insert(module, path.to_string());
        let clock = TestClock::new(Instant::now());
        let load = ToRunner::Load {
            module,
            path: path.to_string(),
            wasm,
            grants,
        };
        let asked = self.ask(&load, answered, &clock, LOAD_WITHIN, "a load");
        let loaded = match asked.await {
            Answered::Answer(loaded) => loaded,
            Answered::Missed(reason) => Err(reason),
        };
        let module = RemoteModule {
            runner: Arc::clone(self),
            module,
        };
        (module, loaded)
    }

    /// Send `request`, and what the runner `answered` while `clock` was within
    /// `within`, the sending included. Past that, `what` missed its deadline
    /// and the runner is stopped. Where it can no longer answer, why: a panic
    /// that ended the reading continues here first, ending the run.
    async fn ask<T>(
        &self,
        request: &ToRunner,
        answered: impl Future<Output = Result<Result<T, String>, String>>,
        clock: &TestClock,
        within: Duration,
        what: &str,
    ) -> Answered<T> {
        let answered = tokio::select! {
            answered = async {
                self.wire.send(request).await;
                answered.await
            } => answered,
            () = passed(clock, within) => {
                return Answered::Missed(self.wire.missed(what, within));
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

/// The host the runner on `from` names once it is `Ready`, or why it never
/// will be.
async fn set_up(from: &mut Reader) -> Result<String, String> {
    loop {
        match receive_within(from, SILENCE).await {
            Ok(Some(FromRunner::Alive)) => {}
            Ok(Some(FromRunner::Ready { host })) => return Ok(host),
            Ok(Some(
                FromRunner::Hello { .. }
                | FromRunner::Loaded { .. }
                | FromRunner::Eval { .. }
                | FromRunner::EvalRan { .. }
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
        let _turn = runner.take_turn().await;
        let (test, answered) = wire.runs.wait();
        let clock = Arc::new(TestClock::new(Instant::now()));
        *lock(&wire.running) = Some(Arc::clone(&clock));
        let run = ToRunner::Run {
            test,
            module: self.module,
            export: export.to_string(),
            timeout_ms: u64::try_from(timeout.as_millis()).expect("a timeout fits in u64 ms"),
        };
        let answered = runner
            .ask(&run, answered, &clock, timeout + RUN_GRACE, "the test")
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

/// What compiles the programs a runner's tests evaluate, for the runner to run.
struct Programs {
    eval_host: Arc<EvalHost>,
    /// The runner's host, as its `Ready` names it.
    host: String,
}

impl Programs {
    /// Answer `eval`, whose test's clock is `clock`: with its outcome where it
    /// is known already, and otherwise with the program compiled, whose outcome
    /// the runner then reports.
    async fn answer(
        &self,
        wire: &Arc<Wire>,
        eval: u32,
        caller: &Caller,
        source: String,
        fuel: u64,
        clock: Option<Arc<TestClock>>,
    ) {
        let prepared = self
            .eval_host
            .prepare_for(&self.host, caller, source, fuel)
            .await;
        let (wasm, record) = match prepared {
            Prepared::Settled(outcome) => {
                if let Some(clock) = clock {
                    clock.leave_eval();
                }
                let answer = EvalAnswer::Settled(outcome);
                wire.send(&ToRunner::Evaluated { eval, answer }).await;
                return;
            }
            Prepared::Program { wasm, record } => (wasm, record),
        };
        let _evaluating = wire.evaluating.read().await;
        let (program, ran) = wire.programs.wait();
        if let Some(clock) = clock {
            lock(&wire.stopped).insert(program, clock);
        }
        let answer = EvalAnswer::Run { program, wasm };
        let asked = async {
            wire.send(&ToRunner::Evaluated { eval, answer }).await;
            ran.await
        };
        match time::timeout(EVAL_WITHIN, asked).await {
            Ok(Ok(Some(outcome))) => record.keep_success(outcome),
            // The program did not run.
            Ok(Ok(None)) => {}
            // The runner is gone, which the test it ran reports.
            Ok(Err(_)) => {}
            Err(_) => drop(wire.missed("an eval", EVAL_WITHIN)),
        }
    }
}

/// Route what the runner sends until it closes: answers to their waiters, and
/// each `eval` to `programs`. Ending, by a panic too, fails every waiter.
async fn read(from: Reader, wire: Arc<Wire>, programs: Arc<Programs>) {
    let _closing = (
        wire.loads.closing(EXITED),
        wire.runs.closing(EXITED),
        wire.programs.closing(EXITED),
    );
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
            Ok(Some(message)) => match route(message, &wire, &programs, &mut evals) {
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
    programs: &Arc<Programs>,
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
            // The clock stops here, not in the task, and restarts before the
            // test can call `eval` again: in the task ahead of a settled
            // answer's send, and otherwise on `EvalRan`.
            let clock = if by_test {
                let Some(clock) = lock(&wire.running).clone() else {
                    return Err(broken("an eval by a test, while none runs".to_owned()));
                };
                clock.enter_eval();
                Some(clock)
            } else {
                None
            };
            let wire = Arc::clone(wire);
            let programs = Arc::clone(programs);
            evals.spawn(async move {
                let caller = Caller::of_entry(path, DevDependencies::Imported);
                programs
                    .answer(&wire, eval, &caller, source, fuel, clock)
                    .await;
            });
            true
        }
        FromRunner::EvalRan { program, outcome } => {
            if let Some(clock) = lock(&wire.stopped).remove(&program) {
                clock.leave_eval();
            }
            wire.programs.answer(program, outcome)
        }
        FromRunner::Hello { .. } => return Err(broken("a second Hello".to_owned())),
        FromRunner::Ready { .. } => return Err(broken("a second Ready".to_owned())),
    };
    if answered {
        Ok(())
    } else {
        Err(broken("an answer to nothing sent".to_owned()))
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::future::pending;
    use std::pin::pin;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use tempfile::{TempDir, tempdir};
    use tokio::io::{DuplexStream, duplex};
    use tokio::sync::mpsc;
    use tokio::time;
    use wado_host::eval_program::{Outcome, Ran, Status};
    use wado_host::test_protocol::{
        EvalAnswer, FromRunner, HEARTBEAT, HELLO_WITHIN, Interface, LOAD_WITHIN, RanTest, SILENCE,
        ToRunner, VERSION, receive, receive_within, send,
    };
    use wado_host::test_run::Ended;

    use super::Runner;
    use crate::eval_host::EvalHost;
    use crate::knobs::CompileKnobs;

    /// What a far end answers one message with, in order.
    type Answer = Box<dyn FnMut(ToRunner) -> Vec<FromRunner> + Send>;

    /// What the far end does once it is `Ready`.
    enum Far {
        /// Beats, and answers each message as this does.
        Answers(Answer),
        /// Reads, and sends nothing.
        Silent,
        /// Beats, and reads nothing.
        Deaf,
    }

    /// A runner over a pipe, whose far end answers `Hello`, beats through a
    /// `setup` of that long, says it is `Ready`, and then does as `far` says,
    /// until its input ends or goes silent: the runner, and whether it was
    /// stopped. Stopping it does not end it, as it does not end a runner
    /// behind a wrapper that `stop` kills.
    async fn fake(setup: Duration, far: Far) -> (Arc<Runner>, Arc<AtomicBool>) {
        fake_on("a host", setup, far).await
    }

    /// [`fake`], on the host it names `host`.
    async fn fake_on(
        host: &'static str,
        setup: Duration,
        far: Far,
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
            let (answers, answered) = mpsc::unbounded_channel();
            let beats = !matches!(far, Far::Silent);
            tokio::select! {
                () = read_fake(runner_in, far, answers) => {}
                () = write_fake(runner_out, host, setup, beats, answered) => {}
            }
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

    async fn read_fake(
        mut from: DuplexStream,
        far: Far,
        answers: mpsc::UnboundedSender<FromRunner>,
    ) {
        let mut answer = match far {
            Far::Answers(answer) => answer,
            Far::Silent => Box::new(|_| Vec::new()),
            Far::Deaf => return pending().await,
        };
        while let Ok(Some(message)) = receive_within(&mut from, SILENCE).await {
            for answer in answer(message) {
                answers.send(answer).unwrap();
            }
        }
    }

    async fn write_fake(
        mut to: DuplexStream,
        host: &str,
        setup: Duration,
        beats: bool,
        mut answered: mpsc::UnboundedReceiver<FromRunner>,
    ) {
        let mut every = time::interval(HEARTBEAT);
        let mut set_up = pin!(time::sleep(setup));
        let mut ready = false;
        loop {
            let message = tokio::select! {
                () = &mut set_up, if !ready => {
                    ready = true;
                    FromRunner::Ready { host: host.to_owned() }
                }
                _ = every.tick(), if !ready || beats => FromRunner::Alive,
                Some(answer) = answered.recv() => answer,
                else => return pending().await,
            };
            // `wado` may no longer read what it gave up on.
            if send(&mut to, &message).await.is_err() {
                return;
            }
        }
    }

    fn loads(message: ToRunner) -> Vec<FromRunner> {
        match message {
            ToRunner::Load { module, .. } => vec![FromRunner::Loaded {
                module,
                loaded: Ok(Interface {
                    exports: Vec::new(),
                    imports: Vec::new(),
                }),
            }],
            ToRunner::Hello { .. }
            | ToRunner::Alive
            | ToRunner::Run { .. }
            | ToRunner::Unload { .. }
            | ToRunner::Evaluated { .. } => Vec::new(),
        }
    }

    /// Loads, and runs a test that evaluates one program, whose answer `ran`
    /// takes: what running the program gives, and nothing where it never ends.
    /// The test prints whether the program ran.
    fn evaluates(mut ran: impl FnMut() -> Option<Outcome> + Send + 'static) -> Far {
        let mut running = 0;
        Far::Answers(Box::new(move |message| match message {
            ToRunner::Run { test, module, .. } => {
                running = test;
                vec![eval(module, true)]
            }
            ToRunner::Evaluated {
                answer: EvalAnswer::Settled(_),
                ..
            } => vec![printed(running, "cached")],
            ToRunner::Evaluated {
                answer: EvalAnswer::Run { program, .. },
                ..
            } => ran().map_or_else(Vec::new, |outcome| {
                vec![
                    FromRunner::EvalRan {
                        program,
                        outcome: Some(outcome),
                    },
                    printed(running, "ran"),
                ]
            }),
            ToRunner::Hello { .. }
            | ToRunner::Alive
            | ToRunner::Load { .. }
            | ToRunner::Unload { .. } => loads(message),
        }))
    }

    fn exited(code: i32) -> Outcome {
        Outcome::Ran(Ran {
            stdout: Vec::new(),
            stderr: Vec::new(),
            status: Status::Exited(code),
        })
    }

    fn printed(test: u32, stdout: &str) -> FromRunner {
        FromRunner::Ran {
            test,
            ran: Ok(RanTest {
                ended: Ended::Returned(Ok(())),
                fuel: None,
                fuel_regions: Vec::new(),
                coverage: None,
                stdout: stdout.as_bytes().to_vec(),
                stderr: Vec::new(),
                duration: Duration::ZERO,
            }),
        }
    }

    /// A package of its own, so what a test caches goes with it, and the path
    /// of a test file in it.
    fn package() -> (TempDir, String) {
        let dir = tempdir().unwrap();
        fs::write(
            dir.path().join("wado.toml"),
            "[package]\nnamespace = \"acme\"\nname = \"app\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        let path = dir.path().join("a_test.wado").to_str().unwrap().to_owned();
        (dir, path)
    }

    #[tokio::test]
    async fn an_outcome_is_cached_for_its_host_once_the_program_exits_with_0() {
        let (_package, path) = package();
        let mut codes = [1, 0].into_iter();
        let far = evaluates(move || Some(exited(codes.next().expect("two programs run"))));
        let (runner, _) = fake_on("a host", Duration::ZERO, far).await;
        let (module, loaded) = runner.load(&path, Vec::new(), Vec::new()).await;
        loaded.unwrap();
        for printed in ["ran", "ran", "cached"] {
            let ran = module.run("test", Duration::from_secs(1)).await.unwrap();
            assert_eq!(String::from_utf8(ran.stdout).unwrap(), printed);
        }

        let far = evaluates(|| Some(exited(0)));
        let (runner, _) = fake_on("another host", Duration::ZERO, far).await;
        let (module, loaded) = runner.load(&path, Vec::new(), Vec::new()).await;
        loaded.unwrap();
        let ran = module.run("test", Duration::from_secs(1)).await.unwrap();
        assert_eq!(ran.stdout, b"ran");
    }

    fn eval(module: u32, by_test: bool) -> FromRunner {
        FromRunner::Eval {
            eval: 0,
            module,
            by_test,
            source: "export fn run() {}".to_owned(),
            fuel: 1,
        }
    }

    #[tokio::test]
    async fn an_eval_that_outlasts_its_test_leaves_the_next_tests_clock_alone() {
        let (_package, path) = package();
        let mut first = true;
        // The second test, and whether the first one's program is reported:
        // the compile may end before or after `wado` sends that test.
        let mut second = None;
        let mut reported = false;
        let far = Far::Answers(Box::new(move |message| match message {
            // Out of time as it called `eval`.
            ToRunner::Run { test, module, .. } if first => {
                first = false;
                vec![eval(module, true), printed(test, "first")]
            }
            ToRunner::Run { test, .. } if reported => vec![printed(test, "second")],
            ToRunner::Run { test, .. } => {
                second = Some(test);
                Vec::new()
            }
            ToRunner::Evaluated {
                answer: EvalAnswer::Run { program, .. },
                ..
            } => {
                reported = true;
                let report = FromRunner::EvalRan {
                    program,
                    outcome: None,
                };
                let ran = second.map(|test| printed(test, "second"));
                [report].into_iter().chain(ran).collect()
            }
            message => loads(message),
        }));
        let (runner, _) = fake(Duration::ZERO, far).await;
        let (module, loaded) = runner.load(&path, Vec::new(), Vec::new()).await;
        loaded.unwrap();
        for printed in ["first", "second"] {
            let ran = module.run("test", Duration::from_secs(60)).await.unwrap();
            assert_eq!(String::from_utf8(ran.stdout).unwrap(), printed);
        }
    }

    #[tokio::test]
    async fn no_test_starts_while_a_program_of_the_last_one_runs() {
        let (_package, path) = package();
        let mut first = None;
        let mut running = None;
        let far = Far::Answers(Box::new(move |message| match message {
            ToRunner::Run { test, module, .. } if first.is_none() => {
                first = Some(test);
                vec![eval(module, false)]
            }
            // The test returns, and its worker's program runs until `wado`
            // next beats.
            ToRunner::Evaluated {
                answer: EvalAnswer::Run { program, .. },
                ..
            } => {
                // Paused only here, since the compile before it takes real time.
                time::pause();
                running = Some(program);
                vec![printed(first.expect("a test ran"), "first")]
            }
            ToRunner::Alive => running
                .take()
                .map(|program| FromRunner::EvalRan {
                    program,
                    outcome: Some(exited(0)),
                })
                .into_iter()
                .collect(),
            ToRunner::Run { test, .. } => {
                assert_eq!(running, None, "the device is taken");
                vec![printed(test, "second")]
            }
            message => loads(message),
        }));
        let (runner, stopped) = fake(Duration::ZERO, far).await;
        let (module, loaded) = runner.load(&path, Vec::new(), Vec::new()).await;
        loaded.unwrap();
        for printed in ["first", "second"] {
            let ran = module.run("test", Duration::from_secs(60)).await.unwrap();
            assert_eq!(String::from_utf8(ran.stdout).unwrap(), printed);
        }
        assert!(!stopped.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn a_program_that_never_ends_misses_its_own_deadline_not_the_tests() {
        let (_package, path) = package();
        // Paused only here, since the compile before it takes real time.
        let far = evaluates(|| {
            time::pause();
            None
        });
        let (runner, stopped) = fake(Duration::ZERO, far).await;
        let (module, loaded) = runner.load(&path, Vec::new(), Vec::new()).await;
        loaded.unwrap();
        let ran = module.run("test", Duration::from_secs(1)).await;
        assert_eq!(
            ran.unwrap_err(),
            "the runner was stopped: an eval did not end within 300s"
        );
        assert!(stopped.load(Ordering::SeqCst));
    }

    #[tokio::test(start_paused = true)]
    async fn a_runner_gone_silent_fails_what_waits_on_it_and_is_stopped() {
        let (runner, stopped) = fake(Duration::ZERO, Far::Silent).await;
        let (_module, loaded) = runner.load("a_test.wado", Vec::new(), Vec::new()).await;
        assert_eq!(
            loaded.unwrap_err(),
            "the runner went silent: nothing arrived for 15s"
        );
        assert!(stopped.load(Ordering::SeqCst));
    }

    #[tokio::test(start_paused = true)]
    async fn a_test_the_runner_never_reports_times_out_and_stops_the_runner() {
        let (runner, stopped) = fake(Duration::ZERO, Far::Answers(Box::new(loads))).await;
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
        let deaf_to_requests = Far::Answers(Box::new(|_| Vec::new()));
        let (runner, stopped) = fake(Duration::ZERO, deaf_to_requests).await;
        let (_module, loaded) = runner.load("a_test.wado", Vec::new(), Vec::new()).await;
        assert_eq!(
            loaded.unwrap_err(),
            "the runner was stopped: a load did not end within 300s"
        );
        assert!(stopped.load(Ordering::SeqCst));
    }

    #[tokio::test(start_paused = true)]
    async fn a_load_the_runner_never_reads_misses_its_deadline() {
        let (runner, stopped) = fake(Duration::ZERO, Far::Deaf).await;
        let (_module, loaded) = time::timeout(
            LOAD_WITHIN * 2,
            runner.load("a_test.wado", vec![0; 1 << 20], Vec::new()),
        )
        .await
        .expect("a load's deadline covers its sending");
        assert_eq!(
            loaded.unwrap_err(),
            "the runner was stopped: a load did not end within 300s"
        );
        assert!(stopped.load(Ordering::SeqCst));
    }

    #[tokio::test(start_paused = true)]
    async fn a_runner_setting_up_is_waited_on_past_its_hello() {
        let setup = HELLO_WITHIN + LOAD_WITHIN;
        let (runner, stopped) = fake(setup, Far::Answers(Box::new(loads))).await;
        let (_module, loaded) = runner.load("a_test.wado", Vec::new(), Vec::new()).await;
        loaded.unwrap();
        assert!(!stopped.load(Ordering::SeqCst));
    }
}
