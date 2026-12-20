# WEP: Tidying the Concurrency Surface

## Context

Wado's concurrency surface grew one proposal at a time:
[Generic `AsyncCall<T>`](./wep-2026-04-22-subtask-generic.md),
[Async Canonical Options for Streams](./wep-2026-07-25-async-stream-canonical.md),
[Stream Copy Results](./wep-2026-08-30-stream-copy-result.md),
[Concurrent Stream Copies](./wep-2026-10-22-concurrent-stream-copies.md),
[Affine Types](./wep-2026-10-17-affine-types.md) and
[Extern Handles](./wep-2026-11-14-extern-handles.md). Each settled its own
question. No one reviewed the whole.

A review from the Component Model up found the shape sound. An import call
returns the call in flight, a set owns what it waits on, and each end is a
resource. This WEP keeps that shape and removes the friction the review found.

### What the Component Model provides

The source is `vendor/component-model/design/mvp/Concurrency.md` and
`CanonicalABI.md` at commit `585526a`, checked against the pinned wasmtime 51.

- A call to an `async func` import may block. With the async ABI, a blocked
  call returns a new subtask.
- A subtask is **resolved** once it reaches a terminal state. `subtask.drop`
  traps until the resolution has been delivered
  (`trap_if(not self.resolve_delivered())`).
- Cancellation is cooperative. A cancelled subtask may still return a value.
- Subtasks and the ends of streams and futures are waitables. A waitable set
  waits on any of them, and delivers each event once.
- A stream or future copy ends in one `CopyResult`: `COMPLETED`, `DROPPED` or
  `CANCELLED`.

### What Wado has today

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

An operation for an `async func` import is declared
`async fn op(…) -> AsyncCall<T>`. Its handler is `fn op(…) -> T`
([Async Operations](./spec-effects.md#async-operations)). An `AsyncCall` may
hold a JavaScript promise in place of a subtask.

### What is wrong

#### Waiting is judged two ways

`WaitableSet::wait` waives its demand with `#[ambient(RawWaitableSet)]`.
`AsyncCall::wait` declares `with Subtask`, a demand the base rules do not make
([Resources as Effects](./spec-effects.md#resources-as-effects)). Both follow
[Affine Types](./wep-2026-10-17-affine-types.md), which judged the same act two
ways.

The table compares what each finishing method declares with what the base
rules demand. It was measured by deleting the declaration and compiling.

| Finishing                   | Declares                     | The base rules demand       |
| --------------------------- | ---------------------------- | --------------------------- |
| `AsyncCall::wait`           | `with Subtask`               | nothing                     |
| `AsyncCall::cancel`         | `with Subtask`               | nothing                     |
| `ReadCopy::finish`          | `with Stream`                | `Stream`, for `lift_copied` |
| `WriteCopy::finish`         | nothing                      | nothing                     |
| `FutureReadCopy::finish`    | `with Future`                | `Future`, for `lift_read`   |
| `WaitableSet::wait`, `poll` | `#[ambient(RawWaitableSet)]` | `RawWaitableSet`, waived    |

The `builtin::waitable_*` and `builtin::subtask_*` calls in `async.wado` take a
handle as an `i32`. They reach the host without an operation of the handle's
resource, so the base rules see no demand.

#### A type error is a trap

`AsyncCall` implements `Waitable`. Its `wait_on` panics on a call that a
promise settles. A set taking such a call compiles and traps.

#### Two drops for one copy

A `StartedRead` or `StartedWrite` dropped in flight waits for its copy. A
`ReadCopy` or `WriteCopy` dropped in flight cancels it first, then waits for
the cancel to settle. Which type a program holds decides whether a drop
cancels.

#### States no program can see

`CallState` has `Starting` and `Started`. A set hands back only a resolved
call, and a call settled without the host is `Returned`. A match on a
`ReadyEvent::Call` handles two cases that never arrive.

#### A handler's type differs from its declaration's

An operation declared `async fn op(…) -> AsyncCall<T>` is answered by a handler
`fn op(…) -> T`. The compiler wraps the handler's `T` into an `AsyncCall<T>`.
A stream copy's handler, by contrast, answers with a settled copy itself
(`StartedRead::settled`).

#### A call nobody waits on is cancelled silently

Dropping an `AsyncCall` cancels it. A call written as a statement, its result
unused, is dropped at once. The operation may never run, and nothing reports
it.

## Decision

### Waiting demands what the base rules say

No `#[ambient]` waives a waiting demand, and the compiler treats no part of
waiting specially.

- The resource that was `RawWaitableSet` is renamed `WaitableSet`, the
  Component Model's name for it. A signature declares it, so the capability
  takes the plain name. The set owning its members, which held that name,
  becomes `Selector<W>`.
- `WaitableSet` is no longer `internal`, and its `#[ambient]` goes. Waiting
  through a set demands it. Its operations keep their visibility, so only its
  name is public.
- Each `builtin::waitable_*` and `builtin::subtask_*` call in `async.wado`
  becomes an operation of the resource whose handle it takes.
- Each finishing method declares what its body performs, and nothing more.
- The type of a value in flight holds every resource that finishing it needs,
  the set it waits through included. A held effect implies the resources its
  operations' signatures mention
  ([Implied Resources](./spec-effects.md#implied-resources)), so whoever could
  start a value can finish it. Waiting grants no capability beyond the call.
  A function handed the value holds nothing for it, since a resource its
  signature mentions is not held
  ([Resources a Function Holds](./spec-effects.md#resources-a-function-holds)),
  so it declares every resource that finishing the value needs.
- A value in flight owns the set it waits through, made when the call or copy
  blocks. Waiting on the value alone waits through that set, and inserting it
  into a `Selector` waits through the selector's. The handle joins a set only
  for the wait, so a synchronous cancel, which traps on a waitable in a set,
  finds it in none outside one. A marker naming a resource the type does not hold was the
  alternative. It adds a concept, and the type would claim what it lacks.
- Joining and leaving a set are operations of `WaitableSet`. A waitable's
  handle may be any of several resources, and the set is always one.

### A promise is a type of its own

A web member that returns a `Promise<T>` returns an `AsyncPromise<T>`, not an
`AsyncCall<T>`. `AsyncPromise<T>` does not implement `Waitable`, so a selector
refuses it at compile time. Waiting on one alone works as it does today. A
handler answers with `AsyncPromise::settled(value)`, as
[A handler has its declaration's type](#a-handler-has-its-declarations-type)
states for a call.

One type for both was the alternative. It leaves the mistake to trap at run
time.

### One drop for one copy

`StartedRead` and `ReadCopy` become one type, `ReadCopy<T>`. `StartedWrite` and
`WriteCopy` become one type, `WriteCopy<T>`. Dropping one in flight cancels the
copy and waits for the cancel to settle. A `FutureReadCopy<T>` drops the same
way.

- A copy owns its end while it runs. `begin_read` and `begin_write` take the
  end by value, and finishing the copy hands it back. A program that only
  borrows an end cannot start a copy on it. A copy holding its end by
  reference was the alternative. Nothing stops the owner dropping that end
  while the copy runs, and the drop traps.
- A handler answers `begin_read` or `begin_write` with a settled copy.
- The drop waits because the host may still write into the copy's buffer.
  `subtask.drop` and an end's drop trap until then.
- A drop is ambient, so the wait demands nothing. Cancellation is cooperative,
  so the wait has no bound.

### `CallState` holds only what a program can see

`Starting` and `Started` go from `CallState`. The host still reports a
`SUBTASK` event in those states. Whatever reads the host's report drops it
there, before any `CallState` is made. `CallState::is_resolved` goes, since
every `CallState` is then resolved.

### A handler has its declaration's type

A handler of `async fn op(…) -> AsyncCall<T>` is `fn op(…) -> AsyncCall<T>`. It
answers with a settled call, `AsyncCall::settled(value)`, as a stream handler
answers with a settled copy. The compiler no longer wraps a handler's result.
A handler may also answer with a call still in flight, such as one it started
itself.

Any code can then make a settled call, as any code can make a settled copy with
`StartedRead::settled` today. A settled call is only a value already waited
for, so forging one grants nothing.

### A call dropped unwaited is warned

A lint warns where an `AsyncCall<T>` or `AsyncPromise<T>` is dropped without
being waited on, cancelled, or moved. Rust marks its futures `#[must_use]` for
the same reason.

### Not changed

These were considered and left as they are:

- The names stay. `Future<T>` stays the readable end, and the writable ends
  keep `Writable`. Renaming would reach every user of the surface for no change
  in behaviour.
- The Component Model features Wado does not reach stay unreached here: the
  asynchronous cancels, the `FUTURE_WRITE` event,
  `backpressure.*`, `context.*`, `task.cancel` and the `thread.*` family. Each
  can be added on its own, in a WEP of its own.
- What a copy answers stays: `StreamChunk<T>` and `StreamWrite<T>`.
- An import operation stays declared `async fn op(…) -> AsyncCall<T>`. The
  `async` says in the declaration that the
  operation is lowered asynchronously. Without it, the compiler would decide
  that from the result type, and the reader would have to know which types it
  treats so.
- An import call gets no synchronous form. Waiting at once costs the same as a
  synchronous call. A program read 256 MiB of stdin, every read blocking. One
  build lowered each read synchronously. The other started each read
  asynchronously and waited on it through a set of its own (`cm_await_copy`),
  which calls five more built-ins per read. Both ran equally fast. The time
  followed the number of reads.

## Roadmap

1. Waiting by the base rules. Done when no `#[ambient]` waives a waiting
   demand, no `builtin::waitable_*` or `builtin::subtask_*` call remains
   outside an operation of its resource, each finishing method declares what
   its body performs, and each in-flight type holds the resources finishing it
   needs.
2. `CallState` without `Starting` and `Started`. Done when a report in
   those states is dropped before a `CallState` is made, and
   `CallState::is_resolved` is gone.
3. One drop for one copy. Done when `StartedRead` and `StartedWrite` are gone,
   `begin_read` and `begin_write` take the end by value, and dropping a
   `ReadCopy`, `WriteCopy` or `FutureReadCopy` in flight cancels and waits.
4. A handler has its declaration's type. Done when the compiler no longer
   wraps a handler's result, handlers answer with `AsyncCall::settled`, and
   [Async Operations](./spec-effects.md#async-operations) says so.
5. `AsyncPromise<T>`. Done when web members return it, a selector refuses it at
   compile time, and handlers answer with `AsyncPromise::settled`.
6. The lint for a call dropped unwaited.

## Known gaps

- A promise and a Component Model waitable cannot be waited on together. A
  promise joins no waitable set.
