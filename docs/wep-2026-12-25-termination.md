# WEP: Termination Requests

Status: proposed. It needs
[Cooperative Threads](./wep-2026-12-25-cooperative-threads.md).

## Context

A script starts something outside itself, works on it, and cleans it up. A
script that runs a benchmark on a cloud TPU creates a virtual machine, runs the
benchmark, and deletes the machine. If the user presses Ctrl-C during the
benchmark, the script ends at once. The machine stays, and is billed.

A native program handles this with a signal handler. A Wado program has nothing
to use. `Drop` does not help, because a program ended from outside runs no
drops. WASI does not say how a command is asked to end.

As with [`core:process`](./wep-2026-10-21-core-process.md), Wado is the one to
propose it. This WEP therefore designs what a host and a command agree on as a
WASI proposal, and that agreement holds no word that only one operating system
has.

## Decision

### A request to end cancels `run`

A host asks a command to end by cancelling its call of `wasi:cli/run`. This adds
no interface. The Component Model already has the operation, and says what it
means in `vendor/component-model/design/mvp/Concurrency.md`:

> Cancellation is _cooperative_, delivering a _request_ for cancellation and then
> allowing the subtask to continue executing for an arbitrary amount of time
> (calling imports, performing I/O and everything else) until the subtask decides
> to call `task.cancel` to confirm the cancellation or, for whatever reason, call
> `task.return` as-if there had been no cancellation.

The host therefore learns when the cleanup has finished, and ends the program
then. A component that calls another passes the request on in the same way, in
the order it needs.

### A Wado program cleans up by `Drop`

The compiler turns the cancellation of `run` into the
[cancellation of a thread](./wep-2026-12-25-cooperative-threads.md#cancelling-a-thread-runs-its-drops).
The work stops where it waits, and drops what each function holds, innermost
first. A program states its cleanup once, for every way out of the scope:

```wado
use { eprintln, Stderr } from "core:cli";
use { cmd, Process } from "core:process";

/// A virtual machine, deleted where its owner's scope ends.
affine struct Vm {
    name: String,
}

impl Vm {
    fn create(name: String) -> Vm with Process {
        let vm = Vm { name };  // first, so a creation cut short is undone too
        cmd`gcloud compute instances create ${vm.name}`.status().unwrap();
        return move vm;
    }
}

impl Drop for Vm {
    fn drop(self) {
        if let Err(e) = cmd`gcloud compute instances delete ${self.name} --quiet`.status() {
            eprintln(`${self.name} is still there: ${e}`);
        }
    }
}

export fn run() with (Process, Stderr) {
    let vm = Vm::create("bench-1");
    if let Err(e) = cmd`gcloud compute ssh ${vm.name} --command=./bench.sh`.status() {
        eprintln(`${e}`);
    }
}
```

- Nothing in the program names the request, and there is no module to import.
- A library cleans up in the same way, and the program around it need not know.
- The work has stopped before the cleanup begins, so the two never run beside
  each other.
- A drop that waits, as this one does, waits as usual. A request that comes
  during a drop does not cut it off, and the cleanup runs once.
- The program cannot ask why it ends, or whether a request has come.

`core:process` has the sending side: `child.terminate` asks a child to end, and
a child that is a Wado program is cancelled here.

### The second request ends the program

This is what `wado run` does:

1. The first request cancels `run`. The host prints `shutting down ...` to
   stderr.
2. The next request ends the program at once.

The message tells the user that Ctrl-C was received, and a second Ctrl-C is
always a way out of a cleanup that hangs. There is no time limit, since only the
program knows how long its cleanup takes.

A program that cannot be told of a cancellation ends on the first request, with
no message. The host can tell from the component: only a `run` lifted with a
`callback` receives one.

The host chooses the exit status, since it knows what the request was. A
cancelled `run` ends the program with the status the platform gives that request,
such as 130 for Ctrl-C. A `run` that returns after the request ends with its own
status.

### What each platform sends

Each of these is a request to end:

| Request                    | Unix      | Windows            |
| -------------------------- | --------- | ------------------ |
| The user interrupts it     | `SIGINT`  | `CTRL_C_EVENT`     |
| Something asks it to end   | `SIGTERM` | `CTRL_BREAK_EVENT` |
| Its terminal is going away | `SIGHUP`  | `CTRL_CLOSE_EVENT` |

Windows ends a program about five seconds after `CTRL_CLOSE_EVENT`, whatever the
program does. `CTRL_BREAK_EVENT` reaches only programs in the sender's console.
`TerminateProcess`, like `SIGKILL`, cannot be noticed.

### How it compiles

The Component Model delivers a cancellation only to a task lifted with a
`callback`, while that task waits in its event loop. Wado lifts `run` without
one, so that it can wait anywhere, and such a task is never told.

A `run` that must be told is therefore split in two:

- The task itself is lifted with a `callback`. It starts the body on a
  cooperative thread and waits in its event loop.
- When the cancellation arrives, it cancels that thread. Once the thread has
  dropped what it held, the task confirms with `task.cancel`.

The compiler does this only where the body may hold a value with an `impl Drop`
while it makes a call that may suspend. Any other `run` has nothing to clean up,
since the host takes back its handles and its memory. It is lifted without a
`callback`, and ends on the first request.

wasmtime 52 lets one component cancel its call of another, but offers a host no
function to cancel a call of its own
([bytecodealliance/wasmtime#11833](https://github.com/bytecodealliance/wasmtime/issues/11833)).
Until it does, `wado run` puts the program inside a small component that calls
`run`, waits for the request, and cancels the call.

This was tried on wasmtime 52.0.1 on Linux, with a handwritten component of this
shape and a cleanup that waits:

| `run` is lifted    | The request comes  | What happened                                      |
| ------------------ | ------------------ | -------------------------------------------------- |
| with a `callback`  | during the work    | the work stopped at once, and the cleanup finished |
| with a `callback`  | during the cleanup | the cleanup finished, and ran once                 |
| with a `callback`  | never              | `run` returned as usual                            |
| without a callback | during the work    | the work ran to its end, and was never told        |

### What it cannot promise

- Threads take turns, so the request is noticed only when the work waits.
  `yield_now` in a long computation lets it be noticed there.
- What the work had asked of something outside may still take effect. In the
  example, the cloud may go on creating the machine as the program asks to
  delete it.
- A trap, `SIGKILL` and a power failure run no cleanup. A resource that costs
  money still needs a limit of its own, such as the longest time a virtual
  machine may run.

### Which cleanup covers what

A termination request is one of several ways a program can end early. Each has
its own cleanup:

| What happens                                  | What cleans up                       |
| --------------------------------------------- | ------------------------------------ |
| The work ends, or answers an `Err`            | `Drop`                               |
| Ctrl-C, or a request to stop                  | `Drop`                               |
| A bug in the work: a `panic`, any other trap  | the program that runs it in a worker |
| A bug in the cleanup, `SIGKILL`, a power loss | a limit held by the resource itself  |

A `panic` [runs no drops](./wep-2026-12-25-cooperative-threads.md#a-panic-runs-no-drops).
A program that must clean up even then runs the work in a
[worker](./spec-workers.md) and keeps the cleanup to itself:

```wado
use { cmd, Process } from "core:process";
use { spawn_typed, Worker } from "core:worker";

export fn run() with (Process, Worker) {
    let name = "bench-1";
    cmd`gcloud compute instances create ${name}`.status().unwrap();
    let done = spawn_typed(work).unwrap().request(&name).wait();
    cmd`gcloud compute instances delete ${name} --quiet`.status().unwrap();
    done.unwrap();
}

fn work(name: String) -> Result<i32, String> with Process {
    let status = cmd`gcloud compute ssh ${name} --command=./bench.sh`.status();
    return status.map(|_| 0).map_err(|e| `${e}`);
}
```

A worker is another instance. A trap ends the worker, and `request` answers an
`Err`. The cleanup then runs in an instance the bug never touched. This also
covers the traps Wasm raises itself, which a Wasm exception handler does not
catch. The work takes and returns only values that can be serialized.

To clean up on a request as well, such a program holds the machine in the `Vm`
above.

### What Wado proposes to WASI

The proposal is a paragraph in the documentation of `wasi:cli/run`: a host asks
a command to end by cancelling the call, and a command that has cleaned up
confirms it. No type and no function changes, so a component that ignores the
request stays valid.

### Alternatives

- A signal handler that interrupts the program. It runs between any two
  instructions, where values are half written.
- A function that waits for the request, called on a thread of its own. The work
  goes on beside the cleanup. Where several libraries wait, the first to end the
  program cuts off the others. `run` may return before the cleanup is over. It
  would carry the reason, which matters for little but the exit status.
- `at_exit`. What is registered there has to be withdrawn once the work has
  cleaned up after itself, and the work goes on beside a cleanup that waits.
- An exported function that the host calls. The program would have to keep what
  the cleanup needs in globals, and a library could not provide it alone.
- Ending the instance and running the cleanup in a new one. WIT has no way to
  say so, and the new instance knows nothing the old one did.
- A function that asks whether a request has come. Every loop and every wait in
  the program would have to ask.

## Roadmap

1. Cancellation of a thread, on the
   [roadmap of Cooperative Threads](./wep-2026-12-25-cooperative-threads.md#roadmap).
2. A `run` lifted with a `callback` where it has something to clean up, and
   `wado run` cancelling it. Done when tests send a program one request and see
   its drops finish, send two and see it end at once, and send one to a program
   with nothing to clean up.
3. `wado run` on Windows. Done when the same tests pass with Ctrl-C and
   Ctrl-Break.
4. The proposal to WASI. Done when it is presented to the subgroup.

## Known gaps

- A thread that is not bound to a `with` ends with `run`, and its drops do not
  run, whether `run` returned or was cancelled.
- A component lifted with a `callback` that ignores the cancellation takes two
  requests to end, though it cleans up nothing.
- While an unconfined child holds the terminal, Ctrl-C reaches the child alone.
  The program gets no request, and sees the child end by an interrupt.
- `wado serve` ends on its own when asked to. Whether it cancels the requests it
  is answering is undecided.
- A program built with `wado exe`, or run by another runtime, cleans up only if
  that host cancels `run`.
- A test cannot send a request to the program it tests.
