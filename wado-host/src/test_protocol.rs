//! What `wado test` and a runner say to each other when the runner runs the
//! tests: `wado` compiles each file and judges each test, and the runner loads
//! the component, runs each test export, and sends `core:eval` back to `wado`.
//!
//! Each message is a CBOR item behind its length, a big-endian `u32`, over the
//! runner's stdin and stdout. Both ends are one version of Wado: the runner
//! answers `Hello` with its own version and `wado` refuses any other, so a
//! message changes shape freely between versions.

use std::collections::BTreeMap;
use std::io;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::oneshot;
use wasmtime::Engine;
use wasmtime::component::Component;
use wasmtime_wasi::p2::pipe::MemoryOutputPipe;

use crate::eval_program::Outcome;
use crate::sync::lock;
use crate::test_host::FuelRegion;
use crate::test_run::{Ended, Ran};

/// The version both ends must share.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The flag that starts a runner as the far end of this protocol.
pub const FLAG: &str = "--test-protocol";

/// The most bytes one message may take: a component larger than this is not
/// one anybody tests.
const MAX_MESSAGE: u32 = 1 << 30;

/// What `wado` sends a runner.
#[derive(Debug, Serialize, Deserialize)]
pub enum ToRunner {
    Hello {
        version: String,
    },
    /// Load the component of the file at `path`, whose tests get `grants`, as
    /// `(host_path, guest_path)` pairs, and call it `module` from now on.
    Load {
        module: u32,
        path: String,
        #[serde(with = "serde_bytes")]
        wasm: Vec<u8>,
        grants: Vec<(String, String)>,
    },
    /// Run the test function `export` of `module`, failing it once its own
    /// time passes `timeout_ms`.
    Run {
        test: u32,
        module: u32,
        export: String,
        timeout_ms: u64,
    },
    /// `module` runs no more tests.
    Unload {
        module: u32,
    },
    /// What the `eval` the runner sent came to.
    Evaluated {
        eval: u32,
        outcome: Outcome,
    },
}

/// What a runner sends `wado`.
#[derive(Debug, Serialize, Deserialize)]
pub enum FromRunner {
    Hello {
        version: String,
    },
    /// The interface of the component `module` names, or why it did not load.
    Loaded {
        module: u32,
        loaded: Result<Interface, String>,
    },
    /// A test of `module` called `core:eval`'s `run`.
    Eval {
        eval: u32,
        module: u32,
        source: String,
        fuel: u64,
    },
    /// How `test` went, or why it could not start.
    Ran {
        test: u32,
        ran: Result<RanTest, String>,
    },
}

/// The names a component exports and imports.
#[derive(Debug, Serialize, Deserialize)]
pub struct Interface {
    pub exports: Vec<String>,
    pub imports: Vec<String>,
}

impl Interface {
    /// The interface of `component`, compiled on `engine`.
    #[must_use]
    pub fn of(component: &Component, engine: &Engine) -> Self {
        let ty = component.component_type();
        Self {
            exports: ty
                .exports(engine)
                .map(|(name, _)| name.to_string())
                .collect(),
            imports: ty
                .imports(engine)
                .map(|(name, _)| name.to_string())
                .collect(),
        }
    }
}

/// What running a test gave, as [`crate::test_run::Ran`] has it, with what the
/// test printed.
#[derive(Debug, Serialize, Deserialize)]
pub struct RanTest {
    pub ended: Ended,
    pub fuel: Option<u64>,
    pub fuel_regions: Vec<FuelRegion>,
    pub coverage: Option<BTreeMap<u32, i64>>,
    #[serde(with = "serde_bytes")]
    pub stdout: Vec<u8>,
    #[serde(with = "serde_bytes")]
    pub stderr: Vec<u8>,
    /// How long the test ran on its host, the wait to start left out.
    pub duration: Duration,
}

impl RanTest {
    /// What `ran` gave to a test that started at `start`, with what it wrote to
    /// `stdout` and `stderr`.
    #[must_use]
    pub fn new(
        ran: Ran,
        start: Instant,
        stdout: &MemoryOutputPipe,
        stderr: &MemoryOutputPipe,
    ) -> Self {
        Self {
            duration: start.elapsed(),
            ended: ran.ended,
            fuel: ran.fuel,
            fuel_regions: ran.fuel_regions,
            coverage: ran.coverage,
            stdout: stdout.contents().to_vec(),
            stderr: stderr.contents().to_vec(),
        }
    }
}

/// The requests one end waits on the other to answer, each by its number.
/// Once the other end is gone, every request waiting and every one made after
/// is answered with why.
pub struct Pending<T> {
    state: Mutex<PendingState<T>>,
}

struct PendingState<T> {
    next: u32,
    waiting: BTreeMap<u32, oneshot::Sender<T>>,
    /// Why nothing will answer, once the other end is gone.
    closed: Option<String>,
}

impl<T> Default for Pending<T> {
    fn default() -> Self {
        Self {
            state: Mutex::new(PendingState {
                next: 0,
                waiting: BTreeMap::new(),
                closed: None,
            }),
        }
    }
}

impl<T> Pending<T> {
    /// A new request: its number, and its answer, or why none will come.
    pub fn wait(&self) -> (u32, impl Future<Output = Result<T, String>> + '_) {
        let (answer, answered) = oneshot::channel();
        let mut state = lock(&self.state);
        let id = state.next;
        state.next += 1;
        if state.closed.is_none() {
            state.waiting.insert(id, answer);
        }
        drop(state);
        (id, async move {
            answered.await.map_err(|_| {
                lock(&self.state)
                    .closed
                    .clone()
                    .expect("only closing drops a request unanswered")
            })
        })
    }

    /// Answer request `id`: whether it was waiting. One whose waiter has gone
    /// still was.
    pub fn answer(&self, id: u32, value: T) -> bool {
        let Some(answer) = lock(&self.state).waiting.remove(&id) else {
            return false;
        };
        let _ = answer.send(value);
        true
    }

    /// The other end is gone, for `reason`: answer every request with it. The
    /// first reason given stands.
    pub fn close(&self, reason: &str) {
        let mut state = lock(&self.state);
        state.closed.get_or_insert_with(|| reason.to_owned());
        state.waiting.clear();
    }

    /// What closes these for `reason` once it drops, a panic's unwind
    /// included, unless they were closed for another before. The task reading
    /// the other end holds it, so no request outlives the reading.
    #[must_use]
    pub fn closing<'a>(&'a self, reason: &'a str) -> Closing<'a, T> {
        Closing {
            pending: self,
            reason,
        }
    }
}

/// See [`Pending::closing`].
pub struct Closing<'a, T> {
    pending: &'a Pending<T>,
    reason: &'a str,
}

impl<T> Drop for Closing<'_, T> {
    fn drop(&mut self) {
        self.pending.close(self.reason);
    }
}

/// The error of a peer that sent `what`, which the protocol never sends.
#[must_use]
pub fn broken(what: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what)
}

/// Send `message`.
///
/// # Errors
///
/// Returns the error writing it.
pub async fn send<W: AsyncWrite + Unpin, M: Serialize>(
    writer: &mut W,
    message: &M,
) -> io::Result<()> {
    let bytes = minicbor_serde::to_vec(message).expect("a message encodes to CBOR");
    let len = u32::try_from(bytes.len())
        .ok()
        .filter(|&len| len <= MAX_MESSAGE)
        .ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "a message too large to send")
        })?;
    writer.write_u32(len).await?;
    writer.write_all(&bytes).await?;
    writer.flush().await
}

/// The next message, or `None` where the other end closed between two.
///
/// # Errors
///
/// Returns the error reading it, or that it is not a message.
pub async fn receive<R: AsyncRead + Unpin, M: DeserializeOwned>(
    reader: &mut R,
) -> io::Result<Option<M>> {
    let len = match reader.read_u32().await {
        Ok(len) => len,
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    };
    if len > MAX_MESSAGE {
        return Err(broken(format!("a message of {len} bytes")));
    }
    let mut bytes = vec![0; len as usize];
    reader.read_exact(&mut bytes).await?;
    minicbor_serde::from_slice(&bytes)
        .map(Some)
        .map_err(|e| broken(e.to_string()))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::io::duplex;

    use super::{FromRunner, Pending, RanTest, ToRunner, receive, send};
    use crate::test_run::Ended;

    #[tokio::test]
    async fn a_message_arrives_as_it_was_sent() {
        let (mut near, mut far) = duplex(64);
        let sent = ToRunner::Load {
            module: 3,
            path: "a/b_test.wado".into(),
            wasm: vec![0, 97, 115, 109],
            grants: vec![(".".into(), ".".into())],
        };
        let sending = tokio::spawn(async move {
            send(&mut near, &sent).await.unwrap();
            send(
                &mut near,
                &FromRunner::Ran {
                    test: 1,
                    ran: Ok(RanTest {
                        ended: Ended::Returned(Err(())),
                        fuel: None,
                        fuel_regions: Vec::new(),
                        coverage: Some([(7, 2)].into()),
                        stdout: b"out".to_vec(),
                        stderr: Vec::new(),
                        duration: Duration::from_millis(5),
                    }),
                },
            )
            .await
            .unwrap();
        });
        let load: ToRunner = receive(&mut far).await.unwrap().unwrap();
        assert_eq!(
            format!("{load:?}"),
            r#"Load { module: 3, path: "a/b_test.wado", wasm: [0, 97, 115, 109], grants: [(".", ".")] }"#
        );
        let ran: FromRunner = receive(&mut far).await.unwrap().unwrap();
        assert_eq!(
            format!("{ran:?}"),
            "Ran { test: 1, ran: Ok(RanTest { ended: Returned(Err(())), fuel: None, \
             fuel_regions: [], coverage: Some({7: 2}), stdout: [111, 117, 116], stderr: [], \
             duration: 5ms }) }"
        );
        sending.await.unwrap();
        assert!(receive::<_, ToRunner>(&mut far).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn closing_answers_every_request_waiting_and_every_one_after() {
        let pending = Pending::<u32>::default();
        let (first, waiting) = pending.wait();
        let (second, answered) = pending.wait();
        assert!(pending.answer(second, 7));
        assert_eq!(answered.await, Ok(7));
        pending.close("gone");
        pending.close("later");
        let (third, after) = pending.wait();
        assert_eq!(waiting.await, Err("gone".to_owned()));
        assert_eq!(after.await, Err("gone".to_owned()));
        assert!(!pending.answer(first, 1));
        assert_eq!([first, second, third], [0, 1, 2]);
    }
}
