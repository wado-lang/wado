# Running Tests on a Runner's Host

## Context

Some tests can only pass on a host other than `wado`'s own. Loam's conformance
tests call `wado-lang:pjrt` or `wasi:webgpu`, and only the runners serve those:
`wado-run-pjrt` from a PJRT plugin, and `wado-run-webgpu` from wgpu. Under a
plain `wado test`, such an import is defined as a trap, so the test fails
wherever it reaches the device.

A runner is a separate binary, and has to stay one:

- `wado-run-webgpu` is a Cargo workspace of its own, so nothing at the
  repository root builds wgpu. Its `wasi-webgpu-wasmtime` lags wasmtime's
  releases, so nothing between a runner and `wado` may depend on wasmtime's
  version.
- A runner builds `wado-host` without its `toolchain` feature, so it holds no
  compiler. Linking one in would add to every CI and local build of a runner.

`wado test` itself is more than a loop over test exports. It discovers files,
compiles them, keeps the test cache, judges each outcome (`#[expect_trap]`,
`#[TODO]`, timeouts), reports in three formats, and compiles each program a test
hands to `core:eval`. A runner that reimplemented any of this would drift from
`wado test`.

## Decision

### `wado` keeps the run, and the runner runs the tests

`wado test --on <command>` starts `<command>` once for the run, with
`--test-protocol` and `wado test`'s choices after it. `<command>` is split at
whitespace, so `--on "wado run-pjrt --plugin p.so"` works.

| `wado` keeps                      | The runner does                         |
| --------------------------------- | --------------------------------------- |
| discovery, compile, reporting     | loads each component on its own host    |
| judging each test's end           | runs each test export, with its timeout |
| compiling and running `core:eval` | sends each `eval` call back to `wado`   |

How a test runs, including its deadline, its clock that leaves out `eval`, and
how it ended, is one function in `wado_host::test_run`. `wado` and every runner
call it, so a test runs the same way on every host. Each runner's store data
embeds a `TestParts`, which holds the test's coverage and fuel state and its
handle on `core:eval`.

### The protocol

`wado_host::test_protocol` defines it. Each message is one CBOR item behind its
length, a big-endian `u32`, over the runner's stdin and stdout.

- `wado` → runner: `Hello`, `Alive`, `Load`, `Run`, `Unload`, `Evaluated`
- runner → `wado`: `Hello`, `Alive`, `Ready`, `Loaded`, `Eval`, `Ran`

The encoding is `minicbor-serde`, so the messages are plain serde types. A
component travels whole, as its Wasm bytes, and the runner compiles it with its
own wasmtime. No wasmtime artifact crosses the pipe, and a runner needs nothing
but the pipe, which also leaves room for a runner on another machine.

Messages carry no field numbers and no compatibility rules. Both ends must be
the same Wado version. Each side sends its `CARGO_PKG_VERSION` in `Hello`, and
any difference is refused before a test runs. A message may therefore change
shape freely between versions. Two builds that share a version string but come
from different commits can still disagree during development. That is
accepted: the end that cannot decode a message reports that the other broke
the protocol, with the decoder's error.

Each kind of request either end waits on goes through a `Pending`. Once the
other end is gone, it answers every waiting request, and every later one, with
why. A runner that exits or breaks the protocol fails what waits on it with that
reason instead of hanging the run, and so does a panic in the runner, which
exits it. A panic in `wado`, including one answering an `eval`, ends the run.

### Every wait has a deadline

Neither end trusts the pipe to report the other gone. Over a relay such as
`ssh`, a lost network delivers no end of file, and a test blocked in a native
call, such as one into a PJRT plugin, is beyond the runner's own epoch
deadline. So nothing either end waits on is unbounded.

- Each end sends `Alive` every 5 s, and gives the other up after 15 s with no
  byte at all. This catches a lost link, even while a long test runs or the
  runner waits for `wado` to compile the next file. A large component still
  arriving is not silence.
- Each request's deadline counts from the start of its send, so a transfer that
  stalls or crawls is bounded too. `wado` sends one load or test
  at a time, so none waits in the runner's queue while its clock runs. The
  runner runs one thing at a time anyway, so this costs only the overlap of the
  next transfer with the current test.
- A runner answers `Hello` before it sets up its host, which may fetch a PJRT
  plugin, and says `Ready` once it has. `wado_host::runner::command_line`
  greets before it calls a runner's own code, so no runner can set up first.

| Request              | Who waits | Deadline                                    |
| -------------------- | --------- | ------------------------------------------- |
| `Hello`              | both      | 30 s                                        |
| `Hello` → `Ready`    | `wado`    | 10 min, the runner's setup                  |
| `Load` → `Loaded`    | `wado`    | 5 min, the runner's compile                 |
| `Run` → `Ran`        | `wado`    | the test's timeout + 10 s, less its `eval`s |
| `Eval` → `Evaluated` | runner    | 5 min, `wado`'s compile and run             |

A test's own `eval` calls stop the clock of its `Run` deadline on both ends; an
`Eval` says whether the test or one of its workers made it. Each value is one
constant in `wado_host::test_protocol`, not an option. They are first guesses,
to revisit once there are more users than Loam.

Past a deadline, `wado` gives the runner up. It kills the runner and closes the
runner's stdin, so a runner behind a wrapper the kill does not reach reads the
end of its input. A test that missed its deadline reports as timed out, as
under a plain `wado test`, and every other load and test waiting fails with
why. From then on nothing of `wado`'s waits on the runner.

Each end beats and watches the other from `Hello` on, the runner's setup
included. Once `wado` is gone, by end of file, silence, a failed write or a
missed `eval`, the runner exits at once, even with a test still blocked in a
native call. It runs no exit handlers, since a GPU driver's deadlock with a
call still in the driver.

### What changes under `--on`

- The runner runs its tests one at a time, so a device is never shared between
  two tests. A test the runner ran reports its own time on the runner. A test
  that failed because the runner went away reports the time since `wado` began
  waiting for its turn.
- No test result is read from the test cache or recorded to it, since a pass
  on one host says nothing of another. Compiled components and `core:eval`
  outcomes are cached as under a plain `wado test`.
- `--profile` is refused, because it samples a guest in `wado`'s own engine.
- `--no-run` is refused, because there is nothing to run.
- `-O`, `--log-level` and the runtime knobs reach the runner as flags.

### `core:eval` from a test on a runner

The program a test evaluates compiles and runs in `wado`, as under a plain
`wado test`, so an import of a device comes back as `Unavailable`. Where it is
to run is decided: on the runner, reaching the runner's device imports and no
filesystem or network. The roadmap's first item builds that.

### Not chosen

- A runner holding the compiler would run `wado test` whole. That brings the
  compiler into every runner's build, `wado-run-webgpu`'s separate workspace
  included, so CI and every local build would compile it once more.
- Field numbers, or Protocol Buffers, would let two versions talk. Refusing
  every other version is safer, and leaves nothing to keep compatible.

## Roadmap

1. Evaluate on the runner. An `eval` program runs on the runner, with the
   runner's device imports and no filesystem or network, and its cached outcome
   is keyed by the host. Done when a test on `wado-run-pjrt` can `eval` a
   program that reaches the device.
2. Start the runner afresh. A runner given up for a missed deadline now ends
   the run's other tests too, each failing with the reason. Instead, `wado`
   starts the runner again, and the tests left run on it. Done when a run in
   which one test blocks the runner reports every other test as it ran.

## Known gaps

- No test result is cached under `--on`, so every run reruns every test on the
  device.
- `<command>` is split at whitespace with no quoting, so neither the runner's
  path nor an argument to it may hold a space.
- A runner runs one test at a time, even where its device could run several.
- Every `Load` sends the whole component, even one the runner already holds.
- `wado` has no transport of its own to another machine. A command that relays
  the pipe, such as `ssh`, reaches a runner on a TPU node. The runner needs no
  copy of the source, since it runs the Wasm bytes it was sent and the source
  path reaches the guest only as its argument. Each `Load` names the grants by
  their paths on `wado`'s machine, though, and the runner opens those
  directories on its own.
- A run sends every file to the one runner it names, so one run cannot cover
  the CPU, the GPU and a TPU.
