//! `wado test --on <command>`: the runner `<command>` starts, the far end of
//! `wado_host::test_protocol`, which loads each component and runs each test
//! and each program a test evaluates, while `wado` compiles, judges and caches.
//!
//! A [`Runner`] outlives the process that serves it. Each process is a
//! [`Session`], which `wado` gives up once it can no longer be trusted to
//! answer. The next load or test starts another.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::future::BoxFuture;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::process::{Child, Command};
use tokio::sync::{Mutex as AsyncMutex, MutexGuard, RwLock, watch};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::{self, Instant};
use wado_host::eval_program::Outcome;
use wado_host::options::{CliExit, LogLevel, OptLevel, RuntimeKnobs};
use wado_host::sync::{joined, lock, next_joined};
use wado_host::test_protocol::{
    EVAL_WITHIN, EvalAnswer, FLAG, FileGrants, FromRunner, HELLO_WITHIN, Interface, LOAD_WITHIN,
    Pending, RUN_GRACE, RanTest, SETUP_WITHIN, SILENCE, ToRunner, VERSION, broken, heartbeat,
    receive_within, send,
};
use wado_host::test_run::{EPOCH_INTERVAL, Ended, TestClock};
use wado_host::test_serve::ServeOptions;
use wado_manifest::DevDependencies;

use crate::eval_host::{Caller, EvalHost, Prepared};

type Reader = Box<dyn AsyncRead + Send + Unpin>;
type Writer = Box<dyn AsyncWrite + Send + Unpin>;

/// Starts the runner's process: a session with it once it is set up, or why it
/// did not start.
type Start = Box<dyn Fn() -> BoxFuture<'static, Result<Session, String>> + Send + Sync>;

/// The runner of a run's tests.
pub(crate) struct Runner {
    start: Start,
    /// Held across each load and each test, so the runner has one request at
    /// a time to answer and each deadline counts from its send.
    turn: AsyncMutex<Latest>,
}

/// What the runner's last start came to.
enum Latest {
    Started(Arc<Session>),
    /// It did not start again, for this reason, and is not tried any more.
    Failed(String),
}

/// The turn to hand the runner a load or a test.
struct Turn<'a> {
    session: Arc<Session>,
    _held: MutexGuard<'a, Latest>,
}

/// One process of the runner.
struct Session {
    wire: Arc<Wire>,
    /// The task reading what the runner sends, until what waits for its end
    /// joins it.
    reader: AsyncMutex<Option<JoinHandle<()>>>,
}

/// The operating system's hold on a runner.
trait Process: Send + Sync {
    /// Kill it. One that has exited already is ended.
    fn kill(&self);
    fn has_exited(&self) -> bool;
}

impl Process for Mutex<Child> {
    fn kill(&self) {
        drop(lock(self).start_kill());
    }

    fn has_exited(&self) -> bool {
        // An error says that no such child is left to wait for.
        !matches!(lock(self).try_wait(), Ok(None))
    }
}

/// `wado`'s side of the pipe: what it writes, and each load, test and
/// evaluated program waiting on the runner's answer.
struct Wire {
    /// Dropped once `wado` gives the runner up, so a runner that the kill does
    /// not reach, behind a wrapper, reads the end of its input.
    to: AsyncMutex<Option<Writer>>,
    /// Why `wado` gave the runner up, which ends every wait on it.
    given_up: watch::Sender<Option<String>>,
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
    process: Box<dyn Process>,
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
                .wait_for(Option::is_some)
                .await
                .expect("the wire holds the sender"),
        );
    }

    /// End the runner, which can no longer be trusted to answer, for `reason`:
    /// end every wait, fail what waits on it, stop it and close its input. The
    /// first reason given stands.
    fn give_up(self: &Arc<Self>, reason: &str) {
        // Ahead of the answers it fails, whose waiters hand on the turn.
        self.given_up.send_if_modified(|given_up| {
            let first = given_up.is_none();
            given_up.get_or_insert_with(|| reason.to_owned());
            first
        });
        self.loads.close(reason);
        self.runs.close(reason);
        self.programs.close(reason);
        self.process.kill();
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

/// How long `wado` waits for a runner it killed to exit, and so to let go of
/// its device, before it starts the runner again.
const EXIT_WITHIN: Duration = Duration::from_secs(10);

/// How often `wado` looks whether a runner it killed has exited.
const EXIT_POLL: Duration = Duration::from_millis(10);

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
        let mut words = command.split_whitespace().map(OsString::from);
        let program = words
            .next()
            .ok_or_else(|| CliExit::error("--on needs a command"))?;
        let args: Vec<OsString> = words
            .chain([FLAG.into()])
            .chain(ServeOptions::args(opt_level, log_level, knobs))
            .collect();
        let start: Start = Box::new(move || {
            let mut command = Command::new(&program);
            command.args(&args);
            Box::pin(Session::start(command, Arc::clone(&eval_host)))
        });
        Self::started_by(start)
            .await
            .map_err(|e| CliExit::error(format!("--on {command}: {e}")))
    }

    /// The runner `start` starts, now and each time it is given up.
    async fn started_by(start: Start) -> Result<Self, String> {
        let session = start().await?;
        Ok(Self {
            start,
            turn: AsyncMutex::new(Latest::Started(Arc::new(session))),
        })
    }

    /// The turn to hand the runner a load or a test, once every program an
    /// earlier test left running has ended. Each has a deadline of its own, so
    /// this waits no longer than that. A program still compiling is not waited
    /// for: the test's stores had dropped by its `Ran`, so the runner does not
    /// run it. A runner given up by then is started again.
    ///
    /// # Errors
    ///
    /// Why the runner did not start again.
    async fn take_turn(&self) -> Result<Turn<'_>, String> {
        let mut latest = self.turn.lock().await;
        let session = match &*latest {
            Latest::Started(session) => Arc::clone(session),
            Latest::Failed(reason) => return Err(reason.clone()),
        };
        drop(session.wire.evaluating.write().await);
        let given_up = session.wire.given_up.borrow().clone();
        let Some(reason) = given_up else {
            return Ok(Turn {
                session,
                _held: latest,
            });
        };
        let started = async {
            session.ended().await?;
            eprintln!("warning: {reason}; starting the runner again");
            (self.start)().await
        };
        match started.await {
            Ok(session) => {
                let session = Arc::new(session);
                *latest = Latest::Started(Arc::clone(&session));
                Ok(Turn {
                    session,
                    _held: latest,
                })
            }
            Err(e) => {
                let reason = format!("{reason}, and the runner did not start again: {e}");
                *latest = Latest::Failed(reason.clone());
                Err(reason)
            }
        }
    }

    /// Load `wasm`, compiled from `path`, for tests granted `grants`: the
    /// module and its interface.
    ///
    /// # Errors
    ///
    /// Why it did not load.
    pub(crate) async fn load(
        self: &Arc<Self>,
        path: &str,
        wasm: Arc<[u8]>,
        grants: FileGrants,
    ) -> Result<(RemoteModule, Interface), String> {
        let turn = self.take_turn().await?;
        let module = RemoteModule {
            runner: Arc::clone(self),
            path: path.to_owned(),
            wasm,
            grants,
            held: Mutex::new(None),
        };
        let (_, interface) = module.load_on(&turn.session).await?;
        Ok((module, interface))
    }
}

impl Session {
    /// A session with the runner `command` starts.
    async fn start(mut command: Command, eval_host: Arc<EvalHost>) -> Result<Self, String> {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| e.to_string())?;
        let from = child.stdout.take().expect("stdout is piped");
        let to = child.stdin.take().expect("stdin is piped");
        let process = Box::new(Mutex::new(child));
        Self::over(Box::new(from), Box::new(to), process, eval_host).await
    }

    /// The session with `process`, at the far end of `from` and `to`, once it
    /// has answered `Hello` as this version of Wado and set up its host.
    async fn over(
        mut from: Reader,
        to: Writer,
        process: Box<dyn Process>,
        eval_host: Arc<EvalHost>,
    ) -> Result<Self, String> {
        let wire = Arc::new(Wire {
            to: AsyncMutex::new(Some(to)),
            given_up: watch::Sender::new(None),
            loads: Pending::default(),
            runs: Pending::default(),
            programs: Pending::default(),
            evaluating: RwLock::default(),
            stopped: Mutex::default(),
            paths: Mutex::default(),
            running: Mutex::default(),
            process,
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
        let mut session = Self {
            wire,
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
        let reader = tokio::spawn(read(from, Arc::clone(&session.wire), programs));
        *session.reader.get_mut() = Some(reader);
        Ok(session)
    }

    /// Join the task reading what the runner sends, which has nothing more to
    /// read. A panic that ended it continues here, ending the run.
    async fn join_reader(&self) {
        if let Some(reader) = self.reader.lock().await.take() {
            joined(reader.await);
        }
    }

    /// Once the runner, given up, has exited and let go of its device, and each
    /// program `wado` was compiling for it is done.
    ///
    /// # Errors
    ///
    /// The process did not exit `EXIT_WITHIN`, so it may still hold the device.
    async fn ended(&self) -> Result<(), String> {
        self.join_reader().await;
        let mut every = time::interval(EXIT_POLL);
        let exited = async {
            while !self.wire.process.has_exited() {
                every.tick().await;
            }
        };
        time::timeout(EXIT_WITHIN, exited)
            .await
            .map_err(|_| format!("its process did not exit within {}s", EXIT_WITHIN.as_secs()))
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
        if answered.is_err() {
            self.join_reader().await;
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

impl Drop for Session {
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
    path: String,
    /// Kept to load it again on a runner started again.
    wasm: Arc<[u8]>,
    grants: FileGrants,
    held: Mutex<Option<Held>>,
}

/// The session that last loaded a module, and the module's number there.
struct Held {
    session: Arc<Session>,
    module: u32,
}

impl RemoteModule {
    /// Load the module on `session`, whose turn the caller holds: its number
    /// there and its interface, or why it did not load.
    async fn load_on(&self, session: &Arc<Session>) -> Result<(u32, Interface), String> {
        let wire = &session.wire;
        let (module, answered) = wire.loads.wait();
        lock(&wire.paths).insert(module, self.path.clone());
        let clock = TestClock::new(Instant::now());
        let load = ToRunner::Load {
            module,
            path: self.path.clone(),
            wasm: self.wasm.to_vec(),
            grants: self.grants.clone(),
        };
        let asked = session.ask(&load, answered, &clock, LOAD_WITHIN, "a load");
        let loaded = match asked.await {
            Answered::Answer(loaded) => loaded,
            Answered::Missed(reason) => Err(reason),
        };
        match loaded {
            Ok(interface) => {
                *lock(&self.held) = Some(Held {
                    session: Arc::clone(session),
                    module,
                });
                Ok((module, interface))
            }
            Err(reason) => {
                lock(&wire.paths).remove(&module);
                Err(reason)
            }
        }
    }

    /// The module's number on `session`, where that is the one that last loaded
    /// it.
    fn held_by(&self, session: &Arc<Session>) -> Option<u32> {
        lock(&self.held)
            .as_ref()
            .filter(|held| Arc::ptr_eq(&held.session, session))
            .map(|held| held.module)
    }

    /// Run the test function `export`, failing it once its own time passes
    /// `timeout`: how it went, or why it could not start.
    pub(crate) async fn run(&self, export: &str, timeout: Duration) -> Result<RanTest, String> {
        let turn = self.runner.take_turn().await?;
        let session = &turn.session;
        let module = match self.held_by(session) {
            Some(module) => module,
            None => self.load_on(session).await?.0,
        };
        let wire = &session.wire;
        let (test, answered) = wire.runs.wait();
        let clock = Arc::new(TestClock::new(Instant::now()));
        *lock(&wire.running) = Some(Arc::clone(&clock));
        let run = ToRunner::Run {
            test,
            module,
            export: export.to_string(),
            timeout_ms: u64::try_from(timeout.as_millis()).expect("a timeout fits in u64 ms"),
        };
        let answered = session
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
        let Some(Held { session, module }) = lock(&self.held).take() else {
            return;
        };
        let wire = Arc::clone(&session.wire);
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
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use tempfile::{TempDir, tempdir};
    use tokio::io::{DuplexStream, duplex};
    use tokio::sync::mpsc;
    use tokio::time::{self, Instant};
    use wado_host::eval_program::{Outcome, Ran, Status};
    use wado_host::sync::lock;
    use wado_host::test_protocol::{
        EvalAnswer, FileGrants, FromRunner, HEARTBEAT, HELLO_WITHIN, Interface, LOAD_WITHIN,
        RanTest, SILENCE, ToRunner, VERSION, receive, receive_within, send,
    };
    use wado_host::test_run::Ended;

    use super::{Process, RemoteModule, Runner, Session, Start};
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
        /// Beats, loads, and exits once it is handed a test.
        Exits,
    }

    /// The process of a fake runner, which takes [`EXIT_TAKES`] to exit once
    /// killed, and never exits while `stuck`, as in a driver's call. Killing it
    /// does not end the far end, as it does not end a runner behind a wrapper.
    #[derive(Default)]
    struct FakeProcess {
        killed: Mutex<Option<Instant>>,
        stuck: AtomicBool,
    }

    const EXIT_TAKES: Duration = Duration::from_secs(1);

    impl FakeProcess {
        fn was_killed(&self) -> bool {
            lock(&self.killed).is_some()
        }
    }

    impl Process for Arc<FakeProcess> {
        fn kill(&self) {
            lock(&self.killed).get_or_insert_with(Instant::now);
        }

        fn has_exited(&self) -> bool {
            !self.stuck.load(Ordering::SeqCst)
                && lock(&self.killed).is_some_and(|killed| killed.elapsed() >= EXIT_TAKES)
        }
    }

    /// A runner whose one far end beats through a `setup` of that long and then
    /// does as `far` says: the runner, and the far end's process.
    async fn fake(setup: Duration, far: Far) -> (Arc<Runner>, Arc<FakeProcess>) {
        fake_on("a host", setup, far).await
    }

    /// [`fake`], on the host it names `host`.
    async fn fake_on(
        host: &'static str,
        setup: Duration,
        far: Far,
    ) -> (Arc<Runner>, Arc<FakeProcess>) {
        let (runner, processes) = fakes(host, vec![(setup, far)]).await;
        let process = lock(&processes)[0].clone();
        (runner, process)
    }

    /// A runner whose starts give one of `fars` each, in order, and fail after
    /// the last: the runner, and the process of each start.
    async fn fakes(
        host: &'static str,
        fars: Vec<(Duration, Far)>,
    ) -> (Arc<Runner>, Arc<Mutex<Vec<Arc<FakeProcess>>>>) {
        let fars = Mutex::new(fars.into_iter());
        let processes = Arc::new(Mutex::new(Vec::<Arc<FakeProcess>>::new()));
        let start: Start = {
            let processes = Arc::clone(&processes);
            Box::new(move || {
                let mut processes = lock(&processes);
                assert!(
                    processes.iter().all(Process::has_exited),
                    "the device is taken"
                );
                let Some((setup, far)) = lock(&fars).next() else {
                    return Box::pin(async { Err("no such runner".to_owned()) });
                };
                let process = Arc::new(FakeProcess::default());
                processes.push(Arc::clone(&process));
                Box::pin(session(host, setup, far, process))
            })
        };
        let runner = Runner::started_by(start).await.unwrap();
        (Arc::new(runner), processes)
    }

    /// A session with `process` over a pipe, whose far end answers `Hello`,
    /// beats through a `setup` of that long, says it is `Ready`, and then does
    /// as `far` says, until its input ends or goes silent.
    async fn session(
        host: &'static str,
        setup: Duration,
        far: Far,
        process: Arc<FakeProcess>,
    ) -> Result<Session, String> {
        let (to_runner, mut runner_in) = duplex(1 << 16);
        let (mut runner_out, from_runner) = duplex(1 << 16);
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
        let eval_host = Arc::new(EvalHost::for_programs(&CompileKnobs::default()));
        Session::over(
            Box::new(from_runner),
            Box::new(to_runner),
            Box::new(process),
            eval_host,
        )
        .await
    }

    async fn load(runner: &Arc<Runner>, path: &str) -> Result<RemoteModule, String> {
        let loaded = runner
            .load(path, Arc::default(), FileGrants::default())
            .await;
        loaded.map(|(module, _)| module)
    }

    /// What the test `module` runs prints.
    async fn prints(module: &RemoteModule, timeout: Duration) -> String {
        let ran = module.run("test", timeout).await.unwrap();
        String::from_utf8(ran.stdout).unwrap()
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
            Far::Exits => {
                while let Ok(Some(message)) = receive_within(&mut from, SILENCE).await {
                    if matches!(message, ToRunner::Run { .. }) {
                        return;
                    }
                    for answer in loads(message) {
                        answers.send(answer).unwrap();
                    }
                }
                return;
            }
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
        let module = load(&runner, &path).await.unwrap();
        for printed in ["ran", "ran", "cached"] {
            assert_eq!(prints(&module, Duration::from_secs(1)).await, printed);
        }

        let far = evaluates(|| Some(exited(0)));
        let (runner, _) = fake_on("another host", Duration::ZERO, far).await;
        let module = load(&runner, &path).await.unwrap();
        assert_eq!(prints(&module, Duration::from_secs(1)).await, "ran");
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
        let module = load(&runner, &path).await.unwrap();
        for printed in ["first", "second"] {
            assert_eq!(prints(&module, Duration::from_secs(60)).await, printed);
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
        let (runner, process) = fake(Duration::ZERO, far).await;
        let module = load(&runner, &path).await.unwrap();
        for printed in ["first", "second"] {
            assert_eq!(prints(&module, Duration::from_secs(60)).await, printed);
        }
        assert!(!process.was_killed());
    }

    #[tokio::test]
    async fn a_program_that_never_ends_misses_its_own_deadline_not_the_tests() {
        let (_package, path) = package();
        // Paused only here, since the compile before it takes real time.
        let far = evaluates(|| {
            time::pause();
            None
        });
        let (runner, process) = fake(Duration::ZERO, far).await;
        let module = load(&runner, &path).await.unwrap();
        let ran = module.run("test", Duration::from_secs(1)).await;
        assert_eq!(
            ran.unwrap_err(),
            "the runner was stopped: an eval did not end within 300s"
        );
        assert!(process.was_killed());
    }

    #[tokio::test(start_paused = true)]
    async fn a_runner_gone_silent_fails_what_waits_on_it_and_is_stopped() {
        let (runner, process) = fake(Duration::ZERO, Far::Silent).await;
        let loaded = load(&runner, "a_test.wado").await;
        assert_eq!(
            loaded.err().unwrap(),
            "the runner went silent: nothing arrived for 15s"
        );
        assert!(process.was_killed());
    }

    /// Loads, and runs a test of a module it loaded, which prints `stdout`.
    fn runs(stdout: &'static str) -> Far {
        let mut held = Vec::new();
        Far::Answers(Box::new(move |message| match message {
            ToRunner::Run { test, module, .. } => {
                assert!(held.contains(&module), "the module is not loaded");
                vec![printed(test, stdout)]
            }
            message => {
                if let ToRunner::Load { module, .. } = message {
                    held.push(module);
                }
                loads(message)
            }
        }))
    }

    #[tokio::test(start_paused = true)]
    async fn the_tests_after_one_that_blocks_the_runner_run_on_it_started_again() {
        let blocked = Far::Answers(Box::new(loads));
        let fars = vec![(Duration::ZERO, blocked), (Duration::ZERO, runs("ran"))];
        let (runner, processes) = fakes("a host", fars).await;
        // The number the second module has on each session differs.
        let _first = load(&runner, "a_test.wado").await.unwrap();
        let module = load(&runner, "b_test.wado").await.unwrap();
        let ran = module.run("test", Duration::from_secs(1)).await.unwrap();
        assert!(matches!(ran.ended, Ended::TimedOut), "{:?}", ran.ended);
        for _ in 0..2 {
            assert_eq!(prints(&module, Duration::from_secs(1)).await, "ran");
        }
        load(&runner, "c_test.wado").await.unwrap();
        let killed: Vec<bool> = lock(&processes).iter().map(|p| p.was_killed()).collect();
        assert_eq!(killed, [true, false]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_test_the_runner_exits_under_fails_and_the_next_runs() {
        let fars = vec![(Duration::ZERO, Far::Exits), (Duration::ZERO, runs("ran"))];
        let (runner, _) = fakes("a host", fars).await;
        let module = load(&runner, "a_test.wado").await.unwrap();
        let ran = module.run("test", Duration::from_secs(1)).await;
        assert_eq!(ran.unwrap_err(), "the runner exited");
        assert_eq!(prints(&module, Duration::from_secs(1)).await, "ran");
    }

    #[tokio::test(start_paused = true)]
    async fn a_module_that_does_not_load_again_is_loaded_for_its_next_test() {
        let Far::Answers(mut then) = runs("ran") else {
            unreachable!("`runs` answers");
        };
        let mut refused = false;
        let refuses_once = Far::Answers(Box::new(move |message| match message {
            ToRunner::Load { module, .. } if !refused => {
                refused = true;
                let loaded = Err("no room".to_owned());
                vec![FromRunner::Loaded { module, loaded }]
            }
            message => then(message),
        }));
        let fars = vec![(Duration::ZERO, Far::Exits), (Duration::ZERO, refuses_once)];
        let (runner, processes) = fakes("a host", fars).await;
        let module = load(&runner, "a_test.wado").await.unwrap();
        for why in ["the runner exited", "no room"] {
            let ran = module.run("test", Duration::from_secs(1)).await;
            assert_eq!(ran.unwrap_err(), why);
        }
        assert_eq!(prints(&module, Duration::from_secs(1)).await, "ran");
        assert_eq!(lock(&processes).len(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn a_runner_that_does_not_start_again_fails_everything_left() {
        let (runner, _) = fake(Duration::ZERO, Far::Exits).await;
        let module = load(&runner, "a_test.wado").await.unwrap();
        let ran = module.run("test", Duration::from_secs(1)).await;
        assert_eq!(ran.unwrap_err(), "the runner exited");
        let why = "the runner exited, and the runner did not start again: no such runner";
        for _ in 0..2 {
            let ran = module.run("test", Duration::from_secs(1)).await;
            assert_eq!(ran.unwrap_err(), why);
        }
        assert_eq!(load(&runner, "b_test.wado").await.err().unwrap(), why);
    }

    #[tokio::test(start_paused = true)]
    async fn a_runner_whose_process_never_exits_is_not_started_again() {
        let fars = vec![(Duration::ZERO, Far::Exits), (Duration::ZERO, runs("ran"))];
        let (runner, processes) = fakes("a host", fars).await;
        lock(&processes)[0].stuck.store(true, Ordering::SeqCst);
        let module = load(&runner, "a_test.wado").await.unwrap();
        let why = "the runner exited, and the runner did not start again: \
                   its process did not exit within 10s";
        for why in ["the runner exited", why, why] {
            let ran = module.run("test", Duration::from_secs(1)).await;
            assert_eq!(ran.unwrap_err(), why);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_runner_that_beats_is_waited_on() {
        let deaf_to_requests = Far::Answers(Box::new(|_| Vec::new()));
        let (runner, process) = fake(Duration::ZERO, deaf_to_requests).await;
        let loaded = load(&runner, "a_test.wado").await;
        assert_eq!(
            loaded.err().unwrap(),
            "the runner was stopped: a load did not end within 300s"
        );
        assert!(process.was_killed());
    }

    #[tokio::test(start_paused = true)]
    async fn a_load_the_runner_never_reads_misses_its_deadline() {
        let (runner, process) = fake(Duration::ZERO, Far::Deaf).await;
        let wasm = vec![0; 1 << 20].into();
        let loaded = time::timeout(
            LOAD_WITHIN * 2,
            runner.load("a_test.wado", wasm, FileGrants::default()),
        )
        .await
        .expect("a load's deadline covers its sending");
        assert_eq!(
            loaded.err().unwrap(),
            "the runner was stopped: a load did not end within 300s"
        );
        assert!(process.was_killed());
    }

    #[tokio::test(start_paused = true)]
    async fn a_runner_setting_up_is_waited_on_past_its_hello() {
        let setup = HELLO_WITHIN + LOAD_WITHIN;
        let (runner, process) = fake(setup, Far::Answers(Box::new(loads))).await;
        load(&runner, "a_test.wado").await.unwrap();
        assert!(!process.was_killed());
    }
}
