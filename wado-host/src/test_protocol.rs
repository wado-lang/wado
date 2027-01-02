//! What `wado test` and a runner say to each other when the runner runs the
//! tests: `wado` compiles each file and judges each test, and the runner loads
//! the component and runs each test export. A program a test evaluates goes
//! the same way: the runner sends the source, `wado` answers with the compiled
//! program, and the runner runs it on its own host and reports what it came
//! to, which `wado` may cache.
//!
//! Each message is a CBOR item behind its length, a big-endian `u32`, over the
//! runner's stdin and stdout. Both ends are one version of Wado: the runner
//! answers `Hello` with its own version and `wado` refuses any other, so a
//! message changes shape freely between versions.
//!
//! Neither end trusts the pipe to report the other gone: over a relay such as
//! `ssh`, a lost network delivers no end of file. Each end sends `Alive` every
//! [`HEARTBEAT`] and gives the other up after [`SILENCE`] without a message,
//! and each request it waits on has a deadline of its own, counted from its
//! send. A runner answers `Hello` before it sets up its host, which may fetch
//! a plugin, and says `Ready` once it has, so no deadline but
//! [`SETUP_WITHIN`] counts the setup. `wado` sends one load or test at a time,
//! and none while an evaluated program runs, so none waits in the runner's
//! queue while its deadline runs.

use std::collections::BTreeMap;
use std::io;
use std::pin::Pin;
use std::sync::Mutex;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::sync::oneshot;
use tokio::time;
use wasmtime::Engine;
use wasmtime::component::Component;
use wasmtime_wasi::p2::pipe::MemoryOutputPipe;

use crate::eval_program::Outcome;
use crate::net::NetGrant;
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

/// How often each end says it is still there.
pub const HEARTBEAT: Duration = Duration::from_secs(5);

/// How long an end hears nothing before it gives the other up.
pub const SILENCE: Duration = Duration::from_secs(15);

/// How long an end waits for the other's `Hello`.
pub const HELLO_WITHIN: Duration = Duration::from_secs(30);

/// How long `wado` waits for a runner to set up its host after `Hello`, which
/// may fetch what the host serves from, such as a PJRT plugin.
pub const SETUP_WITHIN: Duration = Duration::from_secs(600);

/// How long `wado` waits for a runner to load a component, which it compiles.
pub const LOAD_WITHIN: Duration = Duration::from_secs(300);

/// How long a runner waits for `wado` to compile an `eval` program, and then
/// how long `wado` waits for the runner to run it.
pub const EVAL_WITHIN: Duration = Duration::from_secs(300);

/// How long past a test's own timeout `wado` waits for the runner to report
/// it: the time the runner takes to stop the test and clean up after it.
pub const RUN_GRACE: Duration = Duration::from_secs(10);

/// What the tests of a file are granted.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileGrants {
    /// The directories preopened, as `(host_path, guest_path)` pairs.
    pub dirs: Vec<(String, String)>,
    pub net: NetGrant,
}

/// What `wado` sends a runner.
#[derive(Debug, Serialize, Deserialize)]
pub enum ToRunner {
    Hello {
        version: String,
    },
    /// `wado` is still there.
    Alive,
    /// Load the component of the file at `path`, whose tests get `grants`, and
    /// call it `module` from now on.
    Load {
        module: u32,
        path: String,
        #[serde(with = "serde_bytes")]
        wasm: Vec<u8>,
        grants: FileGrants,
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
    /// The answer to the `eval` the runner sent.
    Evaluated {
        eval: u32,
        answer: EvalAnswer,
    },
}

/// What a runner is to do about an `eval` it sent.
#[derive(Debug, Serialize, Deserialize)]
pub enum EvalAnswer {
    /// Give the test this outcome: the program did not compile, or what it
    /// came to is cached.
    Settled(Outcome),
    /// Run the program, and report it as `program` with `EvalRan`.
    Run {
        program: u32,
        #[serde(with = "serde_bytes")]
        wasm: Vec<u8>,
    },
}

/// What a runner sends `wado`.
#[derive(Debug, Serialize, Deserialize)]
pub enum FromRunner {
    Hello {
        version: String,
    },
    /// The runner is still there.
    Alive,
    /// The runner has set up its host, and takes requests from now on. `host`
    /// tells its build and its device from any other's, so an outcome cached
    /// for one host answers for no other.
    Ready {
        host: String,
    },
    /// The interface of the component `module` names, or why it did not load.
    Loaded {
        module: u32,
        loaded: Result<Interface, String>,
    },
    /// A test of `module` called `core:eval`'s `run`: the test itself where
    /// `by_test`, whose clock the call stops, and otherwise a worker it started.
    Eval {
        eval: u32,
        module: u32,
        by_test: bool,
        source: String,
        fuel: u64,
    },
    /// What `program` came to, maybe after the `Ran` of the test that evaluated
    /// it. `None` where it did not run, since its caller had ended.
    EvalRan {
        program: u32,
        outcome: Option<Outcome>,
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

/// [`receive`], failing with [`io::ErrorKind::TimedOut`] once no byte has
/// arrived for `within`. A message that takes longer, its bytes still coming,
/// is not silence.
///
/// # Errors
///
/// Returns what [`receive`] does, or that the other end went silent.
pub async fn receive_within<R: AsyncRead + Unpin, M: DeserializeOwned>(
    reader: &mut R,
    within: Duration,
) -> io::Result<Option<M>> {
    receive(&mut Silence {
        reader,
        within,
        quiet: Box::pin(time::sleep(within)),
    })
    .await
}

/// `reader`, failing a read once no byte has come for `within`.
struct Silence<'a, R> {
    reader: &'a mut R,
    within: Duration,
    /// Since the last byte.
    quiet: Pin<Box<time::Sleep>>,
}

impl<R: AsyncRead + Unpin> AsyncRead for Silence<'_, R> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = &mut *self;
        let before = buf.filled().len();
        match Pin::new(&mut *this.reader).poll_read(cx, buf) {
            Poll::Ready(read) => {
                if buf.filled().len() > before {
                    let until = time::Instant::now() + this.within;
                    this.quiet.as_mut().reset(until);
                }
                Poll::Ready(read)
            }
            Poll::Pending => this.quiet.as_mut().poll(cx).map(|()| {
                Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("nothing arrived for {}s", this.within.as_secs()),
                ))
            }),
        }
    }
}

/// When to send each `Alive`: every [`HEARTBEAT`] from now. Each end sends
/// it through its own send, which decides what a failed write means.
#[must_use]
pub fn heartbeat() -> time::Interval {
    time::interval_at(time::Instant::now() + HEARTBEAT, HEARTBEAT)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use std::io;

    use tokio::io::{AsyncWriteExt, duplex};
    use tokio::time;

    use super::{
        FileGrants, FromRunner, HEARTBEAT, Pending, RanTest, SILENCE, ToRunner, heartbeat, receive,
        receive_within, send,
    };
    use crate::net::NetGrant;
    use crate::test_run::Ended;

    #[tokio::test(start_paused = true)]
    async fn a_silent_end_is_given_up() {
        let (_near, mut far) = duplex(64);
        let error = receive_within::<_, ToRunner>(&mut far, SILENCE)
            .await
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    }

    #[tokio::test(start_paused = true)]
    async fn a_message_still_arriving_is_not_silence() {
        let (mut near, mut far) = duplex(1 << 16);
        let mut bytes = Vec::new();
        send(
            &mut bytes,
            &ToRunner::Load {
                module: 0,
                path: String::new(),
                wasm: vec![0; 64],
                grants: FileGrants::default(),
            },
        )
        .await
        .unwrap();
        let trickling = tokio::spawn(async move {
            for chunk in bytes.chunks(8) {
                near.write_all(chunk).await.unwrap();
                time::sleep(SILENCE / 2).await;
            }
        });
        let load = receive_within::<_, ToRunner>(&mut far, SILENCE)
            .await
            .unwrap();
        assert!(matches!(load, Some(ToRunner::Load { .. })));
        trickling.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn a_beating_end_is_not_given_up() {
        let (mut near, mut far) = duplex(64);
        let mut every = heartbeat();
        tokio::select! {
            () = async {
                loop {
                    every.tick().await;
                    send(&mut near, &ToRunner::Alive).await.unwrap();
                }
            } => {}
            () = async {
                for _ in 0..SILENCE.div_duration_f32(HEARTBEAT).ceil() as u32 * 3 {
                    let alive = receive_within::<_, ToRunner>(&mut far, SILENCE).await.unwrap();
                    assert!(matches!(alive, Some(ToRunner::Alive)));
                }
            } => {}
        }
    }

    #[tokio::test]
    async fn a_message_arrives_as_it_was_sent() {
        let (mut near, mut far) = duplex(64);
        let sent = ToRunner::Load {
            module: 3,
            path: "a/b_test.wado".into(),
            wasm: vec![0, 97, 115, 109],
            grants: FileGrants {
                dirs: vec![(".".into(), ".".into())],
                net: NetGrant::of(&["public", "[fd00::/8]:80"]).unwrap(),
            },
        };
        let sent_debug = format!("{sent:?}");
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
        assert_eq!(format!("{load:?}"), sent_debug);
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
