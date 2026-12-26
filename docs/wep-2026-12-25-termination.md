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
drops. WASI has no interface for it.

As with [`core:process`](./wep-2026-10-21-core-process.md), Wado is the one to
propose it. This WEP therefore designs the WIT as a WASI proposal, and it holds
no word that only one operating system has.

## Decision

### The program waits for the request

The interface is one function:

```wit
interface termination {
    /// Why the program is asked to end.
    enum reason {
        /// The user interrupted it, as with Ctrl-C.
        interrupt,
        /// Something outside asked it to end.
        terminate,
        /// The terminal or session it ran in is going away.
        hangup,
    }

    /// Waits until the program is asked to end.
    ///
    /// A request that arrives while a call is waiting completes the call, and
    /// the host does not end the program for that request. With no call
    /// waiting, a request does what it does to a program that does not import
    /// this interface.
    ///
    /// The host may end the program at any later moment: on another request, or
    /// when the program takes too long. A host that never asks a program to end
    /// never completes the call.
    wait-for-request: async func() -> reason;
}
```

A program waits on a thread of its own, so its main work does not change:

```wado
use { exit, Exit } from "core:cli";
use { cmd, Process } from "core:process";
use { Termination } from "core:termination";
use { spawn } from "core:thread";

export fn run() with (Process, Termination, Exit) {
    let name = "bench-1";
    spawn(|| {
        Termination::wait_for_request().wait();
        delete_vm(name);
        exit(130);
    });
    create_vm(name);
    work(name);
    delete_vm(name);
}

fn create_vm(name: String) with Process {
    cmd`gcloud compute instances create ${name}`.status().unwrap();
}

fn work(name: String) with Process {
    cmd`gcloud compute ssh ${name} --command=./bench.sh`.status().unwrap();
}

fn delete_vm(name: String) with Process {
    cmd`gcloud compute instances delete ${name} --quiet`.status().unwrap();
}
```

If no request comes, `run` returns and the waiting thread ends with it.

- Waiting is what declares that the program handles the request. There is no
  registration to forget or to undo, and dropping the call withdraws it.
- A library can do this without the program around it knowing. If several calls
  wait, one request completes them all.
- It is an `async func` and not a `future`, as `wait-for` in `wasi:clocks` is.
  Nothing happens before the call and nothing is left after it.
- There is no signal number, no grace period, and no way to ask whether the host
  supports it. A program could do nothing useful with any of them.
- `reason` lets a program choose its exit status, or treat Ctrl-C apart from a
  request to stop.

`core:process` has the sending side: `child.terminate` asks a child to end, and
a child that is a Wado program receives the request here.

### The second request ends the program

This is what `wado run` does:

1. The first request that a call is waiting for completes that call. The host
   prints `shutting down ...` to stderr.
2. The next request ends the program at once, whether or not it waits again.

The message tells the user that Ctrl-C was received, and a second Ctrl-C is
always a way out of a cleanup that hangs. There is no time limit, since only the
program knows how long its cleanup takes.

A program that never waits ends on the first request, with no message.

### What each platform sends

| Reason      | Unix      | Windows            |
| ----------- | --------- | ------------------ |
| `interrupt` | `SIGINT`  | `CTRL_C_EVENT`     |
| `terminate` | `SIGTERM` | `CTRL_BREAK_EVENT` |
| `hangup`    | `SIGHUP`  | `CTRL_CLOSE_EVENT` |

Windows ends a program about five seconds after `CTRL_CLOSE_EVENT`, whatever the
program does. `CTRL_BREAK_EVENT` reaches only programs in the sender's console.
`TerminateProcess`, like `SIGKILL`, cannot be noticed.

### What it cannot promise

- Threads take turns, so the request is noticed only when the main work waits.
  `yield_now` in a long computation lets it be noticed there.
- The main work goes on whenever the cleanup waits. In the example, `create_vm`
  may still be running when `delete_vm` starts. A program must write a cleanup
  that is right at any moment, and that may run beside the ordinary one.
- `run` may return while the cleanup waits, and
  [every other thread ends with it](./wep-2026-12-25-cooperative-threads.md#spawn-starts-a-thread).
  The rest of the cleanup then does not run, and neither does the `exit(130)` of
  the example. The program has the exit status of an ordinary run. Whatever the
  cleanup must undo, the ordinary code has to undo as well before `run` returns,
  as the example does with `delete_vm`.
- A trap, `SIGKILL` and a power failure run no cleanup. A resource that costs
  money still needs a limit of its own, such as the longest time a virtual
  machine may run.

This was tried on wasmtime 52.0.1 on Linux, with a real `SIGINT` and a
handwritten module. Work that waited gave way to the cleanup at once. Work that
only computed ran to its end, and with a yield in its loop it gave way at once.

### Which cleanup covers what

A termination request is one of several ways a program can end early. Each has
its own cleanup:

| What happens                                  | What cleans up                        |
| --------------------------------------------- | ------------------------------------- |
| The work ends, or answers an `Err`            | ordinary code, and `Drop`             |
| Ctrl-C, or a request to stop                  | the thread that waits for the request |
| A bug in the work: a `panic`, any other trap  | the program that runs it in a worker  |
| A bug in the cleanup, `SIGKILL`, a power loss | a limit held by the resource itself   |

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

### Where it ships

It ships as `core:termination@0.1.0`, as `core:process` ships its interface.
Claiming `wasi:` before the subgroup adopts it would promise what Wado cannot
keep. On adoption only the namespace changes, and `wasi:cli` is its natural
home.

### Alternatives

- A signal handler that interrupts the program. It runs between any two
  instructions, where values are half written.
- An exported function that the host calls. The program would have to keep what
  the cleanup needs in globals, and a library could not provide it alone.
- Ending the instance and running the cleanup in a new one. WIT has no way to
  say so, and the new instance knows nothing the old one did.
- Cancelling the call of `run`. It carries no reason, and the host cannot tell
  whether the program handles it.
- A function that asks whether a request has come. Every loop and every wait in
  the program would have to ask.

## Roadmap

1. The WIT and `core:termination`, served by `wado run`. Done when tests send a
   program one request and see its cleanup finish, send two and see it end at
   once, and send one to a program that does not wait.
2. `wado run` on Windows. Done when the same tests pass with Ctrl-C and
   Ctrl-Break.
3. The proposal to WASI. Done when it is presented to the subgroup.

## Known gaps

- While an unconfined child holds the terminal, Ctrl-C reaches the child alone.
  The program gets no request, and sees the child end by an interrupt.
- `wado serve` ends on its own when asked to. What a service's call of
  `wait-for-request` receives is undecided.
- What a program under `wado test` receives is undecided. A test can install a
  handler for `Termination`.
