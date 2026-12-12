# WEP: The Concurrency Surface, Rebuilt from the Component Model

## Context

Wado's concurrency surface grew one proposal at a time:
[Generic `AsyncCall<T>`](./wep-2026-04-22-subtask-generic.md),
[Async Canonical Options for Streams](./wep-2026-07-25-async-stream-canonical.md),
[Stream Copy Results](./wep-2026-08-30-stream-copy-result.md),
[Concurrent Stream Copies](./wep-2026-10-22-concurrent-stream-copies.md),
[Affine Types](./wep-2026-10-17-affine-types.md) and
[Extern Handles](./wep-2026-11-14-extern-handles.md). Each settled its own
question, and no one reviewed the whole. This WEP records the ground the
surface stands on, what the surface is today, and what is wrong with it, and
rebuilds the surface one decision at a time. The questions it ends with are
still open.

### What the Component Model provides

The source is `vendor/component-model/design/mvp/Concurrency.md` and
`CanonicalABI.md` at commit `585526a`. Wado supports what wasmtime implements,
so each item is also checked against the pinned wasmtime 51 and wasmparser
0.263.

#### Calls

A call to an `async func` import may block. "If the caller used the _async_
ABI, then control flow returns to Core WebAssembly, indicating that the call
"blocked" by returning the non-zero index of a new subtask." With the sync ABI,
"the caller immediately suspends", so the caller blocks itself.

A subtask moves through `STARTING`, `STARTED`, and one of three terminal states:
`RETURNED`, `CANCELLED_BEFORE_STARTED` and `CANCELLED_BEFORE_RETURNED`. "A
subtask in one of these terminal states is said to be **resolved**."
`subtask.drop` traps until the resolution has been delivered to the caller
(`trap_if(not self.resolve_delivered())`), not merely reached.

Cancellation is cooperative. "The caller may still receive a return value"
after it asks for one, since the subtask "may have already racily returned".

#### Exports

An `async` export returns by calling `task.return`, and "returning values by
calling `task.return` allows a task to continue executing even after it has
passed its initial results to the caller."

#### Streams and futures

"Futures and streams are, semantically, unidirectional unbuffered channels with
a dynamically-enforced session type describing the passing of exactly 1 or 0..N
values". A `stream` or `future` in a signature "always refers to the transfer of
unique ownership of the _readable end_". The writable end comes only from
`{stream,future}.new`.

A read or write is completion-based: it completes "only once one or more values
have been copied to or from the memory buffer passed in at the start of the
operation". A zero-length one may instead wait until the other end is ready, but
"there is _no_ guarantee that a subsequent non-zero-length
`stream.{read,write}` call will succeed without blocking."

A copy ends in one `CopyResult`: `COMPLETED`, `DROPPED` (the other end has
dropped) or `CANCELLED`, which "is only possible after _this_ end has performed a
`{stream,future}.{read,write}` followed by a `{stream,future}.cancel-{read,write}`".

The specification also has `{stream,future}.forward`. wasmtime 51 refuses both
(`bail!("unimplemented stream.forward")` in
`crates/environ/src/component/translate.rs`).

#### Waiting

"Subtasks are a kind of **waitable**", and so are "the readable and writable
ends of streams and futures", so "a single waitable set can uniformly wait on
all the kinds of heterogeneous I/O available in the Component Model". The set
is used through `waitable-set.new`, `waitable.join`, `waitable-set.wait`,
`waitable-set.poll` and `waitable-set.drop`. "A waitable can be associated
with at most one set and can contain at most one pending event", and delivering
the event clears it, so each is reported once. An event is `SUBTASK`,
`STREAM_READ`, `STREAM_WRITE`, `FUTURE_READ`, `FUTURE_WRITE` or
`TASK_CANCELLED`.

#### Threads

The `thread.*` built-ins (`thread.new-indirect`, `thread.suspend` and the rest)
let a component run several cooperative threads of its own. wasmparser gates
them behind `cm_threading`, which `wado-host/src/engine.rs` leaves off for no
recorded reason. A Wado program therefore runs one thread per export call, and
the only concurrency it has is calls and copies it starts and has not yet
waited for.

wasmtime 51 implements the cooperative family: `thread.index`,
`thread.new-indirect`, `thread.suspend`, `thread.yield`,
`thread.resume-later` and the `-then-resume` and `-then-promote` pairs are
translated (`crates/environ/src/component/translate.rs`), run
(`crates/wasmtime/src/runtime/component/concurrent.rs`), and tested under
`component_model_threading = true` (`tests/misc_testsuite/component-model/async/threading-and-yields.wast`,
`thread-wait-resume.wast`). Its documentation calls the support "_very_
incomplete". The parallel family, `thread.spawn-ref`, `thread.spawn-indirect`
and `thread.available-parallelism`, is refused as an "unsupported intrinsic".
`thread.new-indirect` hands the new thread one `i32` and takes its function
from a `funcref` table, so a GC language passes anything more through a table
of its own.

A blocking call stops one thread, not the component. When a thread calls with
the sync ABI and the callee blocks, "the caller immediately suspends with the
`$block` effect", and each such point "serves as a **cooperative yield point**
where the host may nondeterministically switch to another thread"
(`Concurrency.md` § Blocking). Code written synchronously therefore runs
concurrently once it runs on threads of its own.

A thread is not a waitable, but a future can stand for one. "If a `read` and
`write` for a single stream or future occur from within the same component and
the element type is a non-empty, non-number type, there is a trap", so a
`future` with no element type may be written by one thread and read by another
of the same component. wasmtime 51 enforces the same rule
(`allow_intra_component_read_write` in
`crates/wasmtime/src/runtime/component/concurrent/futures_and_streams.rs`).

#### What Wado enables

`wado-host/src/engine.rs` turns on `cm_async` (by default),
`cm_more_async_builtins` and `cm_async_stackful`. The second admits the
synchronous `stream.read`, `stream.write`, `future.read` and `future.write`,
and the asynchronous cancels. The third admits an async lift without a
callback.

Wado lifts a world export such as `wasi:cli/run` or `wasi:http/handler`
asynchronously and stackfully, and a library export synchronously
(`WorldExportPlan::sync_lift`). It lowers an `async func` import asynchronously
and every other import synchronously (`codegen/component.rs`).

### What Wado has today

#### Types

All of these live in `core:prelude` (`lib/core/prelude/async.wado`).

| Name                                       | What it is                                                      | Component Model counterpart                 |
| ------------------------------------------ | --------------------------------------------------------------- | ------------------------------------------- |
| `Future<T>`                                | a future's readable end                                         | `future<T>` readable end                    |
| `FutureWritable<T>`                        | a future's writable end                                         | `future<T>` writable end                    |
| `FutureReadCopy<T>`                        | a future read started and not waited for                        | `future.read` that blocked                  |
| `FutureWrite<T>`, `FutureWriteResult`      | what a future write did not deliver, and how it ended           | the result of `future.write`                |
| `Stream<T>`                                | a stream's readable end                                         | `stream<T>` readable end                    |
| `StreamWritable<T>`                        | a stream's writable end                                         | `stream<T>` writable end                    |
| `StartedRead<T>`, `StartedWrite<T>`        | a copy as a handler answers it, holding no end                  | `stream.read` / `stream.write` that blocked |
| `ReadCopy<T>`, `WriteCopy<T>`              | a copy as a program starts it, holding the end                  | `stream.read` / `stream.write` that blocked |
| `StreamChunk<T>`, `StreamWrite<T>`         | what a read copy moved, and what a write copy did not deliver   | the copy's count and result                 |
| `ReadInto`                                 | where a read copy lands: fresh memory, or memory `core:*` lends | the read's buffer                           |
| `CopyResult`                               | how a copy ended                                                | `CopyResult`                                |
| `Subtask`                                  | the raw subtask handle                                          | subtask                                     |
| `AsyncCall<T>`                             | an async import call in flight, with its result buffer          | subtask, plus the result's memory           |
| `CallState`                                | the state a call moved to                                       | `Subtask.State`                             |
| `Waitable`, `WaitOn`                       | what a set can hold, and how it learns the member is ready      | waitable                                    |
| `WaitableSet<W>`, `Ready<W>`, `ReadyEvent` | a set owning its members, and a member it hands back            | waitable set, event                         |
| `ErrorContext`                             | a debug message across components                               | `error-context`                             |

An `AsyncCall` may hold a JavaScript promise in place of a subtask, for an
`async` web import ([Extern Handles](./wep-2026-11-14-extern-handles.md)).

#### Declarations

- An operation for an `async func` import is declared
  `async fn op(…) -> AsyncCall<T>`. Its handler is a plain `fn op(…) -> T` that
  resumes with a `T` ([Async Operations](./spec-effects.md#async-operations)).
- An `export async fn` delivers its result with `task return`
  ([Async Exports](./spec-components.md#async-exports)).

#### The rules each piece follows

Every `resource` is an effect, and calling one of its operations, a method of
its own `impl` included, demands it. A drop is ambient
([Resources as Effects](./spec-effects.md#resources-as-effects)). A held effect
also holds the resources its operations mention, so `with Client` holds
`Subtask` through `Client::send`'s `AsyncCall`
([Implied Resources](./spec-effects.md#implied-resources)). "A resource its
signature mentions is not held"
([Resources a Function Holds](./spec-effects.md#resources-a-function-holds)).

What finishing each in-flight value demands, from a function handed the value
as a parameter and declaring no effect:

| Finishing                   | Declares                     | The base rules demand       |
| --------------------------- | ---------------------------- | --------------------------- |
| `AsyncCall::wait`           | `with Subtask`               | nothing                     |
| `AsyncCall::cancel`         | `with Subtask`               | nothing                     |
| `ReadCopy::finish`          | `with Stream`                | `Stream`, for `lift_copied` |
| `WriteCopy::finish`         | nothing                      | nothing                     |
| `FutureReadCopy::finish`    | `with Future`                | `Future`, for `lift_read`   |
| `WaitableSet::wait`, `poll` | `#[ambient(RawWaitableSet)]` | `RawWaitableSet`, waived    |

With `with Subtask` deleted from `wait` and `cancel`, the stdlib and a caller
handed an `AsyncCall` compiled and ran. With `with Stream` deleted from
`ReadCopy::finish`, the compile failed with "missing resource 'Stream' required
by 'lift_copied'". A caller handed a `FutureReadCopy` was refused for `Future`,
and one handed a `WriteCopy` compiled.

#### What the Component Model offers that Wado does not

Each of these is available under the features Wado enables, and the surface
hides or lacks it:

| The Component Model offers                                                 | Wado today                                                                                                                                           |
| -------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------- |
| A `SUBTASK` event for `STARTED`, which says the callee took the arguments  | `WaitableSet::wait` swallows it and keeps waiting (`take_reported`)                                                                                  |
| An asynchronous `subtask.cancel` and `{stream,future}.cancel-{read,write}` | Every cancel is synchronous (`builder.subtask_cancel(false)` in `codegen/component.rs`)                                                              |
| A `FUTURE_WRITE` event when a blocked future write completes               | A blocked write returns `FutureWriteResult::Pending` and cannot be waited on (`cm_future_write_result` in `core:rt`)                                 |
| A waitable that stays joined while copy after copy completes on it         | A member is one copy: each is inserted, handed back, and inserted again                                                                              |
| `waitable.join` moving one waitable to another set, or out of any, at will | A member leaves only when ready, or with every other member through `drain`                                                                          |
| `backpressure.inc` and `backpressure.dec`                                  | Not declared                                                                                                                                         |
| `context.get` and `context.set`, a task's own storage slots                | Not declared                                                                                                                                         |
| `thread.yield`                                                             | Not declared                                                                                                                                         |
| `task.cancel`, answering a caller's cancel                                 | Not declared. A stackful export never receives `TASK_CANCELLED` yet: the specification delivers it only to the callback ABI, which Wado does not use |

The cooperative `thread.*` family is one switch away: wasmtime 51 runs it once
`cm_threading` is on. `{stream,future}.forward` and the parallel `thread.spawn-*`
family are out of reach, since wasmtime 51 refuses them.

### What programs do with it

These are the patterns the repository's own code uses, outside the tests of
`core:prelude` and `core:rt` and the e2e fixtures. Each names where to read it.

#### Waiting on calls

- Call and wait at once: `….wait()` straight after the call. `core:fs` does it
  for every filesystem call, as do `package-loam`'s WebGPU backend, Gale's tools
  and Eddy's retry sleep. It is most of the waits in the repository.
- Start a call, feed the streams it reads, then wait: `core:http_client`'s
  `PendingRequest`. The host reads the request body only once the send has
  started, so the body and the trailers are written between `Client::send` and
  `wait`.
- Start several calls of one kind, then wait on each in the order they started:
  `package-loam/src/runtime/cpu_experts.wado` sends one request per worker and
  joins the answers in worker order. It keeps a `List<AsyncCall<…>>` and needs
  no set.

#### Waiting on several at once

- Race a value against a timer and keep the loser:
  `core:process`'s `Child::wait_timeout` races the child's exit, a future read,
  against `MonotonicClock::wait_for`. When the timer wins, `drain` hands the
  read back to be raced again later. It is the one place that mixes kinds, so
  it declares `affine variant Race` with `impl Waitable for Race;`.
- Drain several streams side by side until every one ends:
  `core:process`'s `capture` reads a child's stdout and stderr together, so a
  child filling one pipe never blocks. It restarts each read as its chunk
  arrives, and a variant `Pipe` tells the two apart.
  `LinearArray::read_streams_prefix` in `core:linear` reads N streams into
  memory it lends. Each member carries its stream's index and the lend flag
  beside the copy. The ends are borrowed, so it builds on `begin_read` and
  `StartedRead` and implements `Waitable` by hand, which only `core` may.

#### Streams and futures one at a time

- Read a stream to its end: `core:fs` and `core:cli`'s `read_stdin`
  (`read_to_end`, `read_to_end_bytes`).
- Read a stream a chunk at a time, waiting on each:
  `core:http_client`'s `BodyReader::next` calls `start_read(…).finish()` per
  chunk. Eddy's `snapshot.wado` reads one bounded chunk the same way. Neither
  waits on anything else meanwhile.
- Write a stream whole: `println` and its siblings (`write_all`,
  `write_raw_all`), and every server's response body.
- Read a future once, or drop it unread: `read_stdin` reads `done` after the
  stream; `println` drops the future `write_via_stream` returns without reading
  it.
- Write a future once: the trailers, in `core:http_client` and in every HTTP
  handler.

#### Exports

- Return early and keep working: every `wasi:http` handler (`example/http_server.wado`,
  `example/web-ssr/src/service.wado`) builds the response, delivers it with
  `task return`, then writes the body and the trailers.
- Implement an `async` export as a plain function: `core:worker`'s `respond`.

#### Handlers

- Answer an async operation: `example/http_mock.wado` answers `Client::send`
  with a `T`, and the caller's `wait` returns it at once.
- Answer a stream copy: `example/console_mock.wado`, and the tests of `core:fs`,
  `core:http_client`, Gale, Grog and Loam, answer `begin_read` or `begin_write`
  with `StartedRead::settled` or `StartedWrite::settled`.

#### Promises

- `package-web`'s members that return a `Promise<T>`, such as
  `scroll_into_view` and `request_fullscreen`, are waited on one at a time.
  Only `SurfaceDom`'s tests call them so far.

#### What no program outside the tests does

- Read a `Ready`'s `event`, or match a `ReadyEvent` or a `CallState`. Each set
  user reads only `member`.
- Call `WaitableSet::poll`.
- Cancel explicitly. Every cancel in the repository is a drop.
- Put an `AsyncCall` in a set on its own, or a promise-backed call in any set.

### What is wrong

#### Waiting is judged two ways

`WaitableSet::wait` performs its effect ambiently, since "waiting grants no
capability". `AsyncCall::wait` declares `Subtask`, since "waiting is something a
caller observes". Both quotes are from
[Affine Types](./wep-2026-10-17-affine-types.md), about the same act. Neither is
a consequence of the base rules: the first waives a demand they make, and the
second declares one they do not make.

Finishing a read demands its resource and finishing a write does not. That
follows from where the lift is written, a method of the readable end, and not
from anything waiting does.

#### A type error is a trap

`AsyncCall` implements `Waitable`, but its `wait_on` panics on a call a promise
settles. A set taking one compiles and traps when it runs.

#### Two drops for one copy

A `StartedRead` or `StartedWrite` dropped in flight waits for its copy. A
`ReadCopy` or `WriteCopy` dropped in flight cancels it. Both are public, and
which one a program holds decides whether a drop blocks.

#### States no program can see

`CallState` has `Starting` and `Started`, but a set hands back only a call that
resolved, and a call settled without the host is `Returned`. A program matching
on a `ReadyEvent::Call` handles two cases that never arrive.

#### Names that disagree

- `Future<T>` is a channel end. A reader expecting a future to be a pending
  result finds that in `AsyncCall<T>`.
- The writable ends are `FutureWritable` and `StreamWritable`, but the readable
  ends are `Future` and `Stream`, not `FutureReadable` and `StreamReadable`.
- A started future read is `FutureReadCopy`, and a started stream read is
  `ReadCopy`, with no `Stream` in front.
- `StreamWrite` is the result of a write, beside `StartedWrite` and
  `WriteCopy`, which are writes in flight. `FutureWrite` is likewise a result.
- `FutureWriteResult::Pending` names a state, not a pending value.

#### A declaration says one thing twice

`async fn op(…) -> AsyncCall<T>` marks the operation async twice. Its handler is
`fn op(…) -> T`, so the declaration and its handler disagree on the return
type.

### What the language can express

A design has to fit these, each checked by compiling a program:

- No value can stand in for every in-flight kind. A closure captures variables
  by reference and cannot carry an affine value out of the body that made it
  ("cannot return a reference into `slot`, which drops as the body returns"),
  and there are no existential types.
- A trait can. `affine trait P with _ { affine type Output; fn wait(self) -> Self::Output; }`
  lets each impl declare its own effects, and a wrapper applying a function to
  the result carries that function's effect row in its type.
- A pack cannot be mapped through a type. `[..P::Output]` and
  `[..AsyncCall<T>]` are parse errors, so a typed `join` over a tuple of calls
  cannot be written.
- Anonymous unions are proposed but not built
  ([Union Types](./wep-2026-11-28-union-types.md)), so a set of mixed kinds
  needs a declared `variant`.
- A promise cannot join a Component Model waitable set. A listener runs outside
  any Component Model task, where nothing can wait on a subtask at all.
- A handler answers only an operation of the resource it handles, so
  `begin_read` and `begin_write` stay public operations of the stream ends.
  Packages outside `core` implement them in their tests.

## Decision

The surface has two layers. The Component Model layer gives each built-in a
Wado form and adds nothing it does not need to: what the Component Model
traps, it traps. The library layer is written on that layer alone, and is where
anything the Component Model does not do lives: a set that owns its members, a copy that holds its end, a drop that cancels. A program may use
either, and a library of its own may take the library layer's place.

Both layers are `core:prelude`, each in files of its own, since the prelude's
own `println` and `read_stdin` are written on them. Each layer's types are
resources, the library's backed by a guest value
([Every Resource Can Be Backed by a Guest Value](./wep-2026-11-19-guest-backed-resources.md)),
so each of their methods is an operation as any other is: the base rules say
what it demands, and a handler answers it.

The prelude imports both layers into every program, the Component Model layer
included, as [Wasm in plain sight](./design-philosophy.md#wasm-in-plain-sight)
asks: a program reaches a built-in without first learning where it is kept.

The library layer's types are named for the expression that makes them: `async`
on a call evaluates to an `AsyncCall<T>`, on a stream read to an `AsyncRead<T>`,
on a stream write to an `AsyncWrite<T>`, on a future read or write to an
`AsyncFutureRead<T>` or `AsyncFutureWrite<T>`, and on a web member returning a
`Promise<T>` to an `AsyncPromise<T>`. The set that holds them is `AsyncSet<W>`.
The library's own ends are `Stream<T>`, `Sink<T>` and `Future<T>`, each holding
a Component Model end.

The Component Model layer's resources take the Component Model's names, with
each end named for its direction: `StreamReader<T>`, `StreamWriter<T>`,
`FutureReader<T>`, `FutureWriter<T>`, `Subtask`, `WaitableSet` and
`ErrorContext`. A `stream<T>` or `future<T>` in a WIT signature is a
`StreamReader<T>` or `FutureReader<T>`, since the boundary is this layer. A
name says which layer it belongs to.

- `Stream<T>` and `Sink<T>` are the pair the Rust `futures` crate names, and
  `Future<T>` is a value still to arrive, as the word reads everywhere else.
  Naming the Component Model's readable end `Future<T>`, as Wado did, made it
  read as a pending result ([Names that disagree](#names-that-disagree)).
- A future's writer needs no library type: it writes once and is consumed by
  the write, so it has no state for one to keep. The library uses
  `FutureWriter<T>` as it is.
- `ReadStream<T>` and `WriteStream<T>`, as Node and WHATWG name theirs, was the
  alternative. Beside `StreamReader<T>` it leaves the layer unreadable from the
  name. `core:log` calls its handlers sinks (`TextSink`, `JsonSink`), which are
  not `Sink<T>`.

### The Component Model layer

#### Every feature is reachable

A Wado program can reach every Component Model and WASI feature that wasmtime
implements. Higher-level libraries may sit on top, but none stands between a
program and a feature: the layer they build on is public.

Each of these follows from that:

- `wado-host/src/engine.rs` turns `cm_threading` on, and the cooperative
  `thread.*` built-ins get a surface.
- Every item in
  [What the Component Model offers that Wado does not](#what-the-component-model-offers-that-wado-does-not)
  gets a surface: the asynchronous cancels, the `STARTED` and `FUTURE_WRITE`
  events, `backpressure.inc` and `dec`, `context.get` and `set`, `thread.yield`
  and `task.cancel`.
- Joining a set is a relation between a waitable and a set, as the Component
  Model has it, not a move of the value into the set. A waitable stays joined
  across copies, moves to another set, or leaves one, at the program's choice,
  and a wait reports the event as the host delivered it. A set that owns its
  members, as today's `WaitableSet<W>` does, belongs to the library layer, as
  `AsyncSet<W>`. The Component Model layer's `WaitableSet` is what it waits
  through, so waiting demands a resource the base rules can name.
- `{stream,future}.forward` and the parallel `thread.spawn-*` family wait for
  wasmtime, which refuses them today.

#### Waiting demands what the base rules say

What waiting demands follows from the base rules alone
([Resources as Effects](./spec-effects.md#resources-as-effects),
[Implied Resources](./spec-effects.md#implied-resources),
[Resources a Function Holds](./spec-effects.md#resources-a-function-holds)). No
`#[ambient]` waives it, and the compiler treats no part of waiting specially.

Each of these follows from that:

- A waitable set is a Component Model handle, so it is a resource, and waiting
  through one demands it. `#[ambient(RawWaitableSet)]` on `WaitableSet::new`,
  `wait` and `poll` goes, and the resource can no longer be `internal`: a
  function that waits has to be able to name it, or to hold it by implication.
- A handle reaches the host only through an operation of its resource. The
  `builtin::waitable_*` and `builtin::subtask_*` calls in
  `lib/core/prelude/async.wado` take the handle as an `i32` and so escape the
  rule. `cm_await_copy` makes and waits on a set of its own that way, and
  `insert`, `drain`, `ready_cancel` and `AsyncCall`'s drop join and leave sets
  that way. Each becomes an operation of this layer on the resource whose
  handle it takes.
- An in-flight value's effects are then what finishing it performs: the set it
  waits through, and the operations of the handle it holds. A declaration says
  no more than that, so `AsyncCall::wait` keeps `with Subtask` only if its body
  calls a `Subtask` operation.
- A function that started the value holds what finishing it needs only where
  the value's type holds those resources, since that is what implication reads.
  `with MonotonicClock` already holds `Subtask` through the private `subtask`
  field of the `AsyncCall` that `MonotonicClock::wait_for` returns. A function
  handed the value declares the resources itself.
- An operation declared `async fn op(…) -> T` mentions, beside `T`, the value
  `async` evaluates to, since the declaration's `async` says the operation can
  be started. Implication reads both, so `with Client` holds what waiting on
  `async Client::send(…)` demands, as it did when the declaration returned
  `AsyncCall<T>`.

#### One operation per built-in

Each built-in is an operation of the resource whose handle it takes, named
`cm_` and the built-in's name within that resource: `stream.read` is
`StreamReader::cm_read`, `waitable-set.wait` is `WaitableSet::cm_wait`, and
`subtask.cancel` is `Subtask::cm_cancel`. `waitable.join` is `cm_join` on each
resource that can be waited on. Where the Component Model offers a synchronous
and an asynchronous form, each is an operation of its own, the second ending
`_async`, so the layer needs no `async` prefix. The prefix is the layer's only
addition to the language's surface: no namespace and no free function.

The prefix goes on every operation of the layer, so the name says the operation
traps where the Component Model does. Prefixing only where a name would meet a
library operation's was the alternative, and makes the rule depend on what the
library layer happens to declare.

The operations today's resources declare that are no built-in, `stream-lift`,
`future-lift`, `future-begin-read` and `stream-write-raw-all`, leave this
layer.

A built-in that takes no handle acts on the current task or thread:
`backpressure.inc` and `dec`, `context.get` and `set`, `task.cancel`, and
`thread.yield`, `thread.suspend` and `thread.index`. No resource is its
receiver, so it is no operation of this layer. Each is an operation of an
`interface` in `core:prelude`, whose default implementation calls the
built-in. Calling one demands its interface, as any operation does, and a
handler can stand in for it. A resource for the current task was the
alternative, and would add a resource whose only value is the implicit one.

`task.return` is no operation: `task return expr;` already reaches it. Its
canon takes the export's own result type, so one operation cannot be declared
for every export, and the statement is what tells the compiler which type to
lower.

An asynchronous cancel, `cm_cancel_async`, starts the cancel and returns. The
Component Model reports how it ended as the event of the call or copy it
cancels, so the program waits on that waitable as before, and the cancel is no
value in flight of its own.

#### An operation in flight is its handle and its buffer

An asynchronous operation of this layer returns what the Component Model hands
back and nothing more: the subtask's handle, or the handle of the end a copy
runs on, beside the buffer the result lands in. The buffer is the one addition,
since a result in linear memory has to be lifted into a Wado value once it
lands.

What the Component Model traps, this layer traps too. A second copy on an end
with one in flight (`trap_if(end.state != End.State.IDLE)` in
`CanonicalABI.md`), dropping an end mid-copy
(`trap_if(end.copying_or_cancelling())`), and dropping a subtask whose
resolution has not been delivered (`trap_if(not self.resolve_delivered())`)
each trap here as they do there.

The buffer is the one exception. It cannot be freed while the host may still
write into it, so dropping a value in flight cancels the call or copy and waits
for the cancel to settle, and only then frees the buffer.

### The library layer

The library layer is written on the Component Model layer alone.

#### A call waits unless `async` starts it

A call of an operation declared `async fn` waits for it and evaluates to its
result. Written after the prefix `async`, the call starts the operation and
evaluates to the operation in flight, which the program waits on later: alone,
one after another, or through a set. The prefix may be written
only before a call of an operation declared `async fn`; before any other call,
it is a compile error.

```text
let doc = Client::send(req)?;        // sends, waits, and is the response

let a = async Client::send(req1);    // both in flight at once
let b = async Client::send(req2);
let first = a.wait();
let second = b.wait();
```

- An operation is declared `async fn op(…) -> T`, and its handler is
  `fn op(…) -> T`, so the two agree on the result. The `async` in the
  declaration says the operation can be started, and the one at the call says
  it is.
- The operations declared `async fn` are those the Component Model offers in a
  synchronous and an asynchronous form: an `async func` import, a stream or
  future read or write. The prefix selects the asynchronous form, and the plain
  call the synchronous one. The stream and future copies become `async fn`
  operations of `Stream<T>`, `Sink<T>` and `Future<T>`, in place of today's `begin_read`,
  `begin_write`, `start_read` and `start_write`.
- An operation a handler answers takes the prefix as any other does. The
  handler resumes with its result, so the value in flight has already settled.
- An `export async fn` is not an operation, and takes no prefix. Its `async`
  selects the Component Model's async lift at the boundary, and its body runs
  on after `task return`, so starting it from Wado without waiting needs a
  thread of its own (Roadmap step 5).
- `async` is already a keyword, for `async fn`, so the prefix reserves no new
  word. `start` was the alternative, and is too common a name to reserve.

The plain form is the default because most calls are waited on at once:
`core:fs`, Loam's WebGPU backend, Gale's tools and Eddy's retry sleep each write
`.wait()` straight after the call today
([Waiting on calls](#waiting-on-calls)). The prefix marks the few places where
something happens between starting and waiting.

The two forms cost the same. Reading 256 MiB of stdin, every read blocked, and
a read started asynchronously and awaited through a set of its own
(`cm_await_copy`, five more built-ins a read) ran as fast as one lowered
synchronously; the time followed the number of reads.

Swift's `async let` is the nearest form: it starts a call at once, and the
program waits for it later. Zig's `io.async`, Kotlin's `async` and Java's
`StructuredTaskScope.fork` start work and hand back a value to wait on, as a
library call rather than a prefix.

#### A set owns what it waits on

The library's set is `AsyncSet<W>`, today's `WaitableSet<W>`: inserting a call or copy in
flight moves it into the set, and a wait hands back the member that settled,
its event already taken. What the member is, the program says by `W`, a
variant where the members are of several kinds or carry a meaning:

```text
variant Pipe { Out(AsyncRead<u8>), Err(AsyncRead<u8>) }

set.insert(Pipe::Out(async out.read(STREAM_CHUNK_BYTES)));
match set.wait() {
    Out(copy) => match copy.wait() {      // answers at once
        [Some(items), out] => set.insert(Pipe::Out(async out.read(…))),
        [None, _] => …,                   // stdout ended
    },
    Err(copy) => …,
}
```

- One place holds what is in flight: the set. A program keeping the values and
  a set keeping a tag for each would hold the same fact twice, and nothing
  checks that the two agree.
- The member carries the event the set took, so waiting on it answers at once
  rather than waiting for an event the Component Model will not deliver again.
- A copy settles once and comes back as a new value, so it leaves the set and
  is inserted again on each copy. That costs a `waitable.join` either way, and
  the measurement in
  [A call waits unless `async` starts it](#a-call-waits-unless-async-starts-it)
  found five more built-ins a read cost nothing measurable.

A set that borrows its members and reports a tag of the program's choosing was
the alternative, as epoll's `data` and io_uring's `user_data` are. It is the
Component Model's relation with a name attached, and leaves the program holding
the values and the set holding the tags. Their users complain of the two
drifting apart: an event arriving for a descriptor closed and reused. The
libraries built over them own what they wait on, as Tokio's `StreamMap<K, S>`,
`JoinSet` and `FuturesUnordered` and Swift's `TaskGroup` do. Each of the
repository's set users, `core:process`'s `wait_timeout` and `capture` and
`core:linear`'s `read_streams_prefix`, takes the member that settled and
inserts the next one, and none waits on one waitable across copies.

#### A copy in flight holds its end

A handler now answers a copy with its result
([A call waits unless `async` starts it](#a-call-waits-unless-async-starts-it)),
so no type is the handler's own: each layer has one copy in flight, whoever
answers it, in place of today's `StartedRead` and `ReadCopy` pairs.

The library's copy holds the end it runs on: starting it moves the end in. With
the end inside the copy, no program can start a second copy on it, so the
Component Model layer's trap for one cannot be reached. A borrowed end would
compile the second copy and trap when it ran, the kind of error
[A type error is a trap](#a-type-error-is-a-trap) describes.

`core:linear`'s `read_streams_prefix` borrows the ends it reads, and starts each
copy through `begin_read`. It either moves the ends into library copies, or
stays on the Component Model layer and keeps the trap.

#### A stream remembers that its other end is gone

A `Stream<T>` or `Sink<T>` records when a copy ends `DROPPED`, drops the
Component Model end it holds, and answers every later copy itself, so no copy
of the library reaches an end that would trap:

```text
while let Some(items) = stream.read(n) { … }   // None once the writer is gone
sink.write(items)?;                            // a WriteError once the reader is gone
```

- A read answers `Some` with the elements a copy moved, and `None` once the
  writer has dropped and every element has been read. A copy that moved
  elements before the writer dropped answers `Some` with them; the next read
  answers `None` without a copy.
- A write delivers every element it is handed, copy after copy, and answers
  `Result<(), WriteError<List<T>>>`. Once the reader has dropped, the error
  holds the elements it did not take; every later write answers the error with
  all it was handed, without a copy.
- `WriteError<V>` implements `Error`, so `?` carries it into a program's own
  error, and `into_inner` hands back what it holds, which may be affine. It is
  Rust's `std::sync::mpsc::SendError<T>`, named for the operation. A read's end
  is no error: an I/O read reaches its end as Rust's `read` answers `Ok(0)`, and
  a Component Model stream or future has no error channel of its own, carrying
  an error in its element type instead.
- `COMPLETED` and `CANCELLED` are not told apart: either way the elements moved
  arrive and the stream goes on, and the program that cancelled knows it did.
  What is lost is only whether the copy completed before the cancel took, which
  the Component Model layer still reports.
- A plain read or write borrows the `Stream<T>` or `Sink<T>`, and `async` moves
  it into the copy, which hands it back beside the answer when waited on
  ([A copy in flight holds its end](#a-copy-in-flight-holds-its-end)).
- The Component Model settles both directions alike (`StreamEnd.notify` in
  `CanonicalABI.md`), so a read and a write follow the same rule.

Today the program reads `result` and drops the end itself where it is not
`Completed`, as `core:http_client`'s `BodyReader::next` and `core:process`'s
`capture` do. A copy that handed the end back only while the stream went on,
`Open([items, end])` or `Closed(items)`, was the alternative. It keeps a
program from copying on an end that would trap by taking the end away, and the
program then threads the end through every match. The library's own ends need
no such care, since they hold the Component Model end and know when it is gone.

#### A future answers as a stream does

A `Future<T>` read answers `Option<T>`: `None` when the writer dropped without
writing. A `FutureWriter<T>` write answers `Result<(), WriteError<T>>`, the
error holding the value the reader did not take. Neither answers a count: a
future carries one value, so `Ok` and `Err` say whether it crossed, as a stream
read's `None` and a write's `WriteError` say how far a stream got.
`FutureWrite<T>` and `FutureWriteResult` go, and with them
`FutureWriteResult::Pending`: a write started with `async` is waited on as any
other operation is. A count per copy stays at the Component Model layer.

The outer `Option` says only that no value came, so it never mixes with the
value's own type: a `future<result<T, E>>` reads as `Option<Result<T, E>>`.

#### A drop may wait

A drop is ambient by the base rules, and `Drop::drop` is `#[ambient(_)]`, so
dropping one of the library's calls or copies in flight cancels it and waits for
the cancel to settle, demanding nothing. Cancellation is cooperative, so that
wait has no bound. The `StartedRead` drop that waited for the copy instead goes
with its type, and so does [Two drops for one copy](#two-drops-for-one-copy).

The alternatives were dearer. A drop that started an asynchronous cancel and
returned would leave the subtask and its buffer to be reclaimed later, since
`subtask.drop` traps until the resolution is delivered. Refusing an implicit
drop of an in-flight value would need a type that must be consumed, which Wado
does not have.

### A promise is a call of its own kind

A promise is an extern handle the host returns for work it waits on itself, so
it belongs to neither layer above. JavaScript returns one, and any host may
offer the same kind of API. A promise exists for a host that runs Wado outside
any Component Model task, as jco runs a listener, where nothing can wait on a
subtask ([Extern Handles](./wep-2026-11-14-extern-handles.md)).

An operation of an extern-handle resource that returns a `Promise<T>` stays an
`async fn` operation: the plain call waits for the promise through the host,
and `async` evaluates to a promise in flight, `AsyncPromise<T>`. An `async fn`
operation of any other resource evaluates to an `AsyncCall<T>`, so the resource
an operation belongs to decides the type and the declaration says nothing more.

The two are separate types because each way of waiting takes only its own
kind: a waitable set takes no promise, and the host's combinators take no
subtask. Today an `AsyncCall` holds either, and a set handed a promise-backed
one compiles and traps. One type for both was the alternative, and leaves that
trap, and its twin in the combinators, to run time.

Calls start as soon as they are made, so requests run side by side however they
are waited on:

```text
let a = async window.fetch("/a");   // the request starts here
let b = async window.fetch("/b");   // and this one beside it
let ra = a.wait()?;                 // `b` goes on in the browser meanwhile
let rb = b.wait()?;
```

Waiting on several at once calls the host's combinators, which JavaScript's
glue answers with `Promise.all`, `Promise.allSettled`, `Promise.any` or
`Promise.race`. Each takes the promises of a `List<AsyncPromise<T>>` and
returns one promise, waited on as a single call is:

```text
let all = AsyncPromise::all(calls);                // Result<List<T>, Rejection>
let settled = AsyncPromise::all_settled(calls);    // List<Result<T, Rejection>>
let [at, first, rest] = AsyncPromise::race(calls); // the one that settled, and the rest
```

- `race` and `any` say which call settled, by its index in the list. JavaScript's
  `Promise.race` answers the value alone, so its glue maps each promise to its
  index first.
- They hand back the calls that have not settled. JavaScript lets a losing
  promise run on unobserved, but a call in flight is affine, so the program gets
  the rest back to wait on again or to drop.
- A list holds one `T`. Calls of different result types share a list only under
  a type that holds each, such as a variant. A tuple of calls of different types
  cannot be written, since a pack cannot be mapped through a type
  ([What the language can express](#what-the-language-can-express)).

## Roadmap

1. The Component Model layer. Done when each built-in Wado enables, other than
   `thread.*`, is an operation of the layer in `core:prelude`, or of a prelude
   `interface` where it takes no handle
   ([One operation per built-in](#one-operation-per-built-in)), each item in
   [What the Component Model offers that Wado does not](#what-the-component-model-offers-that-wado-does-not)
   other than `thread.yield` among them, and dropping its value in flight
   cancels and waits before the buffer is freed.
2. Waiting by the base rules. Done when no `#[ambient]` waives a waiting
   demand, no `builtin::waitable_*` or `builtin::subtask_*` call remains
   outside the Component Model layer, and each in-flight value declares what
   finishing it performs
   ([Waiting demands what the base rules say](#waiting-demands-what-the-base-rules-say)).
3. The library layer, with `async` on operations declared `async fn`. Done when
   every operation listed in
   [A call waits unless `async` starts it](#a-call-waits-unless-async-starts-it)
   is declared `async fn` and takes the prefix, the plain call waits, `async`
   on any other call is a compile error, and the library's copies, sets and
   drops are as [The library layer](#the-library-layer) states. `StartedRead`,
   `StartedWrite`, `ReadCopy` and `WriteCopy` are gone, and the types are named
   as [Decision](#decision) states.
4. Promises. Done when `async` on a web member that returns a `Promise<T>`
   evaluates to a type of its own, and `all`, `all_settled`, `any` and `race`
   wait on a `List` of them
   ([A promise is a call of its own kind](#a-promise-is-a-call-of-its-own-kind)).
5. `async` on any function, run on a cooperative thread of its own. The
   [Threads](#threads) section shows that the Component Model and wasmtime 51
   can run it. Done when `cm_threading` is on, the cooperative `thread.*`
   built-ins are operations of the Component Model layer, a call of a Wado
   function takes the prefix, and the value in flight joins an `AsyncSet<W>` beside a Component Model operation.
   An `export async fn` is then started as any other function, and `async fn`
   no longer means two things: until then it marks an operation that can be
   started, and an export lifted asynchronously. It waits on the open questions
   about threads below, and starts with a value in flight kept to its `with`
   block ([Known gaps](#known-gaps)).

## Known gaps

- A promise and a Component Model waitable cannot be waited on together. A
  promise joins no waitable set, and a Component Model waitable joins no
  JavaScript combinator, so a program waiting on both waits on one kind, then
  the other.
- A value in flight does not leave the `with` block it was started under: a
  call, a copy, and in step 5 a function started on a thread, are each
  finished inside that block. Effect handlers are installed in Wasm globals
  ([Effect Handler](./wep-2026-04-11-effect-handler.md)), which every thread of
  an instance shares, and a value finished past its block would run under
  handlers other than those it was started under. A program cannot start work
  under one block and hand it out to finish elsewhere, as a function that sets
  up a mock and returns the request it started would. This is a gap, not a
  rule of the language.
- A program that starts a function on a thread runs only on a host with
  `cm_threading`. Wado supports what wasmtime implements, and wasmtime 51 runs
  the cooperative family; whether jco, which `cloudflare-worker/` and the
  browser run on, does is not known.

## Open questions

- Whether the library layer starts a cancel without waiting, and what waiting
  on a call cancelled that way answers. Dropping one cancels and waits.
- What a promise-backed call a handler settled hands to the host's combinators:
  it holds a value, not a promise.
- Which interfaces hold the built-ins that take no handle, and what their
  operations are named. Roadmap step 1 needs the ones that are not `thread.*`.
- Which resource `thread.new-indirect` and the other `thread.*` built-ins are
  operations of, now that every handle reaches the host through one.
