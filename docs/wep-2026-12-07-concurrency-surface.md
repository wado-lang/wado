# WEP: The Concurrency Surface, Rebuilt from the Component Model

## Context

Wado's concurrency surface grew one proposal at a time:
[Generic `AsyncCall<T>`](./wep-2026-04-22-subtask-generic.md),
[Async Canonical Options for Streams](./wep-2026-07-25-async-stream-canonical.md),
[Stream Copy Results](./wep-2026-08-30-stream-copy-result.md),
[Concurrent Stream Copies](./wep-2026-10-22-concurrent-stream-copies.md),
[Affine Types](./wep-2026-10-17-affine-types.md) and
[Extern Handles](./wep-2026-11-14-extern-handles.md). Each settled its own
question. No one reviewed the whole. This WEP rebuilds the surface from the
Component Model, one decision at a time.

### What the Component Model provides

The source is `vendor/component-model/design/mvp/Concurrency.md` and
`CanonicalABI.md` at commit `585526a`. Wado supports what wasmtime implements,
so each item is also checked against the pinned wasmtime 51 and wasmparser
0.263.

#### Calls

A call to an `async func` import may block. With the async ABI, a blocked call
returns "the non-zero index of a new subtask" to the caller. With the sync ABI,
"the caller immediately suspends".

A subtask ends in one of three terminal states: `RETURNED`,
`CANCELLED_BEFORE_STARTED` or `CANCELLED_BEFORE_RETURNED`. A subtask in one of
them is **resolved**. `subtask.drop` traps until the resolution has been
delivered to the caller (`trap_if(not self.resolve_delivered())`).

Cancellation is cooperative. A cancelled subtask "may have already racily
returned", so the caller may still receive a value.

#### Exports

An `async` export returns by calling `task.return`. The task may keep running
after it.

#### Streams and futures

A stream or future is a unidirectional, unbuffered channel. A future passes
exactly one value, and a stream passes any number. A `stream` or `future` in a
signature transfers the readable end. The writable end comes only from
`{stream,future}.new`.

A read or write completes only once at least one value has been copied. A copy
ends in one `CopyResult`. `COMPLETED` means values moved. `DROPPED` means the
other end has dropped. `CANCELLED` is possible only after this end started a
cancel.

wasmtime 51 refuses `{stream,future}.forward`
(`bail!("unimplemented stream.forward")` in
`crates/environ/src/component/translate.rs`).

#### Waiting

Subtasks and the ends of streams and futures are waitables. One waitable set
can wait on all of them. The set is used through `waitable-set.new`,
`waitable.join`, `waitable-set.wait`, `waitable-set.poll` and
`waitable-set.drop`. A waitable belongs to at most one set. It holds at most
one pending event, and delivering the event clears it.

#### Threads

The `thread.*` built-ins let a component run cooperative threads of its own.
wasmparser gates them behind `cm_threading`. `wado-host/src/engine.rs` leaves
it off, for no recorded reason.

wasmtime 51 implements the cooperative family: `thread.index`,
`thread.new-indirect`, `thread.suspend`, `thread.yield`, `thread.resume-later`,
and the `-then-resume` and `-then-promote` pairs. They are translated in
`crates/environ/src/component/translate.rs` and run in
`crates/wasmtime/src/runtime/component/concurrent.rs`. They are tested under
`component_model_threading = true` in
`tests/misc_testsuite/component-model/async/threading-and-yields.wast` and
`thread-wait-resume.wast`. wasmtime's documentation calls the support "_very_
incomplete". It refuses the parallel family (`thread.spawn-ref`,
`thread.spawn-indirect`, `thread.available-parallelism`) as an "unsupported
intrinsic".

`thread.new-indirect` hands the new thread one `i32`. It takes the thread's
function from a `funcref` table.

A blocking sync call suspends only its thread (`Concurrency.md` § Blocking).
Code written synchronously therefore runs concurrently once it runs on threads
of its own.

A thread is not a waitable, but a future can stand for one. The Component Model
traps a read and write of one future within one component, unless the element
type is empty or a number. A `future` with no element type may therefore pass
between two threads of one component. wasmtime 51 enforces the same rule
(`allow_intra_component_read_write` in
`crates/wasmtime/src/runtime/component/concurrent/futures_and_streams.rs`).

#### What Wado enables

`wado-host/src/engine.rs` turns on `cm_async`, `cm_more_async_builtins` and
`cm_async_stackful`. `cm_more_async_builtins` admits the synchronous stream and
future copies and the asynchronous cancels. `cm_async_stackful` admits an async
lift without a callback.

Wado lifts a world export asynchronously and stackfully. It lifts a library
export synchronously (`WorldExportPlan::sync_lift`). It lowers an `async func`
import asynchronously and every other import synchronously
(`codegen/component.rs`).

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

An `AsyncCall` may hold a JavaScript promise in place of a subtask
([Extern Handles](./wep-2026-11-14-extern-handles.md)).

An operation for an `async func` import is declared
`async fn op(…) -> AsyncCall<T>`. Its handler is `fn op(…) -> T`
([Async Operations](./spec-effects.md#async-operations)).

#### What finishing an in-flight value demands

The table compares what each finishing method declares with what the base
rules demand ([Resources as Effects](./spec-effects.md#resources-as-effects)).
It was measured by deleting the declaration and compiling.

| Finishing                   | Declares                     | The base rules demand       |
| --------------------------- | ---------------------------- | --------------------------- |
| `AsyncCall::wait`           | `with Subtask`               | nothing                     |
| `AsyncCall::cancel`         | `with Subtask`               | nothing                     |
| `ReadCopy::finish`          | `with Stream`                | `Stream`, for `lift_copied` |
| `WriteCopy::finish`         | nothing                      | nothing                     |
| `FutureReadCopy::finish`    | `with Future`                | `Future`, for `lift_read`   |
| `WaitableSet::wait`, `poll` | `#[ambient(RawWaitableSet)]` | `RawWaitableSet`, waived    |

#### What the Component Model offers that Wado does not

Each of these is available under the features Wado enables.

| The Component Model offers                                                 | Wado today                                                                                                              |
| -------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------- |
| A `SUBTASK` event for `STARTED`, which says the callee took the arguments  | `WaitableSet::wait` swallows it and keeps waiting (`take_reported`)                                                     |
| An asynchronous `subtask.cancel` and `{stream,future}.cancel-{read,write}` | Every cancel is synchronous (`builder.subtask_cancel(false)` in `codegen/component.rs`)                                 |
| A `FUTURE_WRITE` event when a blocked future write completes               | A blocked write returns `FutureWriteResult::Pending` and cannot be waited on (`cm_future_write_result` in `core:rt`)    |
| A waitable that stays joined while copy after copy completes on it         | A member is one copy, inserted again after each                                                                         |
| `waitable.join` moving one waitable to another set, or out of any          | A member leaves only when ready, or with every other member through `drain`                                             |
| `backpressure.inc` and `backpressure.dec`                                  | Not declared                                                                                                            |
| `context.get` and `context.set`, a task's own storage slots                | Not declared                                                                                                            |
| `thread.yield`                                                             | Not declared                                                                                                            |
| `task.cancel`, answering a caller's cancel                                 | Not declared. A stackful export never receives `TASK_CANCELLED`: the specification delivers it only to the callback ABI |

#### How the repository uses it

Outside the tests, the repository's code waits in these ways:

- Most calls are waited on at once.
- A few calls are started, and the program does other work before waiting.
- A program waiting on several values at once inserts the one that settled and
  starts the next. No program waits on one waitable across copies.
- Streams are read to their end or chunk by chunk, and written whole.
- A future is read or written once, or dropped unread.
- An HTTP handler delivers its response with `task return` and then writes the
  body.
- A handler answers an async operation or a stream copy in tests.
- Promises are waited on one at a time.

No program outside the tests reads a `ReadyEvent` or a `CallState`, calls
`WaitableSet::poll`, or cancels except by a drop.

### What is wrong

#### Waiting is judged two ways

`WaitableSet::wait` waives its demand with `#[ambient]`. `AsyncCall::wait`
declares a demand the base rules do not make. Both follow
[Affine Types](./wep-2026-10-17-affine-types.md), which judged the same act two
ways.

Finishing a read demands its resource, and finishing a write does not. The
difference comes from where the lift is written, not from waiting.

#### A type error is a trap

`AsyncCall` implements `Waitable`. Its `wait_on` panics on a call that a
promise settles. A set taking such a call compiles and traps.

#### Two drops for one copy

A `StartedRead` or `StartedWrite` dropped in flight waits for its copy. A
`ReadCopy` or `WriteCopy` dropped in flight cancels it. Which type a program
holds decides whether a drop blocks.

#### States no program can see

`CallState` has `Starting` and `Started`. A set hands back only a resolved
call, and a call settled without the host is `Returned`. A match on a
`ReadyEvent::Call` handles two cases that never arrive.

#### Names that disagree

- `Future<T>` is a channel end, though a future usually means a pending result.
- The writable ends are `FutureWritable` and `StreamWritable`. The readable
  ends are `Future` and `Stream`.
- A started future read is `FutureReadCopy`. A started stream read is
  `ReadCopy`.
- `StreamWrite` and `FutureWrite` are results. `StartedWrite` and `WriteCopy`
  are writes in flight.
- `FutureWriteResult::Pending` names a state, not a pending value.

#### A declaration says one thing twice

`async fn op(…) -> AsyncCall<T>` marks the operation async twice. Its handler
returns `T`, so the declaration and its handler disagree on the result type.

### What the language can express

A design has to fit these. Each was checked by compiling a program.

- No value can stand in for every in-flight kind. A closure cannot carry an
  affine value out of the body that made it, and there are no existential
  types.
- A trait with an affine associated `Output` can. Each impl declares its own
  effects.
- A pack cannot be mapped through a type, so a typed wait over a tuple of calls
  cannot be written.
- Anonymous unions are not built
  ([Union Types](./wep-2026-11-28-union-types.md)). A set of mixed kinds needs
  a declared `variant`.
- A promise cannot join a waitable set. A listener under jco runs outside any
  Component Model task, where nothing can wait on a subtask.

## Decision

### Principles

- Every Component Model and WASI feature that wasmtime implements is reachable
  from Wado.
- Waiting demands what the base rules say. No `#[ambient]` waives a demand, and
  the compiler treats no part of waiting specially.
- Each operation has one form, except where a second form is cheap and spares
  the common case.

### Two layers

The surface has two layers.

The Component Model layer gives each built-in a Wado form. It adds nothing the
built-in does not need. What the Component Model traps, it traps.

The library layer is written on the Component Model layer alone. It holds what
the Component Model does not do: a set that owns its members, a copy that holds
its end, and a drop that cancels. A program may use either layer. A library may
replace the library layer.

Both layers live in `core:prelude`, in files of their own. The prelude's own
`println` and `read_stdin` are written on them. The prelude imports both into
every program, as
[Wasm in plain sight](./design-philosophy.md#wasm-in-plain-sight) asks.

Each layer's types are resources. The library's are backed by a guest value
([Every Resource Can Be Backed by a Guest Value](./wep-2026-11-19-guest-backed-resources.md)).
Each of their methods is therefore an operation: the base rules say what it
demands, and a handler can answer it.

### Names

A name says which layer it belongs to.

The Component Model layer takes the Component Model's names. Each end is named
for its direction: `StreamReader<T>`, `StreamWriter<T>`, `FutureReader<T>` and
`FutureWriter<T>`. The other resources are `Subtask`, `WaitableSet` and
`ErrorContext`. A WIT `stream<T>` or `future<T>` is a `StreamReader<T>` or
`FutureReader<T>`, since the boundary is this layer.

The library's ends are `Stream<T>`, `Sink<T>` and `Future<T>`. Each holds a
Component Model end. A future's writer keeps no state of its own, so the
library uses `FutureWriter<T>` as it is.

The library's in-flight values are named `Async*`: `AsyncCall<T>`,
`AsyncRead<T>`, `AsyncWrite<T>`, `AsyncFutureRead<T>`, `AsyncFutureWrite<T>`
and `AsyncPromise<T>`. The set that holds them is `AsyncSet<W>`.

- `Stream` and `Sink` are the pair the Rust `futures` crate names.
- `Future<T>` regains its usual meaning, a value still to arrive.
- `ReadStream<T>` and `WriteStream<T>` were the alternative. Beside
  `StreamReader<T>`, they leave the layer unreadable from the name.
- `core:log`'s `TextSink` and `JsonSink` are not `Sink<T>`.

### The Component Model layer

#### One operation per built-in

Each built-in is an operation of the resource whose handle it takes. Its name
is the built-in's name within that resource. `waitable.join` is `join` on each
resource that can be waited on.

A built-in with a synchronous and an asynchronous form becomes two operations.
The asynchronous one ends in `_async`.

The operations take no prefix. The resource's name already says which layer an
operation belongs to, and the two layers share no resource, so no name can
clash. A `cm_` prefix on every operation was the alternative, chosen while the
two layers still shared resources.

The layer adds no namespace and no free function.

The operations today's resources declare that are no built-in leave the layer:
`stream-lift`, `future-lift`, `future-begin-read` and `stream-write-raw-all`.

#### A built-in that takes no handle

Some built-ins act on the current task or thread and take no handle:
`backpressure.inc` and `dec`, `context.get` and `set`, `task.cancel`,
`thread.yield`, `thread.suspend` and `thread.index`.

Each is an operation of an `interface` in `core:prelude`, not of this layer.
The operation's default implementation calls the built-in. Calling it demands
the interface, and a handler can replace it.

A resource for the current task was the alternative. Its only value would be
the implicit one.

#### `task.return` stays a statement

`task return expr;` already reaches `task.return`. Its canon takes the export's
own result type, so no single operation can serve every export.

#### An operation in flight is its handle and its buffer

An asynchronous operation returns the handle the Component Model hands back,
and the buffer its result lands in. The buffer is needed to lift the result
into a Wado value.

What the Component Model traps, this layer traps:

- a second copy on an end with one in flight
  (`trap_if(end.state != End.State.IDLE)`),
- dropping an end mid-copy (`trap_if(end.copying_or_cancelling())`),
- dropping a subtask whose resolution has not been delivered
  (`trap_if(not self.resolve_delivered())`).

The buffer is the one exception. The host may still write into it, so dropping
a value in flight cancels it, waits for the cancel to settle, and then frees
the buffer.

An asynchronous cancel, `cancel_async`, starts the cancel and returns. Its
outcome arrives as the event of the waitable it cancels.

#### Waiting by the base rules

A waitable set is a Component Model handle, so it is a resource. Waiting
through one demands it. Its `#[ambient]` goes, and it is no longer `internal`.

A handle reaches the host only through an operation of its resource. The
`builtin::waitable_*` and `builtin::subtask_*` calls in
`lib/core/prelude/async.wado` take the handle as an `i32` and escape the rule.
Each becomes an operation of this layer.

#### Reaching every feature

- `wado-host/src/engine.rs` turns `cm_threading` on.
- Every item in
  [What the Component Model offers that Wado does not](#what-the-component-model-offers-that-wado-does-not)
  gets an operation.
- Joining a set is a relation between a waitable and a set, not a move of the
  value into the set. A waitable stays joined across copies, moves between
  sets, or leaves one, as the program chooses.
- `{stream,future}.forward` and the parallel `thread.spawn-*` family wait for
  wasmtime.

### The library layer

#### A call returns the call in flight

An operation for an `async func` import has one form. It is declared
`fn op(…) -> AsyncCall<T>`, and a call starts it. The program waits with
`wait`.

- The declaration says the operation is asynchronous once, in its result type.
  `async fn` marks only an export lifted asynchronously.
- A handler answers the operation with an `AsyncCall<T>` that has already
  settled. The handler's signature is the declaration's, and the compiler
  treats it no differently from any other.
- Dropping a call in flight cancels it, so a call nobody waits on does not
  finish. A lint warns where a call's result is dropped unwaited.

A synchronous form beside it was the alternative. It would double every
`async func` import, and give a handler two operations to answer. The two forms
cost the same. A program read 256 MiB of stdin, every read blocking. One build
lowered each read synchronously. The other started each read asynchronously and
waited on it through a set of its own (`cm_await_copy`), which calls five more
built-ins per read. Both ran equally fast. The time followed the number of
reads.

A prefix `async` that starts a call written plainly was also considered. It
would have the prefix change how the receiver is passed, and need a rule for
which type the started call has.

Rust's futures and JavaScript's promises have one form too, waited on with
`.await`. Rust marks futures `#[must_use]` for the same reason as the lint.

#### A stream or future has both forms

`Stream<T>`, `Sink<T>` and `Future<T>` each offer a read or write that waits,
and one that starts the copy, ending in `_async`.

- The waiting form borrows the end, so a loop reads without handing the end
  around.
- The starting form takes the end by value, and waiting on the copy hands it
  back ([A copy in flight holds its end](#a-copy-in-flight-holds-its-end)).
- The pair is a few methods on three types, not a form for every import.

#### A set owns what it waits on

Inserting a value in flight into an `AsyncSet<W>` moves it into the set. A wait
hands back the member that settled, its event already taken. `W` is the
program's own type, a variant where members differ in kind or meaning.

- The set is the one place that holds what is in flight.
- Waiting on a member the set handed back answers at once.
- A copy settles once, so it leaves the set and a new copy is inserted. Each
  insert costs one `waitable.join`. The measurement in
  [A call returns the call in flight](#a-call-returns-the-call-in-flight)
  found five more built-ins per read cost nothing measurable.

A set that borrows its members and reports a tag was the alternative, as
epoll's `data` and io_uring's `user_data` are. The program then holds the
values and the set holds the tags. Their users complain of the two drifting
apart. The libraries built over them own what they wait on, as Tokio's
`StreamMap`, `JoinSet` and `FuturesUnordered` and Swift's `TaskGroup` do.

#### A copy in flight holds its end

Starting a copy moves its end into the copy. No program can then start a second
copy on that end, so the Component Model layer's trap for one cannot be
reached. Waiting on the copy hands the end back.

A handler answers a copy with its result, so the copy needs no type of its own
for handlers. Each layer has one copy in flight, whoever answers it.

#### A stream remembers that its other end is gone

A `Stream<T>` or `Sink<T>` records when a copy ends `DROPPED`. It drops the
Component Model end it holds, and answers every later copy itself.

- A read answers `Option<List<T>>`. It answers `None` once the writer has
  dropped and every element has been read.
- A write delivers every element it is handed and answers
  `Result<(), WriteError<List<T>>>`.
- Once the reader has dropped, the error holds what was not delivered.
- `WriteError<V>` implements `Error`, and `into_inner` hands back what it holds.
  It mirrors Rust's `std::sync::mpsc::SendError<T>`.
- A read's end is not an error. A Component Model stream carries errors in its
  element type.
- `COMPLETED` and `CANCELLED` are not told apart. The program that cancelled
  knows it did.

A copy that handed the end back only while the stream went on was the
alternative. The program would then thread the end through every match.

#### A future answers as a stream does

A `Future<T>` read answers `Option<T>`. It answers `None` when the writer
dropped without writing. A `FutureWriter<T>` write answers
`Result<(), WriteError<T>>`. Neither answers a count.

`FutureWrite<T>`, `FutureWriteResult` and its `Pending` go. A write started
with `write_async` is waited on as any other.

The outer `Option` never mixes with the value's own type. A
`future<result<T, E>>` reads as `Option<Result<T, E>>`.

#### A drop may wait

Dropping a library value in flight cancels it and waits for the cancel to
settle. A drop is ambient, so this demands nothing. Cancellation is
cooperative, so the wait has no bound.

A drop that started the cancel and returned was the alternative. It would leave
the subtask and its buffer to be reclaimed later. Refusing an implicit drop
would need a type that must be consumed, which Wado does not have.

### Promises

A promise is an extern handle that the host returns for work it waits on
itself. JavaScript returns one, and any host may offer the same kind of API. A
promise is needed where a host runs Wado outside any Component Model task.

An operation that returns a promise is declared `fn op(…) -> AsyncPromise<T>`,
as an import call is declared `fn op(…) -> AsyncCall<T>`.

The two are separate types because each way of waiting takes only its own kind.
A waitable set takes no promise. The host's combinators take no subtask. One
type for both was the alternative, and leaves both mistakes to trap at run
time.

The host's combinators wait on a `List<AsyncPromise<T>>`: `all`,
`all_settled`, `any` and `race`.

- `race` and `any` say which call settled, by its index in the list.
- They hand back the calls that have not settled, since a value in flight is
  affine.
- A list holds one `T`. Calls of different result types share a list only
  under a variant.

## Roadmap

1. The Component Model layer. Done when each built-in Wado enables, other than
   `thread.*`, is an operation as
   [The Component Model layer](#the-component-model-layer) states, and dropping
   a value in flight cancels and waits before freeing the buffer.
2. Waiting by the base rules. Done when no `#[ambient]` waives a waiting
   demand, and no `builtin::waitable_*` or `builtin::subtask_*` call remains
   outside the Component Model layer.
3. The library layer. Done when an import call is declared
   `fn op(…) -> AsyncCall<T>`, its handler returns a settled `AsyncCall<T>`
   with no special treatment, the lint warns on a call dropped unwaited, and
   the library is as [The library layer](#the-library-layer) states.
   `StartedRead`, `StartedWrite`, `ReadCopy` and `WriteCopy` are gone, and the
   types are named as [Names](#names) states.
4. Promises. Done when a promise-returning operation returns an
   `AsyncPromise<T>`, and the combinators wait on a `List` of them.
5. Threads. Done when `cm_threading` is on, the cooperative `thread.*`
   built-ins are operations, and a Wado function can run on a cooperative
   thread of its own whose value in flight joins an `AsyncSet<W>`.

## Known gaps

- A promise and a Component Model waitable cannot be waited on together.
- A value in flight does not leave the `with` block it was started under.
  Effect handlers live in Wasm globals
  ([Effect Handler](./wep-2026-04-11-effect-handler.md)), which every thread of
  an instance shares. A value finished past its block would run under other
  handlers. This is a gap, not a rule of the language.
- A program that starts a function on a thread runs only on a host with
  `cm_threading`. Whether jco supports it is not known.

## Open questions

- What type a value in flight has at the Component Model layer. An
  asynchronous copy or call returns a handle and a buffer, and the drop rule
  needs a value to apply to.
- How the Component Model layer calls an `async func` import asynchronously.
  The async lower is a canon option, not a built-in, so
  [One operation per built-in](#one-operation-per-built-in) does not reach it.
- How a program starts a Wado function on a thread.
- Whether the library layer starts a cancel without waiting, and what waiting
  on a call cancelled that way answers.
- What a promise-backed call that a handler settled hands to the host's
  combinators. It holds a value, not a promise.
- Which interfaces hold the built-ins that take no handle, and what their
  operations are named. Roadmap step 1 needs those that are not `thread.*`.
- Which resource the `thread.*` built-ins that take a handle belong to.
