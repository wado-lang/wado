# Workers and Messages (`core:worker`, `core:message`)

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
passing is also a subset of what `shared` threads allow, so the API, starting a
worker and sending it requests, stays meaningful under either.

## Decision

Two standard library modules:

- `core:message` is message passing: a program sends a message to a
  responder and gets an answer back. What answers depends on how the program
  got the responder, not on the responder's type.
- `core:worker` starts workers on the cores of the machine and hands back a
  responder for each. A worker answers with the function `spawn` was given,
  through the component's export `respond`, which is where the `Responder`
  takes its name.

A channel, in Go or Rust, is a queue that many senders and receivers share, and
nothing answers. The name is left to that meaning: what this proposal sends
always gets an answer.

[Workers and Messages](./spec-workers.md) states the rules. What follows is why
they are these.

### `core:message`

A message is a value, copied when sent, so nothing the sender holds is shared
with the receiver: that is all two instances can do today, and all a receiver
on another node could do later. `encode` and `decode` go through `core:cbor`,
so any `Serialize` value is a message.

A responder promises no order among the requests it has not answered yet. A
responder that hands each request to whichever of several receivers is free
could not keep one, and a program that needs one waits on an answer before
sending the next request.

Every request answers a `Result`, so a crash always reaches the caller. A
worker runs only while it answers a request, so a trap ends one, and the host
never restarts it: what a worker held before the trap is gone, and only the
program knows what to send a new one first.

### Typed requests

An entry that takes and returns `Message` leaves every caller to encode and
decode by hand, and its only way to fail is to trap, which ends the worker and
everything it held. A typed entry, `fn(Req) -> Result<Resp, E>`, fixes both:
an `Err` answers its request as a value and the worker keeps running.

The wire stays the `Message` of the fixed WIT. The answer is a private variant
of three cases, the value, the entry's error, and a malformed message, encoded
with `core:cbor`. Only `core:message`
knows this shape, so the interface stays one a standard could describe.

`spawn_typed` takes a typed entry and returns a `TypedResponder<Req, Resp, E>`,
so the types are named once, on the entry, and a requester and its worker
cannot disagree on them. `spawn` keeps its name for the `Message` entry, which
a program that sends `SharedBytes` still needs. The `respond` the compiler
writes calls a typed entry through `core:message`'s `respond_typed`, which decodes the
request and encodes the `Result`.

An entry is found by its type, after monomorphization. `spawn` and
`spawn_typed` hand their entry to `entry_index<F>`, so each instance of it
names a type the program starts a worker at, through a generic caller or not,
and the functions the program takes as values of those types are the entries.
Before monomorphization the types of a call inside a generic function are not
known, so a library generic over the entries it starts, such as a pool of
workers, needs the pass to run after it. The decision to export `respond` does
not wait: a program exports it where its code names `spawn` or `spawn_typed`,
reached or not. After monomorphization a generic function's instance is a
function like any other, so it is an entry too.

### Shared buffers

`SharedBytes`, in `core:message`, is a buffer that cannot change once made. A
message may carry one, and like any value it is copied when sent. Since no one
can write to it, a receiver cannot tell a copy from the buffer itself, so a
host may hand over the same pages instead. A worker then reads its share of
Loam's experts without holding a copy.

A `SharedBytes` is made from bytes the program holds, or from a file. One made
from a file is the file's own pages, mapped read-only, so the program never
reads it in: Loam hands each worker its share of the experts straight from the
checkpoint, and no instance holds every expert.

A program that makes a `SharedBytes` from a file owes that the file does not
change while the buffer lives: the buffer is as immutable as the file, and the
module documentation states this as its contract. Where something rewrites the
file in place, a receiver reads what it now holds, and where something cuts it
short, a read past its new end faults.

The `wado` host keeps a shared buffer in a memory file, and maps it into the
address space of each worker's 64-bit memory that receives it. It creates
every instance's linear memory itself (wasmtime's `MemoryCreator`), so that a
memory never moves and the mapping stays where it was placed. A receiver reads
the buffer through the `SharedBytes` it received, which offers reads alone: no
write reaches the read-only pages, and dropping it returns no page to the
guest's allocator.

Where the host cannot map one, it copies the buffer into each receiver, which
is what a responder beyond this machine would do too. A host switch turns the
mapping off on any OS, so the copy is tested on Linux as well and the tests
reach the Windows path.

A worker computes on its share in linear memory, as a `LinearArray`, so `read`'s
`list<u8>` would cost a pass through the GC heap. A Wado import takes a list
into linear memory as an argument but returns one into the GC heap, so the
interface adds `read-via-stream`, the shape `wasi:filesystem` gives a file's
reads: `LinearArray::read_stream` copies a stream into the array's own block.
The read still copies into the receiver's memory; a mapping read in place
would need an address in that memory, which no Component Model type carries.

### Closing a responder

A drop cannot wait, so a program learns that a worker ended, and released its
instance, only through `close`, which consumes the responder and returns once
the worker has ended. Under `wado serve`, whose pool counts a worker's
instance, a request that closes its workers before starting others stays
within the pool. The Component Model refuses to move a handle a call still
borrows, so no request of this handle is in flight when it closes.

The two functions are additions to `@0.1.0`: a component built against the
interface before them imports neither and still links.

### `core:worker`

`available_parallelism()` takes the name of the Component Model's built-in.
A worker keeps what it holds between requests, in its own memory, so a worker
that holds a share of Loam's experts receives the share in its first request
and computes on it in every later one.

### `spawn` takes the function a worker runs

A function value cannot cross to another instance, but its declaration can,
since every instance runs the same code. The compiler gives each function the
program takes as a value of an entry's type an index, and holds its value in a
global of its own, so every value of it is one object. `spawn` finds the index
by identity and hands it to the host. The program then exports the interface
`core:worker/respond` beside what its world exports, and its `respond` calls
the entry at the index it is given. No syntax is added, and the selected world
and the program's own names stay as they are.

A closure is no entry because what it captured lives in the starter's instance
alone.

The initializer of an entry's global is no more than the function's name, and
an entry that starts a worker of its own reads that global. The rule that such
an initializer runs nothing is what admits it.

Four other shapes were set aside:

- One `export fn respond` per program, which every worker runs. A library
  that starts workers then takes the name from the program that uses it, and
  a program whose libraries each start workers needs one `respond` that
  dispatches for all of them.
- `export(Respond::respond)`, which would let a program export any interface
  by naming it as an `export(…)` target. Only workers need an interface
  exported beside a world, and the general form brings what each interface
  head must settle: its lift, its resource types, and the names it shares with
  the world's exports.
- A worker that runs the world's entry point again and branches on its role,
  as Node's `worker_threads` does, adds no export, but each world's entry point
  differs (`wasi:http/service` has no `run`), and every program would begin by
  asking which instance it is.
- An entry of any CM function type, exported as a function of its own and
  called through the Canonical ABI instead of `core:cbor`. Each program would
  then import and export an interface of its own, so no fixed WIT could
  describe workers and only a host that links functions at run time could
  offer them. `core:worker` and `core:message` aim at a standard interface, so
  typed calls of this kind would be a separate module beside them.

### Results do not depend on the worker count

A result that changes with `available_parallelism()` changes with the machine:
Loam would pick other tokens than `generate.json` records. The specification
puts this on the program, since only the program knows how it combines its
answers.

### Under `wado test`

A test waits on its workers' answers, so their time is the test's time, and
what they ran is what the test reached. Each worker's insecure seed is derived
from its starter's and its place in the starting order, so workers draw apart
and a test still draws the same on every run.

### The host

A worker is an instance of the same component, in a store of its own, on a
kernel thread of its own: the parallelism Concurrency.md names for today.

A component's imports are fixed, so a worker is given every import the program
has, linked as the program's are, with the program's grants. The effect system
keeps an entry to the effects it declares, so an entry that declares no WebGPU
effect never opens a device of its own.

Only a `wado` host offers workers, so each binding module of both packages
carries `#![wado_host_bound(runtime)]`, and the
[`unportable_import`](./spec-diagnostics.md#the-unportable_import-lint) lint
warns where another host would run the program. Every runtime host offers
workers; they part on whether a `SharedBytes` is mapped:

| Host                                                     | Allocates instances | `SharedBytes`                   |
| -------------------------------------------------------- | ------------------- | ------------------------------- |
| `wado run`, `wado test`, `run-webgpu`, `run-pjrt`        | on demand           | mapped on Linux and macOS       |
| `wado exe`                                               | on demand           | mapped on Linux and macOS       |
| `wado serve`                                             | from a pool         | copied: a pool takes no creator |
| any of them on Windows, or with the mapping switched off | either              | copied                          |

`wado serve`'s pool also counts a worker's instance against the instances it
holds, so its limit bounds the workers of all requests together. It sizes that
share at one worker per core, since more add no parallelism, and `spawn`
answers `resource-exhausted` past it rather than leave a worker without an
instance.

The interfaces ship as `core:worker@0.1.0` and `core:message@0.1.0`, written in
the shape a WASI proposal takes, as `core:process` does.

### Responders beyond this machine

A responder on another node, or one that hands each message to whichever of
several receivers is free, is a design consideration, not part of this
proposal. It is why messages and workers are separate modules, why a
message is a copied value, and why every request can fail. Nothing in either
module assumes the receiver shares the sender's process.

### Deliberate omissions

- No shared state a worker can write, now or later: passing messages is how
  workers avoid it. A worker that produces data answers with it, and the
  sender owns what it receives. A lock, an atomic or a writable shared buffer
  would also not survive the move to another node, and the Component Model
  offers none between instances.
- No way to send a message without an answer. Every request answers, so a
  program learns of a worker that failed.

## Roadmap

1. [x] The WIT of `core:message` and `core:worker`, and their Wado modules.
2. [x] A program that starts a worker exports `core:worker/respond` beside its
   world's exports, running the entry `spawn` was given, and the specification
   states the rule.
3. [x] The host: instances on threads of their own, in `wado run`,
   `wado test`, `run-webgpu`, `run-pjrt` and `wado exe`, with a `SharedBytes`
   copied into each receiver.
4. [x] Workers under `wado serve`, from its pool.
5. [ ] `SharedBytes`: mapped where the OS allows, with the switch that forces
   the copy and tests for both; then made from a file.
6. [ ] Loam: the CPU experts of gpt-oss-20b, a share to each worker, measured
   against the benchmark.
7. [x] Typed requests: `TypedResponder`, `Reply` and `Failure` in
   `core:message`, and `spawn_typed` in `core:worker`, whose entry the
   compiler answers through `respond_typed`.
8. [x] `read-via-stream` and `SharedBytes::read_linear`, and `close` on a
   responder.

## Known gaps

- A worker is linked every import its program is, with the program's grants,
  whatever its entry declares: the effect system alone keeps the entry to its
  effects.
- A request a trap ended answers the trap as wasmtime reports it. A panic's
  message reaches the worker's stderr, not the error.
- A message other than a `SharedBytes` crosses the boundary as bytes, so a
  large one is copied on each side.
- The `shared` threads of 🧵② and the responders beyond this machine are not
  built. A host cannot serve workers as `shared` threads of one instance
  without changing what a worker keeps between requests, which lives in its
  instance's globals and memory.
- Each worker is an instance of its own: it runs the program's global
  initializers, and holds a GC heap and linear memories of its own.
- A request cannot be cancelled once sent, and a worker takes one request at a
  time.
- Under `wado serve`, a request the server gave up on (a 504, or a client that
  disconnected) does not end the guest task that handled it, since wasmtime
  cannot cancel a guest task from the host. A responder that task holds keeps
  its worker, which keeps its slot and, where it runs away, a core, until the
  instance is recycled: after `--recycle-requests` requests or a trap, and
  under `--recycle-requests 0` only at a trap.
- A message carries no responder, so a worker reaches only the workers it
  started: two workers a third started cannot send to each other.
- A typed request carries no `SharedBytes`, so a typed entry that needs one
  takes the `Message` itself.
- A `SharedBytes` is freed once every holder drops it. The host's limit on
  open memory files bounds how many a program holds at once, and a mapping
  covers whole pages.
- `wado test --report-fuel` reports the fuel the test's own instance spent, and
  the regions it measured. A worker's are missing.
- `wado test` sizes how many tests run at once by the memory one takes, and a
  worker's instance is not counted in it. Tests that each start
  `available_parallelism()` workers can hold more instances at once than the
  memory limit carries.
