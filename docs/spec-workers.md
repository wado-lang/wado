# Workers and Messages

A program runs on one core. A worker runs on another: it is another instance
of the program's own component, and answers the requests the program sends it.
`core:worker` starts workers, and `core:message` is how the program talks to
them.

A request carries a `Message` to a `Responder` and gets one back. A message is
a value: sending one copies it, and the receiver shares nothing the sender
holds. `core:message` does not assume the receiver runs in the sender's
process, and a worker is the one kind of responder there is.

Rationale: [WEP: Workers and Messages](./wep-2026-12-04-workers-and-messages.md).

## Entries

A worker's entry is the function it answers each request with. `spawn` takes
it as a value and returns the worker's `Responder`:

<!-- {"source":"wado-compiler/lib/core/worker_test.wado"} -->

```wado
test "a worker answers each request, keeping what it holds between them" {
    let worker = spawn(doubled).unwrap();
    let first = worker.request(encode(&21).unwrap()).wait().unwrap();
    assert decode::<[i32, i32]>(&first) matches { Ok([42, 1]) };
    let second = worker.request(encode(&5).unwrap()).wait().unwrap();
    assert decode::<[i32, i32]>(&second) matches { Ok([10, 2]) };
}
```

An entry is a function the program declares, of type `fn(Message) -> Message`,
in any of its modules or packages. It may declare effects. A value of it is
the entry wherever the value came from, a parameter or a local included:

<!-- {"source":"wado-compiler/lib/core/worker_test.wado"} -->

```wado
test "an entry passed on as a value is the same entry" {
    let entry = doubled;
    let worker = spawn(entry).unwrap();
    assert decode::<[i32, i32]>(&worker.request(encode(&3).unwrap()).wait().unwrap()) matches { Ok([6, 1]) };
}
```

A closure is no entry, and `spawn` traps on one. A worker runs the code its
instance holds, and what a closure captured lives in the starter's instance
alone. A generic function's instance, such as `echo::<i32>`, is an entry: every
instance holds its code.

A global may hold an entry, and an entry may start a worker of its own, even
through a global that holds it.
[Initialization Order](./spec-expressions.md#initialization-order) states why
such a global has an order.

## The `respond` Export

A program that starts a worker exports the interface `core:worker/respond`
beside what the selected world exports, whichever world that is, the test
world and a library's included. Its `respond` runs the entry the worker was
started with:

<!-- {"fixture":"worker_entry_beside_world.wado", "assert": false} -->

```wado
fn start(entry: fn(Message) -> Message) -> Result<Responder, SpawnError> with Worker {
    return spawn(entry);
}

export fn run() with Worker {
    let _ = start(tripled);
}
```

A program whose code names neither `spawn` nor `spawn_typed`, as a call or as
a value, exports no `respond`. The
program's own names are untouched, so a library's own export named `respond`
is another export.

`spawn` fails with `SpawnError::NoRespond` where the component exports no
`respond`, which a component Wado compiles never does.

## Requests

- A worker answers one request at a time, so no two of its requests
  interleave. It promises no order among them: a program that needs one
  request answered before the next is sent waits on its answer first.
- A program sends to several workers before it waits on any, so they answer in
  parallel.
- A worker keeps what it holds between requests, its globals and memory
  included. It runs the program's global initializers itself, and shares
  nothing with the program or with another worker.
- Every request answers a `Result`. A trap ends the request it happened in,
  which answers `RequestError::Trapped` with the trap's reason, and every later
  request answers `RequestError::Closed`. Nothing restarts the worker: a
  program that wants one back starts another.
- Dropping the responder ends the worker, and with it the request it is
  answering, without waiting for either: what the worker holds may outlive
  the drop. A request running code may still run to its answer
  first, except under `wado test`, which interrupts it.
- `Responder::close` ends the worker as a drop does, and returns once it has
  ended and released what it held. `TypedResponder::close` closes the
  responder it holds.

<!-- {"source":"wado-compiler/lib/core/worker_test.wado"} -->

```wado
test "a trap answers its request with the reason, and every later one closed" {
    let worker = spawn(doubled).unwrap();
    assert worker.request(encode(&-1).unwrap()).wait() matches { Err(RequestError::Trapped(_)) };
    assert worker.request(encode(&1).unwrap()).wait() matches { Err(RequestError::Closed) };
}
```

## Typed Requests

`spawn_typed` takes a typed entry, of type `fn(Req) -> Result<Resp, E>`, where
each of `Req`, `Resp` and `E` is `Serialize` and `Deserialize`. It returns a
`TypedResponder<Req, Resp, E>`. A request sends a `Req`, encoded with
`core:cbor`, and its reply waits for a `Result<Resp, Failure<E>>`:

- `Failure::Failed(e)` is the `Err(e)` the entry returned. It answers that
  request alone, and the worker keeps running.
- `Failure::Request(why)` is the `RequestError` the request answered, such as
  a trap.
- `Failure::Malformed(why)` says one side could not encode the value it sent,
  or decode the one it received. A worker that cannot decode a request answers
  it this way, and keeps running.

<!-- {"source":"wado-compiler/lib/core/worker_test.wado"} -->

```wado
test "an entry's error answers its request and keeps the worker" {
    let worker = spawn_typed(counted).unwrap();
    assert worker.request(&-1).wait() matches { Err(Failure::Failed(e)) && e == "-1 is negative" };
    assert worker.request(&5).wait() matches { Ok(2) };
}
```

A typed entry follows the rules of [Entries](#entries). A typed request carries
no `SharedBytes`.

## Shared Buffers

A `SharedBytes` is a buffer that cannot change once made. A message carries
its buffers in `Message::buffers`, and like any value a buffer is copied when
sent. No one can write to one, so a receiver cannot tell a copy from the buffer
itself, and a host may hand over the same pages instead of a copy.

A receiver reads a buffer's bytes into the GC heap with `read`, or into linear
memory with `read_linear`, where they land without passing through the GC heap.
Either traps on a range that passes the buffer's end.

## What a Worker Reaches

A worker holds the program's grants, and is linked every import the program
is. Its entry reaches only the effects it declares, so an entry that declares
no WebGPU effect never opens a device of its own.

Only a `wado` host offers workers, so the
[`unportable_import`](./spec-diagnostics.md#the-unportable_import-lint) lint
warns on a program that imports `core:worker` or `core:message` where another
host would run it. These hosts offer them:

| Host                                              | Workers                                  |
| ------------------------------------------------- | ---------------------------------------- |
| `wado run`, `wado test`, `run-webgpu`, `run-pjrt` | yes                                      |
| `wado exe`                                        | yes                                      |
| `wado serve`                                      | one per core at once, over every request |

Where a host runs as many workers as it allows, `spawn` fails with
`ResourceExhausted` until one ends.

## Under `wado test`

A test may start workers, as any program may.

- The time a worker spends counts against the test's
  [timeout](./spec-testing.md#timeoutseconds--n-attribute), since the test
  waits on its answers.
- What a worker runs counts toward the test's
  [coverage](./spec-testing.md#coverage) and
  [profile](./spec-pgo.md#recording-a-profile), its own workers' included,
  whether or not the test still waits on the answer.
- A test ends once its workers have, whether it passed, failed or timed out.
  What they ran is counted, and what they held is released, before the next
  test starts.
- A test's insecure seed is fixed, and each worker's is its own: a function of
  its starter's seed and the order it was started in. Workers draw apart, and a
  run draws the same on every machine.

## Results and the Worker Count

`available_parallelism()` is how many workers the host runs in parallel. It
differs from one machine to the next. A program that splits its work by it
owes combining the answers in an order the count does not change, or its result
changes with the machine: a float sum taken in another order rounds otherwise.
