# WEP: Cooperative Threads

Status: proposed. It needs
[Handlers Travel in a Context Argument](./wep-2026-12-26-handler-context.md).

## Context

A Wado program can wait for several things at once, but it cannot do two things
at once. A `Selector` waits on many calls and copies, and hands back the first
that is ready. The program then has to be written around that one wait.

Some work does not fit that shape. A script starts a virtual machine, works on
it, and deletes it. While it works, it should also notice a request to end, and
stop the work. The work is ordinary code: loops, calls, waits several functions
deep. To watch for the request in one `Selector`, every wait in that work would
have to know about it, including the waits inside libraries.

What is missing is a second line of execution that waits on its own, and that
can be cancelled. [Termination Requests](./wep-2026-12-25-termination.md) is the
first design built on it: the compiler runs the work on a thread, and cancels it
on a request.

### What the Component Model provides

Cooperative threads are the 🧵 part of the Component Model, described in
`vendor/component-model/design/mvp/Concurrency.md`.

- `thread.new-indirect` makes a thread from a function in a table and one
  integer argument. The thread starts suspended.
- `thread.resume-later` marks it ready to run.
- Only one thread of an instance runs at a time. Another runs only where the
  running one waits or yields.
- A thread made this way does not keep its instance alive. The specification
  clears its "keep-alive" flag by default.

[WASI 0.3.3](https://github.com/WebAssembly/WASI/releases/tag/v0.3.3) includes
them, after a
[vote of the subgroup](https://github.com/WebAssembly/meetings/blob/main/wasi/2026/WASI-12-03.md).
A runtime needs them to be compatible with that version. wasmtime 52 has them
behind `wasm_component_model_threading`, which is off by default and documented
as very incomplete.

Parallel threads are the later 🧵② part. Wado gets parallelism from
[Workers and Messages](./wep-2026-12-04-workers-and-messages.md) instead.

### Do they work with GC values?

Every Wado value lives on the GC heap, so a suspended thread's stack must keep
what it refers to alive. This was tried on wasmtime 52.0.1 on Linux with a
handwritten module, under both the `copying` and the `drc` collector. Up to 200
threads each held references while suspended, as other threads allocated up to
4000 MiB through a 1 MiB heap. No reference was lost or corrupted.

## Decision

### `spawn` starts a thread

A new module, `core:thread`, offers two functions:

```wado
/// Starts `body` on a thread of its own and returns at once.
pub fn spawn<effect E>(body: fn() with E) with E;

/// Lets the other threads that are ready run.
pub fn yield_now();
```

```wado
use { debug_eprintln } from "core:cli";
use { spawn } from "core:thread";
use { MonotonicClock } from "wasi:clocks";

export fn run() with MonotonicClock {
    spawn(|| {
        MonotonicClock::wait_for(1_000_000_000).wait();
        debug_eprintln("a second has passed");
    });
    MonotonicClock::wait_for(2_000_000_000).wait();
}
```

- `spawn` returns before `body` starts. `body` first runs when the spawning
  thread waits or yields.
- Threads switch only where one waits or yields. Code between two such points
  runs without interruption, so a thread needs no lock around it.
- A thread that computes without waiting keeps every other thread from running.
  `yield_now` is for such a loop.
- `spawn` demands the effects of `body`, since it causes them.
- A program ends when its `run` returns, whatever its other threads are waiting
  for. They end there, and their drops do not run.
- A trap in any thread ends the whole program.

### A thread takes a closure it may keep

`body` runs after `spawn` has returned, so it is a closure the callee keeps.
[Second-Class References](./wep-2026-12-22-second-class-references.md#closures)
already says what such a closure may do. It copies the variables it reads, and
it cannot write a variable of the function around it. Threads share state
through a `Shared<T>` or a `global`.

That WEP already treats a suspension point as a call that may write any cell
and any `global`. Threads therefore add no new rule for what a program may
assume after a wait.

### A thread begins with its spawner's handlers

A thread begins with the handlers installed where `spawn` was called, so a mock
covers the threads its body starts. A `with` in one thread never answers an
operation of another. Both follow from passing the handlers as an argument
([Handlers Travel in a Context Argument](./wep-2026-12-26-handler-context.md)):
`spawn` passes its own context to the new thread.

A handler may borrow variables, so a thread must not outlive the `with` that
installed one. Where a `with` ends, it cancels the threads started in its body
that still run, those that such threads started included. It goes on once they
have ended.

### Cancelling a thread runs its drops

Cancellation is cooperative, as it is everywhere in the Component Model. A
cancelled thread stops where it waits or yields, or at the next such point it
reaches. A thread cancelled before its body began never runs it.

From that point the thread leaves every function it is in, innermost first, and
drops what each one holds, as a `return` from each would. The author of the
thread writes nothing for this, and a library does not have to support it. A
drop that itself waits, as that of a copy in flight does, waits as usual.

The Component Model has no built-in that ends one thread, and needs none. The
compiler can wake a waiting thread, and what is missing is leaving its functions.
Wasm exceptions are the candidate for that.

Only a call that may suspend can be where a thread is cancelled. The compiler
therefore adds code for this only where all three hold:

- the program spawns a thread, or its `run`
  [has to be told of a request to end](./wep-2026-12-25-termination.md#how-it-compiles);
- the function holds a value with something to drop;
- while it holds that value, it makes a call that may suspend. A call of a
  function value counts as one unless the compiler knows the function.

### Exceptions stay out of the language

If the compiler uses Wasm exceptions, it uses them only to run drops.

- Wado offers no way to catch one. No syntax, no function of the standard
  library and no attribute can stop an unwinding, observe it, or turn it into a
  value.
- A failure that a program handles is a `Result`, as before.
- A trap at the level of Wado, such as a `panic`, may be implemented as an
  exception. The program still ends, and nothing in it can prevent that.

### A `panic` runs no drops

Only cancellation runs drops this way. A `panic` ends the program without them,
as [the specification](./spec-affine.md) says of every trap.

- Almost any call may panic. Running drops there would put the code for it
  around nearly every value that has one.
- A `panic` is a bug, so the state its drops would read may be broken.
- The program is over, so the host takes back its memory and handles anyway.

What must be cleaned up outside the program even then is the work of another
instance:
[Termination Requests](./wep-2026-12-25-termination.md#which-cleanup-covers-what)
says how.

### How it compiles

`thread.new-indirect` passes one `i32`, which cannot hold a reference. `spawn`
stores the closure in a table of references and passes its index. The function
every thread starts in takes the closure out, frees the slot, and calls it.

A program that never calls `spawn`, and whose `run` has nothing to clean up on a
request to end, imports none of this. It runs on a host without cooperative
threads.

### Alternatives

- A wait that answers "cancelled". Every wait would have to handle it, and a
  library that did not would keep its thread alive.
- Leaving a cancelled thread suspended for good. Its drops would never run, and
  the resources it holds would stay open.
- Asynchronous functions with `async` and `await`. Wado waits without them, and
  adding them would split functions into two kinds.
- Wasm stack switching. It would let Wado schedule its own coroutines, but it is
  a phase 3 proposal, and wasmtime's implementation is unfinished. `spawn` does
  not say what it is built on, so it can move there.
- `shared` threads. They run in parallel, and sharing GC values between them
  needs `shared` GC types, which wasmtime does not implement.

## Roadmap

1. `wado run`, `wado test` and `wado serve` turn cooperative threads on. Done
   when the experiment above is a test of `wado-host`.
2. An investigation of Wasm exceptions. Done when a research document says
   whether wasmtime, the browsers and Node run them beside GC values and
   suspended threads, which traps they cannot stand in for, and what they cost
   in size and speed where nothing is thrown. It compares them with a check
   after each call that may suspend, which returns early once the thread is
   cancelled and needs no exceptions.
3. `core:thread`. Done when a fixture runs two threads that take turns at their
   waits, one shows that `run` returning ends a waiting thread, one shows that
   a mock answers a thread its body started, and one shows that a `with` in one
   thread does not reach another.
4. Cancellation. Done when a fixture shows that the end of a `with` cancels a
   thread waiting in its body, and that the thread's drops run in order.
5. The rules above move to the specification.

## Known gaps

- A thread that computes without ever waiting or yielding cannot be cancelled,
  and keeps the `with` around it from ending.
- A program cannot wait for a thread to finish, cancel one itself, or ask how it
  ended.
- A closure that is kept cannot hold a variable of an affine type, so a
  resource cannot be handed to a thread.
- A host without cooperative threads refuses to load a program that spawns, or
  one that holds a value with an `impl Drop` while its `run` waits. The second
  would run there today.
  The browser and Node, through jco, have not been tried.
- What one thread costs, in memory and time, has not been measured.
