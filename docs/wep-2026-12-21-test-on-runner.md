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

`wado test --on <command>` starts `<command>` for the run, with
`--test-protocol` and `wado test`'s choices after it, and again each time it
gives the runner up. `<command>` is split at
whitespace, so `--on "wado run-pjrt --plugin p.so"` works.

| `wado` keeps                           | The runner does                         |
| -------------------------------------- | --------------------------------------- |
| discovery, compile, reporting          | loads each component on its own host    |
| judging each test's end                | runs each test export, with its timeout |
| compiling `eval` programs, their cache | runs each `eval` program                |

How a test runs, including its deadline, its clock that leaves out `eval`, and
how it ended, is one function in `wado_host::test_run`. `wado` and every runner
call it, so a test runs the same way on every host. Each runner's store data
embeds a `TestParts`, which holds the test's coverage and fuel state and its
handle on `core:eval`.

### The protocol

`wado_host::test_protocol` defines it. Each message is one CBOR item behind its
length, a big-endian `u32`, over the runner's stdin and stdout.

- `wado` → runner: `Hello`, `Alive`, `Load`, `Run`, `Unload`, `Evaluated`
- runner → `wado`: `Hello`, `Alive`, `Ready`, `Loaded`, `Eval`, `EvalRan`, `Ran`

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

| Request                 | Who waits | Deadline                                    |
| ----------------------- | --------- | ------------------------------------------- |
| `Hello`                 | both      | 30 s                                        |
| `Hello` → `Ready`       | `wado`    | 10 min, the runner's setup                  |
| `Load` → `Loaded`       | `wado`    | 5 min, the runner's compile                 |
| `Run` → `Ran`           | `wado`    | the test's timeout + 10 s, less its `eval`s |
| `Eval` → `Evaluated`    | runner    | 5 min, `wado`'s compile and wait for a CPU  |
| `Evaluated` → `EvalRan` | `wado`    | 5 min, the runner's compile and run         |

A test's own `eval` calls stop the clock of its `Run` deadline on both ends; an
`Eval` says whether the test or one of its workers made the call. Each value is
one constant in `wado_host::test_protocol`, not an option. They are first
guesses, to revisit once there are more users than Loam.

Past a deadline, `wado` gives the runner up. It kills the runner and closes the
runner's stdin, so a runner behind a wrapper the kill does not reach reads the
end of its input. A test that missed its deadline reports as timed out, as
under a plain `wado test`. The tests left run on the runner started again, as
the next section says.

Each end beats and watches the other from `Hello` on, the runner's setup
included. Once `wado` is gone, by end of file, silence, a failed write or a
missed `eval`, the runner exits at once, even with a test still blocked in a
native call. It runs no exit handlers, since a GPU driver's deadlock with a
call still in the driver.

### A runner given up is started again

One test must not decide how the others go. A plugin's fault ends its whole
process, and a call that never returns blocks it, so a runner may be lost to any
test. `wado` gives the runner up when it misses a deadline, goes silent, exits
or breaks the protocol, and then:

1. The load or test the runner was on fails, and is not tried again, since it
   may be what the runner was lost to.
2. The next load or test starts the runner again. `wado` first finishes each
   program it was compiling for the old process, then waits up to 10 s for that
   process to exit, and prints a warning with why the runner was given up. One
   that does not exit, such as one stuck in a driver's call, may still hold the
   device, so the runner is not started again.
3. A module the old process held is loaded again when a test of it next runs.

A runner found lost between two tests, such as to a program that a finished test
left running, fails neither. The warning is all that reports it. A test handed
over before `wado` sees that the runner exited fails, though it never ran.

A runner that does not start again fails everything left with both reasons, and
is not tried any more. There is no other limit on starts, since each load or
test starts the runner at most once.

### What changes under `--on`

- The runner runs its tests one at a time, so a device is never shared between
  two tests. A test the runner ran reports its own time on the runner. A test
  that failed because the runner went away reports the time since `wado` began
  waiting for its turn.
- No test result is read from the test cache or recorded to it, since a pass
  on one host says nothing of another. Compiled components are cached as under
  a plain `wado test`, and `core:eval` outcomes as the next section says.
- `--profile` is refused, because it samples a guest in `wado`'s own engine.
- `--no-run` is refused, because there is nothing to run.
- `-O`, `--log-level` and the runtime knobs reach the runner as flags.

### `core:eval` from a test on a runner

A program a test evaluates runs on the runner, as the test does, so a test can
generate a program for a device and check it there:

1. The runner sends the source with `Eval`.
2. `wado` looks the outcome up in its cache, and compiles the program where it
   is not there. `Evaluated` carries the outcome where it is settled, by the
   cache or by a compile that failed, and otherwise the compiled component.
3. The runner runs the component on its own host, sends the outcome to `wado`
   with `EvalRan`, for the cache, and gives it to the test.

An evaluation is a task of the runner's own, since its caller may end in the
middle of one: a worker does whenever its test ends. A program whose caller has
ended before the runner starts it does not run, and `EvalRan` says so. One
already started goes on past the `Ran` of its test, whose deadline does not
count it. Only the end of the runner itself cuts it short. `wado` hands over no
load or test until it has ended, so no two tests ever share the device.

The program reaches what it does under a plain `wado test`
([WEP: Eval](./wep-2026-09-26-eval.md)), plus the runner's device: no file, no
network and no environment. An import of any of those comes back as
`Unavailable`. One type, `ProgramRunner` in `wado_host::eval_program`, runs the
program on every host, under the same fuel and memory ceiling.

The cache key covers the host too. A runner names it in `Ready`: its own
binary, by size and modification time, and its device. That is the plugin's
file for `wado-run-pjrt`, and for `wado-run-webgpu` the machine's adapters, each
with its driver, and which one `--gpu-adapter` pins.

Only a program that exited with 0 has its outcome cached. A device can fail for
a reason of its own, such as another process holding it, and a cached failure
would outlive that reason. A compile that failed is cached as ever, since no
device took part in it.

### Not chosen

- A runner holding the compiler would run `wado test` whole. That brings the
  compiler into every runner's build, `wado-run-webgpu`'s separate workspace
  included, so CI and every local build would compile it once more.
- Field numbers, or Protocol Buffers, would let two versions talk. Refusing
  every other version is safer, and leaves nothing to keep compatible.

## Known gaps

- No test result is cached under `--on`, so every run reruns every test on the
  device.
- The key of a cached `eval` outcome leaves out the runner's environment, the
  machine it is on, and on `wado-run-pjrt` the hardware behind the plugin. A
  variable the device's library reads, such as `XLA_FLAGS`, changes no key, and
  neither does another accelerator under the same plugin file. Two machines
  reached over a relay share a key where the runner's binary and what it names
  as its device are alike. An outcome cached in one such setting answers in the
  other. A run under `--no-cache` reads no such outcome, but still caches its
  own for later runs.
- On `wado-run-pjrt`, an evaluated program opens a PJRT client of its own while
  the test may hold one. XLA's CPU plugin allows that. A TPU's is untried.
- `<command>` is split at whitespace with no quoting, so neither the runner's
  path nor an argument to it may hold a space.
- Before it starts the runner again, `wado` waits for the process it started. A
  runner behind a wrapper that does not `exec` it, or behind `ssh`, may still be
  exiting then, and may still hold the device.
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
