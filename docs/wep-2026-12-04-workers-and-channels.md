# Workers and Channels (`core:worker`, `core:channel`)

## Context

A Wado program runs on one core. Loam's gpt-oss-20b computes the experts its
GPU pools lack on the host, and one core cannot keep up: the misses of a step
take 0.8 to 1.4 times a token's budget at the target speed
([Parallelism: the decision](../package-loam/docs/cpu-experts.md#parallelism-the-decision)).
The work splits cleanly by expert, so every core could take a share.

### Threads in the Component Model

The Component Model specifies threads in two stages
(`vendor/component-model/design/mvp/Concurrency.md`):

- 🧵: cooperative threads. `thread.new-indirect` starts one, and threads switch
  only where one yields or blocks. They run on one core.
- 🧵②: `shared` threads. `thread.spawn-indirect shared` starts a thread that
  runs in parallel with every other, and `thread.available-parallelism` says
  how many can. This stage waits on the shared-everything-threads proposal,
  which annotates functions, tables and GC types `shared`.

Until the second stage, Concurrency.md says, "all available parallelism is
already saturated by running independent component instances on separate
kernel threads". wasmtime 51 refuses `thread.spawn-indirect`,
`thread.spawn-ref` and `thread.available-parallelism` as unsupported
intrinsics, and has removed wasi-threads. Wado's values live on the GC heap, so
sharing them between threads needs `shared` GC types, the furthest part of the
proposal.

### Shared-nothing parallelism works today and later

Independent instances share no memory, so they can only pass messages. Message
passing is also a subset of what `shared` threads allow: a program written
against it runs unchanged when its workers become `shared` threads. Writing to
the shape both stages admit lets the program outlive the host feature that
serves it first.

## Decision

Two standard library modules:

- `core:channel` is a request-reply endpoint: a program sends a message to it
  and gets an answer back. Who answers depends on how the program got the
  endpoint, not on the endpoint's type.
- `core:worker` starts workers on the cores of the machine and hands back a
  channel endpoint to each.

### `core:channel`

An `Endpoint` takes a message and answers it, asynchronously, so a program
sends to several endpoints before it waits on any:

```wado
let pending = [for let i of 0..<n { workers[i].request(&shares[i]) }];
```

A message is a value. Sending one copies it, and nothing the sender holds is
shared with the receiver. On the boundary a message is bytes; the typed
`request::<Req, Resp>` encodes a `Serialize` value with `core:cbor` and decodes
the answer.

Every request answers a `Result`. The receiver can fail: a worker can trap, and
an endpoint whose worker trapped fails every later request.

### Shared buffers

`SharedBytes`, in `core:channel`, is a buffer that cannot change once made. A
message may carry one, and like any value it is copied when sent. Since no one
can write to it, a receiver cannot tell a copy from the buffer itself, so a
host may hand over the same pages instead. A worker then reads a share of
Loam's experts where the program loaded them, and no worker holds a copy.

The `wado` host keeps a shared buffer in a memory file, and maps it into the
address space of each worker's 64-bit memory that receives it. It creates
every instance's linear memory itself (wasmtime's `MemoryCreator`), so that a
memory never moves and the mapping stays where it was placed. A receiver reads
the buffer as a `LinearArray64` over the mapped range.

Where the host cannot map one (Windows), it copies the buffer into each
receiver, which is what an endpoint beyond this machine would do too. A host
switch turns the mapping off on any OS, so the copy is tested on Linux as well
and the tests reach the Windows path.

### `core:worker`

- `available_parallelism()` is how many workers the machine runs in parallel,
  after the name of the Component Model's built-in.
- `spawn()` starts a worker and returns its `Endpoint`. Dropping the endpoint
  ends the worker.
- A worker runs the program's own component. The program provides its entry
  point by exporting a handler, `export(Worker::handle)`, which takes a message
  and returns the answer. The host calls it once per request, in order.
- A worker keeps what it holds between requests, in its own memory. A worker
  that holds a share of Loam's experts receives the share in its first request
  and computes on it in every later one.

### The host

A worker is an instance of the same component, in a store of its own, on a
kernel thread of its own: the parallelism Concurrency.md names for today. The
host links its imports as it links the program's, with the same grants.

Only a `wado` host offers workers, so each binding module of both packages
carries `#![wado_host_bound(runtime)]`, and the
[`unportable_import`](./spec-diagnostics.md#the-unportable_import-lint) lint
warns where another host would run the program. `wado run-webgpu` and
`wado run-pjrt` share the runtime host's runner, so they offer workers too.

The interfaces ship as `core:worker@0.1.0` and `core:channel@0.1.0`, written in
the shape a WASI proposal takes, as `core:process` does.

### Endpoints beyond this machine

An endpoint on another node, or one that hands each message to whichever of
several receivers is free, is a design consideration, not part of this
proposal. It is why the channel and the worker are separate modules, why a
message is a copied value, and why every request can fail. Nothing in either
module assumes the receiver shares the sender's process.

### Deliberate omissions

- No shared state a worker can write. A lock, an atomic or a writable shared
  buffer would not survive the move to another node, and the Component Model
  offers none between instances.
- No way to send a message without an answer. Every request answers, so a
  program learns of a worker that failed.

## Roadmap

1. [ ] The WIT of `core:channel` and `core:worker`, and their Wado modules.
2. [ ] The handler export: `export(Worker::handle)` adds the worker interface
   to the component's exports beside its world's.
3. [ ] The host: instances on threads of their own, behind `wado run` and the
   runners that share its runner.
4. [ ] `SharedBytes`: copied into each receiver, then mapped where the OS
   allows, with the switch that forces the copy and tests for both.
5. [ ] Loam: the CPU experts of gpt-oss-20b, a share to each worker, measured
   against the benchmark.

## Known gaps

- A program has one handler, so all its workers run the same entry point and
  tell kinds of work apart by the message.
- A message other than a `SharedBytes` crosses the boundary as bytes, so a
  large one is copied on each side.
- A buffer several workers write. Unsynchronized writes to a memory that is
  not `shared` have no defined meaning in Wasm, and the code generator may
  assume no other thread changes it. Writing safely needs `shared` memory and
  atomics, which no component boundary passes, and no node beyond this machine
  could share it.
- The `shared` threads of 🧵② and the endpoints beyond this machine are not
  built.
