//! `wado test --on <command>`: the runner `<command>` starts, the far end of
//! `wado_host::test_protocol`, which loads each component and runs each test,
//! while `wado` compiles, judges and answers each `core:eval`.

use std::collections::BTreeMap;
use std::io;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex as AsyncMutex;
use tokio::task::{JoinHandle, JoinSet};
use wado_host::eval_program::eval_host::Host as _;
use wado_host::options::{CliExit, LogLevel, OptLevel, RuntimeKnobs};
use wado_host::sync::{joined, lock, next_joined};
use wado_host::test_protocol::{
    FLAG, FromRunner, Interface, Pending, RanTest, ToRunner, VERSION, receive, send,
};
use wado_host::test_serve::ServeOptions;
use wado_manifest::DevDependencies;

use crate::eval_host::{Caller, EvalHost, EvalSession};

/// A runner running a run's tests.
pub(crate) struct Runner {
    wire: Arc<Wire>,
    /// The task reading what the runner sends, until the first waiter it
    /// failed joins it.
    reader: AsyncMutex<Option<JoinHandle<()>>>,
    /// Ends the runner with the run.
    _child: Child,
}

/// `wado`'s side of the pipe: what it writes, and each load and test waiting
/// on the runner's answer.
struct Wire {
    to: AsyncMutex<ChildStdin>,
    loads: Pending<Result<Interface, String>>,
    runs: Pending<Result<RanTest, String>>,
    /// The file each loaded module was compiled from, which its `eval` calls
    /// are made for.
    paths: Mutex<BTreeMap<u32, String>>,
}

impl Wire {
    /// Send `message`. A runner that is gone fails what waits on it instead,
    /// once its stdout closes.
    async fn send(&self, message: &ToRunner) {
        let _ = send(&mut *self.to.lock().await, message).await;
    }

    /// Nothing more will come from the runner, for `reason`.
    fn close(&self, reason: &str) {
        self.loads.close(reason);
        self.runs.close(reason);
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
        let mut from = child.stdout.take().expect("stdout is piped");
        let wire = Arc::new(Wire {
            to: AsyncMutex::new(child.stdin.take().expect("stdin is piped")),
            loads: Pending::default(),
            runs: Pending::default(),
            paths: Mutex::default(),
        });
        wire.send(&ToRunner::Hello {
            version: VERSION.to_string(),
        })
        .await;
        let hello = receive(&mut from).await.map_err(|e| {
            CliExit::error(format!("--on {command}: reading the runner's Hello: {e}"))
        })?;
        match hello {
            Some(FromRunner::Hello { version }) if version == VERSION => {}
            Some(FromRunner::Hello { version }) => {
                return Err(CliExit::error(format!(
                    "--on {command}: the runner is Wado {version}, and this wado {VERSION}"
                )));
            }
            Some(FromRunner::Loaded { .. } | FromRunner::Eval { .. } | FromRunner::Ran { .. })
            | None => {
                return Err(CliExit::error(format!(
                    "--on {command}: the runner did not answer with Hello"
                )));
            }
        }
        let reader = tokio::spawn(read(from, Arc::clone(&wire), eval_host));
        Ok(Self {
            wire,
            reader: AsyncMutex::new(Some(reader)),
            _child: child,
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
        let (module, answered) = self.wire.loads.wait();
        lock(&self.wire.paths).insert(module, path.to_string());
        self.wire
            .send(&ToRunner::Load {
                module,
                path: path.to_string(),
                wasm,
                grants,
            })
            .await;
        let loaded = self.answer(answered.await).await;
        let module = RemoteModule {
            runner: Arc::clone(self),
            module,
        };
        (module, loaded)
    }

    /// What the runner answered. Where it can no longer answer, why: a panic
    /// that ended the reading continues here first, ending the run.
    async fn answer<T>(&self, answered: Result<Result<T, String>, String>) -> Result<T, String> {
        if answered.is_err()
            && let Some(reader) = self.reader.lock().await.take()
        {
            joined(reader.await);
        }
        answered.and_then(|answer| answer)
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
        let wire = &self.runner.wire;
        let (test, answered) = wire.runs.wait();
        wire.send(&ToRunner::Run {
            test,
            module: self.module,
            export: export.to_string(),
            timeout_ms: u64::try_from(timeout.as_millis()).expect("a timeout fits in u64 ms"),
        })
        .await;
        self.runner.answer(answered.await).await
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
async fn read(from: ChildStdout, wire: Arc<Wire>, eval_host: Arc<EvalHost>) {
    let _closing = (wire.loads.closing(EXITED), wire.runs.closing(EXITED));
    // Joined here, so a panic answering an `eval` ends the run.
    let mut evals = JoinSet::new();
    // Kept across an `eval` ending, which would otherwise drop a message
    // half read.
    let mut receiving = Box::pin(next_message(from));
    loop {
        let (from, message) = tokio::select! {
            received = &mut receiving => received,
            () = next_joined(&mut evals) => continue,
        };
        receiving = Box::pin(next_message(from));
        match message {
            Ok(Some(message)) => {
                if let Err(broken) = route(message, &wire, &eval_host, &mut evals) {
                    wire.close(&format!("the runner broke the protocol: {broken}"));
                    break;
                }
            }
            Ok(None) => break,
            Err(e) => {
                wire.close(&format!("the runner broke the protocol: {e}"));
                break;
            }
        }
    }
    wire.close(EXITED);
    // What answers an `eval` the runner no longer waits on still ends, and
    // its panic still ends the run.
    while !evals.is_empty() {
        next_joined(&mut evals).await;
    }
}

/// The next message on `from`, and `from` to read the one after.
async fn next_message(mut from: ChildStdout) -> (ChildStdout, io::Result<Option<FromRunner>>) {
    let message = receive(&mut from).await;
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
        FromRunner::Loaded { module, loaded } => wire.loads.answer(module, loaded),
        FromRunner::Ran { test, ran } => wire.runs.answer(test, ran),
        FromRunner::Eval {
            eval,
            module,
            source,
            fuel,
        } => {
            let Some(path) = lock(&wire.paths).get(&module).cloned() else {
                return Err(broken(format!("an eval for module {module}, not loaded")));
            };
            let wire = Arc::clone(wire);
            let mut session = EvalSession::for_program(
                Arc::clone(eval_host),
                Caller::of_entry(path, DevDependencies::Imported),
            );
            evals.spawn(async move {
                let outcome = session.run(source, fuel).await;
                wire.send(&ToRunner::Evaluated { eval, outcome }).await;
            });
            true
        }
        FromRunner::Hello { .. } => return Err(broken("a second Hello".to_owned())),
    };
    if answered {
        Ok(())
    } else {
        Err(broken("an answer to nothing sent".to_owned()))
    }
}

fn broken(what: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what)
}
