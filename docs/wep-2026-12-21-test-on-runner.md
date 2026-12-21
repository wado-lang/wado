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

- `wado` → runner: `Hello`, `Load`, `Run`, `Unload`, `Evaluated`
- runner → `wado`: `Hello`, `Loaded`, `Eval`, `Ran`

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

### What changes under `--on`

- The runner runs its tests one at a time, so a device is never shared between
  two tests. A test the runner ran reports its own time on the runner, which
  leaves out the wait for its turn. A test that failed because the runner went
  away reports the time since `wado` sent it.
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

## Known gaps

- No test result is cached under `--on`, so every run reruns every test on the
  device.
- A runner that stops answering without exiting hangs the run. `wado` sets no
  deadline of its own, and the runner's epoch deadline cannot interrupt a call
  blocked in native code, such as one into a PJRT plugin.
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
