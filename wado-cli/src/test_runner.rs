//! `wado test --on <command>`: the runner `<command>` starts, the far end of
//! `wado_host::test_protocol`, which loads each component and runs each test,
//! while `wado` compiles, judges and answers each `core:eval`.

use std::collections::BTreeMap;
use std::process::Stdio;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::oneshot;
use wado_host::eval_program::eval_host::Host as _;
use wado_host::options::{CliExit, OptLevel, RuntimeKnobs};
use wado_host::sync::lock;
use wado_host::test_protocol::{
    FLAG, FromRunner, Interface, RanTest, ToRunner, VERSION, receive, send,
};
use wado_host::test_serve::ServeOptions;
use wado_manifest::DevDependencies;

use crate::eval_host::{Caller, EvalHost, EvalSession};

/// A runner running a run's tests.
pub(crate) struct Runner {
    wire: Arc<Wire>,
    next_module: AtomicU32,
    next_test: AtomicU32,
    /// Ends the runner with the run.
    _child: Child,
}

/// `wado`'s side of the pipe: what it writes, and each load and test waiting
/// on the runner's answer.
struct Wire {
    to: tokio::sync::Mutex<ChildStdin>,
    loads: Mutex<BTreeMap<u32, oneshot::Sender<Result<Interface, String>>>>,
    runs: Mutex<BTreeMap<u32, oneshot::Sender<Result<RanTest, String>>>>,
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
}

/// What a module or a test that waited on a runner that exited gets.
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
            .args(ServeOptions::args(opt_level, knobs))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| CliExit::error(format!("--on {command}: {e}")))?;
        let mut from = child.stdout.take().expect("stdout is piped");
        let wire = Arc::new(Wire {
            to: tokio::sync::Mutex::new(child.stdin.take().expect("stdin is piped")),
            loads: Mutex::default(),
            runs: Mutex::default(),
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
            Some(_) | None => {
                return Err(CliExit::error(format!(
                    "--on {command}: the runner did not answer with Hello"
                )));
            }
        }
        tokio::spawn(read(from, Arc::clone(&wire), eval_host));
        Ok(Self {
            wire,
            next_module: AtomicU32::new(0),
            next_test: AtomicU32::new(0),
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
        let module = self.next_module.fetch_add(1, Ordering::Relaxed);
        let (answer, answered) = oneshot::channel();
        lock(&self.wire.loads).insert(module, answer);
        lock(&self.wire.paths).insert(module, path.to_string());
        self.wire
            .send(&ToRunner::Load {
                module,
                path: path.to_string(),
                wasm,
                grants,
            })
            .await;
        let loaded = answered.await.unwrap_or_else(|_| Err(EXITED.to_string()));
        let module = RemoteModule {
            runner: Arc::clone(self),
            module,
        };
        (module, loaded)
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
        let test = self.runner.next_test.fetch_add(1, Ordering::Relaxed);
        let (answer, answered) = oneshot::channel();
        lock(&wire.runs).insert(test, answer);
        wire.send(&ToRunner::Run {
            test,
            module: self.module,
            export: export.to_string(),
            timeout_ms: u64::try_from(timeout.as_millis()).expect("a timeout fits in u64 ms"),
        })
        .await;
        answered.await.unwrap_or_else(|_| Err(EXITED.to_string()))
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
/// each `eval` to `eval_host`. Closing drops every waiter, which then fails.
async fn read(
    mut from: impl tokio::io::AsyncRead + Unpin,
    wire: Arc<Wire>,
    eval_host: Arc<EvalHost>,
) {
    // A runner that breaks the protocol is ended as one that exited.
    while let Ok(Some(message)) = receive(&mut from).await {
        match message {
            FromRunner::Loaded { module, loaded } => {
                if let Some(answer) = lock(&wire.loads).remove(&module) {
                    let _ = answer.send(loaded);
                }
            }
            FromRunner::Ran { test, ran } => {
                if let Some(answer) = lock(&wire.runs).remove(&test) {
                    let _ = answer.send(ran);
                }
            }
            FromRunner::Eval {
                eval,
                module,
                source,
                fuel,
            } => {
                let path = lock(&wire.paths)
                    .get(&module)
                    .cloned()
                    .expect("a runner evaluates only for a module it holds");
                let wire = Arc::clone(&wire);
                let mut session = EvalSession::for_program(
                    Arc::clone(&eval_host),
                    Caller::of_entry(path, DevDependencies::Imported),
                );
                tokio::spawn(async move {
                    let outcome = session.run(source, fuel).await;
                    wire.send(&ToRunner::Evaluated { eval, outcome }).await;
                });
            }
            FromRunner::Hello { .. } => break,
        }
    }
    lock(&wire.loads).clear();
    lock(&wire.runs).clear();
}
