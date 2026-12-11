//! The host for `core:worker` and `core:message`: a worker is another instance
//! of the guest's component, in a store of its own on a thread of its own,
//! whose `core:worker/respond` export answers each request sent to its
//! responder.
//!
//! See WEP 2026-12-04 (Workers and Messages).

use std::any::Any;
use std::convert::Infallible;
use std::ops::Range;
use std::pin::{Pin, pin};
use std::sync::{Arc, OnceLock};
use std::task::{Context, Poll};

use anyhow::Result;
use futures::future::select;
use tokio::sync::{Semaphore, mpsc, oneshot, watch};
use wasmtime::component::{
    Access, Accessor, Component, Destination, HasData, Linker, Resource, ResourceTable,
    StreamProducer, StreamReader, StreamResult,
};
use wasmtime::{AsContextMut, Store, StoreContextMut, Trap, UpdateDeadline};

use crate::guest::{Guest, GuestState, new_store};
use crate::streams::read_capacity;
use crate::sync::spawn_detached;

wasmtime::component::bindgen!({
    inline: "package wado:worker-host; world workers {
        import core:worker/worker@0.1.0;
        export core:worker/respond@0.1.0;
    }",
    path: "../wado-compiler/lib/core/worker",
    world: "wado:worker-host/workers",
    require_store_data_send: true,
    imports: {
        "core:worker/worker.spawn": store | trappable,
        "core:message/types.[method]shared-bytes.read-via-stream": store | trappable,
        default: trappable,
    },
    exports: { default: async | store },
    with: {
        "core:message/types.shared-bytes": SharedBytes,
        "core:message/types.responder": Responder,
    },
});

use self::core::message::types::{self, Message, RequestError};
use self::core::worker::worker::{self, SpawnError};

/// The name a component exports `respond` under.
const RESPOND: &str = "core:worker/respond@0.1.0";

/// The name a component imports `core:worker/worker` under.
const WORKER: &str = "core:worker/worker@0.1.0";

/// A store's state, as a host that starts workers holds it. A worker runs on
/// the linker of the store that starts it, so it reaches every import that
/// store does.
pub trait WorkerState: Guest + Sized {
    /// The state of a worker this store starts: its grants, and a handle on
    /// whatever else the host's imports reach.
    fn for_worker(&mut self) -> Self;

    /// Hand what this store measured, such as a test's coverage, to the
    /// measure of its whole tree of workers. Called once, as the store ends.
    fn report(&mut self);
}

impl WorkerState for GuestState {
    fn for_worker(&mut self) -> Self {
        self.worker_state()
    }

    fn report(&mut self) {}
}

/// A buffer no one can write to, so each holder may share its bytes.
pub struct SharedBytes(Arc<[u8]>);

/// Where a guest sends the requests a worker answers. Dropping it ends the
/// worker: at once while the worker waits on the host, and once the request it
/// is running wasm for is answered, or where the engine ticks an epoch
/// (`wado test`'s and `wado serve`'s do), at the next tick.
pub struct Responder {
    jobs: mpsc::UnboundedSender<Job>,
    /// Never sent on: dropping it is the signal.
    _ended: watch::Sender<()>,
    /// Resolves once the worker's thread has finished, its store dropped.
    finished: oneshot::Receiver<Infallible>,
}

/// A message between stores: its bytes, and the buffers it carries.
struct Parcel {
    bytes: Vec<u8>,
    buffers: Vec<Arc<[u8]>>,
}

impl Parcel {
    /// Takes `message` out of the store whose table is `table`.
    fn take(table: &mut ResourceTable, message: Message) -> wasmtime::Result<Self> {
        let buffers = message
            .buffers
            .into_iter()
            .map(|buffer| Ok(table.delete(buffer)?.0))
            .collect::<wasmtime::Result<_>>()?;
        Ok(Self {
            bytes: message.bytes,
            buffers,
        })
    }

    /// Gives the message to the store whose table is `table`.
    fn give(self, table: &mut ResourceTable) -> wasmtime::Result<Message> {
        let buffers = self
            .buffers
            .into_iter()
            .map(|buffer| Ok(table.push(SharedBytes(buffer))?))
            .collect::<wasmtime::Result<_>>()?;
        Ok(Message {
            bytes: self.bytes,
            buffers,
        })
    }
}

/// One request, and where its answer goes.
struct Job {
    request: Parcel,
    answer: oneshot::Sender<Result<Parcel, RequestError>>,
}

/// What a guest's workers run: its component on its own linker, where it
/// exports `respond`.
struct Template<T: 'static> {
    respond: Option<WorkersPre<T>>,
    max_memory: Option<u64>,
}

/// A store's workers. A host that offers none leaves it empty, and `spawn`
/// answers why.
#[derive(Clone, Default)]
pub struct WorkersCtx {
    template: Option<Arc<dyn Any + Send + Sync>>,
    /// How many workers may run at once, over every store sharing it, where
    /// the host bounds them: a permit each, held while its thread runs.
    limit: Option<Arc<Semaphore>>,
    /// Held by every store of a tree [`WorkersCtx::joined`] started, so the
    /// tree has ended once none holds it. Never sent on.
    _tree: Option<mpsc::Sender<Infallible>>,
}

/// Resolves once every store of a tree has dropped.
pub struct TreeEnded(mpsc::Receiver<Infallible>);

impl TreeEnded {
    /// Waits for every store of the tree to drop, the workers' included. A
    /// worker ends at the drop of the store that started it, whatever it was
    /// doing, so this waits no longer than a host call that blocks its thread.
    pub async fn wait(mut self) {
        if let Some(never) = self.0.recv().await {
            match never {}
        }
    }
}

impl WorkersCtx {
    /// These workers, for a store the returned [`TreeEnded`] waits on, along
    /// with every worker under it.
    #[must_use]
    pub fn joined(self) -> (Self, TreeEnded) {
        let (tree, ended) = mpsc::channel(1);
        (
            Self {
                _tree: Some(tree),
                ..self
            },
            TreeEnded(ended),
        )
    }

    /// Workers running `component` on `linker`, the one the program itself is
    /// instantiated on, each memory growing to `max_memory` bytes at most. A
    /// component that does not import `core:worker/worker` starts none, so it
    /// gets the empty one.
    ///
    /// # Errors
    ///
    /// Fails when the component's imports cannot be linked for a worker.
    pub fn new<T: WorkerState>(
        linker: &Linker<T>,
        component: &Component,
        max_memory: Option<u64>,
    ) -> Result<Self> {
        let imports_worker = component
            .component_type()
            .imports(component.engine())
            .any(|(name, _)| name == WORKER);
        if !imports_worker {
            return Ok(Self::default());
        }
        let respond = if component.get_export_index(None, RESPOND).is_some() {
            Some(WorkersPre::new(linker.instantiate_pre(component)?)?)
        } else {
            None
        };
        Ok(Self {
            template: Some(Arc::new(Template {
                respond,
                max_memory,
            })),
            limit: None,
            _tree: None,
        })
    }

    /// These workers, at most `workers` of them running at once over every
    /// store this is offered to. `spawn` answers `resource-exhausted` past it.
    #[must_use]
    pub fn limited(self, workers: usize) -> Self {
        Self {
            limit: Some(Arc::new(Semaphore::new(workers))),
            ..self
        }
    }
}

/// A store's handle on `core:worker` and `core:message`.
pub struct WorkerView<'a> {
    pub ctx: &'a mut WorkersCtx,
    pub table: &'a mut ResourceTable,
}

struct WorkerHost;

impl HasData for WorkerHost {
    type Data<'a> = WorkerView<'a>;
}

impl types::Host for WorkerView<'_> {}

impl types::HostSharedBytes for WorkerView<'_> {
    fn new(&mut self, bytes: Vec<u8>) -> wasmtime::Result<Resource<SharedBytes>> {
        Ok(self.table.push(SharedBytes(bytes.into()))?)
    }

    fn len(&mut self, buffer: Resource<SharedBytes>) -> wasmtime::Result<u64> {
        Ok(self.table.get(&buffer)?.0.len() as u64)
    }

    fn read(
        &mut self,
        buffer: Resource<SharedBytes>,
        offset: u64,
        len: u64,
    ) -> wasmtime::Result<Vec<u8>> {
        let bytes = &self.table.get(&buffer)?.0;
        Ok(bytes[within(bytes, offset, len)?].to_vec())
    }

    fn drop(&mut self, buffer: Resource<SharedBytes>) -> wasmtime::Result<()> {
        self.table.delete(buffer)?;
        Ok(())
    }
}

/// The `len` bytes of `bytes` from `offset`, which a read traps past the end of.
fn within(bytes: &[u8], offset: u64, len: u64) -> wasmtime::Result<Range<usize>> {
    let range = usize::try_from(offset)
        .ok()
        .zip(usize::try_from(len).ok())
        .and_then(|(start, len)| Some(start..start.checked_add(len)?))
        .filter(|range| range.end <= bytes.len());
    let Some(range) = range else {
        wasmtime::bail!(
            "read of {len} bytes at {offset} passes the end of a {}-byte buffer",
            bytes.len()
        );
    };
    Ok(range)
}

impl<U: WorkerState> types::HostSharedBytesWithStore<U> for WorkerHost {
    fn read_via_stream(
        mut store: Access<'_, U, Self>,
        buffer: Resource<SharedBytes>,
        offset: u64,
        len: u64,
    ) -> wasmtime::Result<StreamReader<u8>> {
        let bytes = Arc::clone(&store.get().table.get(&buffer)?.0);
        let range = within(&bytes, offset, len)?;
        StreamReader::new(&mut store, BytesStream { bytes, range })
    }
}

/// A range of a buffer as a `stream<u8>`, written into each read's own buffer.
struct BytesStream {
    bytes: Arc<[u8]>,
    /// What is left to write.
    range: Range<usize>,
}

impl<D> StreamProducer<D> for BytesStream {
    type Item = u8;
    type Buffer = Option<u8>;

    fn poll_produce<'a>(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        mut store: StoreContextMut<'a, D>,
        dst: Destination<'a, u8, Option<u8>>,
        _: bool,
    ) -> Poll<wasmtime::Result<StreamResult>> {
        let this = self.get_mut();
        if this.range.is_empty() {
            return Poll::Ready(Ok(StreamResult::Dropped));
        }
        let capacity = read_capacity(&dst, store.as_context_mut())?.min(this.range.len());
        if capacity == 0 {
            return Poll::Ready(Ok(StreamResult::Completed));
        }
        let mut direct = dst.as_direct(store, capacity);
        let into = direct.remaining()?;
        let written = into.len().min(this.range.len());
        let start = this.range.start;
        into[..written].copy_from_slice(&this.bytes[start..start + written]);
        direct.mark_written(written);
        this.range.start += written;
        Poll::Ready(Ok(if this.range.is_empty() {
            StreamResult::Dropped
        } else {
            StreamResult::Completed
        }))
    }
}

impl types::HostResponder for WorkerView<'_> {
    fn drop(&mut self, responder: Resource<Responder>) -> wasmtime::Result<()> {
        self.table.delete(responder)?;
        Ok(())
    }
}

impl<U: WorkerState> types::HostResponderWithStore<U> for WorkerHost {
    async fn request(
        store: &Accessor<U, Self>,
        responder: Resource<Responder>,
        message: Message,
    ) -> wasmtime::Result<Result<Message, RequestError>> {
        let (jobs, request) = store.with(|mut access| -> wasmtime::Result<_> {
            let view = access.get();
            let jobs = view.table.get(&responder)?.jobs.clone();
            Ok((jobs, Parcel::take(view.table, message)?))
        })?;
        let (answer, answered) = oneshot::channel();
        if jobs.send(Job { request, answer }).is_err() {
            return Ok(Err(RequestError::Closed));
        }
        let Ok(reply) = answered.await else {
            return Ok(Err(RequestError::Closed));
        };
        store.with(|mut access| {
            Ok(match reply {
                Ok(reply) => Ok(reply.give(access.get().table)?),
                Err(error) => Err(error),
            })
        })
    }

    async fn close(store: &Accessor<U, Self>, this: Resource<Responder>) -> wasmtime::Result<()> {
        let Responder { finished, .. } =
            store.with(|mut access| access.get().table.delete(this))?;
        // The rest of the responder dropped, so the worker is ending.
        if let Ok(never) = finished.await {
            match never {}
        }
        Ok(())
    }
}

impl worker::Host for WorkerView<'_> {
    fn available_parallelism(&mut self) -> wasmtime::Result<u32> {
        Ok(available_parallelism())
    }
}

/// How many workers run in parallel: what a guest's `available-parallelism`
/// answers, and what a host bounding its workers sizes the bound by.
pub fn available_parallelism() -> u32 {
    // Asked once: the guest is promised one answer, and the OS's changes with
    // the process's affinity.
    static PARALLELISM: OnceLock<u32> = OnceLock::new();
    *PARALLELISM.get_or_init(|| {
        // The OS may not say, and one core is the parallelism every host has.
        std::thread::available_parallelism().map_or(1, |n| {
            u32::try_from(n.get()).expect("a machine's core count fits in a u32")
        })
    })
}

impl<U: WorkerState> worker::HostWithStore<U> for WorkerHost {
    fn spawn(
        mut store: Access<'_, U, Self>,
        entry: u32,
    ) -> wasmtime::Result<Result<Resource<Responder>, SpawnError>> {
        let Some(template) = store.get().ctx.template.clone() else {
            return Ok(Err(SpawnError::Other(Some(
                "this host offers no workers".to_string(),
            ))));
        };
        let template = template
            .downcast::<Template<U>>()
            .expect("a store's workers run on its own linker");
        let Some(respond) = template.respond.clone() else {
            return Ok(Err(SpawnError::NoRespond));
        };
        let Ok(permit) = store
            .get()
            .ctx
            .limit
            .clone()
            .map(Semaphore::try_acquire_owned)
            .transpose()
        else {
            return Ok(Err(SpawnError::ResourceExhausted));
        };
        let state = store.data_mut().for_worker();
        let (jobs, received) = mpsc::unbounded_channel();
        let (ended, ending) = watch::channel(());
        let (finishing, finished) = oneshot::channel();
        let worker = Worker {
            respond,
            entry,
            max_memory: template.max_memory,
        };
        let serve = move || {
            worker.serve(state, received, ending);
            // The slot frees before `close` hears the worker finished, so a
            // spawn after `close` finds it free.
            drop(permit);
            drop(finishing);
        };
        if spawn_detached("wado-worker", serve).is_err() {
            return Ok(Err(SpawnError::ResourceExhausted));
        }
        Ok(Ok(store.get().table.push(Responder {
            jobs,
            _ended: ended,
            finished,
        })?))
    }
}

/// What one worker's thread runs.
struct Worker<T: 'static> {
    respond: WorkersPre<T>,
    /// Which of the component's entries `respond` runs.
    entry: u32,
    max_memory: Option<u64>,
}

impl<T: WorkerState> Worker<T> {
    /// Answers each request `jobs` receives, in order, until `ending` closes
    /// with its responder's drop. A trap answers the request it happened in
    /// with its reason, and every later one with `closed`.
    fn serve(self, state: T, jobs: mpsc::UnboundedReceiver<Job>, mut ending: watch::Receiver<()>) {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("a thread of its own can run a runtime");
        runtime.block_on(async move {
            let mut store = new_store(self.respond.engine(), state, self.max_memory);
            let ended = ending.clone();
            store.epoch_deadline_callback(move |_| {
                if ended.has_changed().is_err() {
                    return Err(Trap::Interrupt.into());
                }
                Ok(UpdateDeadline::Continue(1))
            });
            store.set_epoch_deadline(1);
            // A worker waiting on the host runs no wasm for an epoch to
            // interrupt. The end goes first: a host call that returns as the
            // responder drops resumes no guest code.
            select(
                pin!(ending.changed()),
                pin!(self.answer_each(&mut store, jobs)),
            )
            .await;
            store.data_mut().report();
        });
    }

    async fn answer_each(&self, store: &mut Store<T>, mut jobs: mpsc::UnboundedReceiver<Job>) {
        // The instance, or why the next request has no answer.
        let mut instance = self
            .respond
            .instantiate_async(&mut *store)
            .await
            .map_err(trapped);
        while let Some(job) = jobs.recv().await {
            // The guest stopped waiting before the worker got to it.
            if job.answer.is_closed() {
                continue;
            }
            let reply = match &instance {
                Ok(bindings) => answer(store, bindings, self.entry, job.request)
                    .await
                    .map_err(trapped),
                Err(why) => Err(why.clone()),
            };
            if reply.is_err() {
                instance = Err(RequestError::Closed);
            }
            // The guest may have stopped waiting while it ran.
            let _ = job.answer.send(reply);
        }
    }
}

/// What a request a trap ended answers.
fn trapped(error: wasmtime::Error) -> RequestError {
    RequestError::Trapped(format!("{error:#}"))
}

/// What `respond` answers `request` with, running `entry`.
async fn answer<T: WorkerState>(
    store: &mut Store<T>,
    bindings: &Workers,
    entry: u32,
    request: Parcel,
) -> wasmtime::Result<Parcel> {
    store
        .run_concurrent(async |accessor| {
            let message = accessor
                .with(|mut access| request.give(&mut access.data_mut().guest_mut().table))?;
            let reply = bindings
                .core_worker_respond()
                .call_respond(accessor, entry, message)
                .await?;
            accessor
                .with(|mut access| Parcel::take(&mut access.data_mut().guest_mut().table, reply))
        })
        .await?
}

/// Link `core:worker` and `core:message` into `linker`, reaching each store's
/// state through `view`.
///
/// # Errors
///
/// Returns an error if the linker already defines the interfaces.
pub fn add_to_linker<T: WorkerState>(
    linker: &mut Linker<T>,
    view: fn(&mut T) -> WorkerView<'_>,
) -> wasmtime::Result<()> {
    types::add_to_linker::<T, WorkerHost>(linker, view)?;
    worker::add_to_linker::<T, WorkerHost>(linker, view)
}
