---
name: jco
description: Applies to anything that runs a Wado component through jco, on Node or in a browser. Read this skill every time, rather than relying on memory of it.
---

# Running Wado on Node via jco

jco (bytecodealliance) transpiles a Wasm **component** into JS + core Wasm so it
runs on a plain Wasm engine (V8/Node, browsers) instead of a Component Model
runtime.

## Environment

- **Node 26+ required.** Node 26 (V8 14.6) ships **stable JSPI**
  (`WebAssembly.Suspending`), so no flag is needed; the repo pins `node = "26"`
  in `mise.toml`. Node 24 needs `--experimental-wasm-jspi`; Node 22's older JSPI
  fails (`WebAssembly.Suspending` is not a constructor).
- **`/tmp` pitfall:** outside the repo, `node` may resolve to a system Node 22
  (mise activation is path-scoped). Run inside the repo, or use the pinned
  binary's absolute path.

## Vendor-free pipeline (`tools/jco`)

Released `@bytecodealliance/jco` as a library. `transpile-released.mjs` is a
plain `transpile()` — jco's own `preview3-shim` serves every import a Wado
program makes, and the output links to it through a `node_modules` symlink the
script writes beside the files.

A component whose main module imports from `"extern"` (a `wado-lang:web`
program) is transpiled a second time in jco's `instantiation` mode, as
`<name>.component.js`, and `<name>.js` becomes a loader: it instantiates the
core modules itself, puts `package-web/glue/*.js` (copied beside it as
`web-*.js`) in place of the trapping `extern` imports, and exports what the
plain transpile would.
`mise run test-web-glue` runs two such programs against jsdom.

`run()` can resolve before the shim has written all of stdout. Await
`_shutdown()` from the shim's `cli` module before the process exits.

A program that reads files needs a preopen. Set it before importing the
transpiled module, mapping the guest's `.` to a host directory as
`wado run --dir <dir>::.` does:

```js
import { _shutdown } from "@bytecodealliance/preview3-shim/cli";
import { _setPreopens } from "@bytecodealliance/preview3-shim/filesystem";
_setPreopens({ ".": "/abs/host/dir" });
const m = await import("./out/prog.js");
await m.run.run();
await _shutdown();
```

Import the shim the output links to through its `node_modules` symlink. A
second copy of the shim holds its own preopen table, which the program never
reads.

mise tasks:

```sh
mise run jco-deps                       # npm install released jco under tools/jco
mise run jco-transpile-released foo.wasm [out-dir]
mise run jco-hello-released             # compile + transpile + run hello on Node
mise run jco-bench <program.wado> [runs] # compile -f no-wide-arithmetic, transpile, self-time
```

### Released jco status (verified at 1.44.0)

| Capability                | Status                                                                                                                                                                                            |
| ------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Transpile (GC component)  | ✅ works, `wasi:http/service` included                                                                                                                                                            |
| JSPI                      | ✅ native (Node 26 no flag; Node 24 needs the flag)                                                                                                                                               |
| Wide-arithmetic component | ❌ jco transpiles it, and V8 rejects the opcode → use `-f no-wide-arithmetic`                                                                                                                     |
| Stdout via stream         | ✅ jco's own shim delivers it; `cli._shutdown()` waits for the last of it                                                                                                                         |
| Filesystem read stream    | ✅ reads through a preopen set with `_setPreopens` (zlib benchmark verified)                                                                                                                      |
| Reusing an instance       | ✅ one instance of `example/http_bin.wado` answers calls in turn and ten at once                                                                                                                  |
| Synchronous library       | ✅ a call skips the task machinery where the component holds no async function, stream or future (`perfSyncFastPath`); the transpile result's `syncFastPathBlocker` says why one does not qualify |

## wide-arithmetic (`-f no-wide-arithmetic`)

Wado emits the Wasm wide-arithmetic proposal (`i64.mul_wide_u/s`, `i64.add128`,
`i64.sub128`) for float formatting (`core:prelude/fpfmt.wado`) and `i128`. **No
V8 implements it** (checked through Node 26; no flag, `--wasm-staging` no help),
so any component containing those opcodes fails `WebAssembly.compile` with
`invalid numeric opcode: 0xfc16`.

`-f no-wide-arithmetic` rewrites each such builtin call, before NIR, to a
32-bit-limb software form in `core:rt` (`i64_mul_wide_u_soft` and so on;
`wado-compiler/src/lower/wide_arith.rs`). NIR and WIR then show ordinary calls,
which the optimizer inlines. **Compile every Node-bound Wado program with this
flag** — a bare `println` of a float needs it.

## WASI shims

BA ships a `preview3-shim` implementing P3 `cli` / `clocks` / `filesystem` /
`http`, with a browser build beside the Node one. A plain `jco transpile` wires
it, and stdout, float formatting, `wasi:random`, `MonotonicClock` and an HTTP
`handle` all run through it unaided. The playground takes `cli` and `filesystem`
from its browser build, and `clocks`, `random`, `webgpu` and `core:message` from
hand-written modules (`wado-playground/web/shims/`).

A hand-written clock is where precision goes missing: `system-clock.now` is an
instant carrying sub-second nanoseconds, and `get-resolution` a bare duration.

## Benchmarking on Node

`mise run jco-bench <program.wado> [runs]` records the program's profile if it
has a `#[workload]`, compiles with `-f no-wide-arithmetic`, transpiles via the
released pipeline, and runs the program self-timed `runs` times (default 3; keep
the best). The benchmark programs already self-time via `core:benchmark` +
`MonotonicClock` and print their own throughput line, so no host timing is
needed.

`JCO_PREOPEN` names the host directory granted as the program's `.` (default:
the repository root). The benchmarks read their data relative to `benchmark/`:

```sh
mise run jco-bench benchmark/mandelbrot/mandelbrot.wado
JCO_PREOPEN=benchmark mise run jco-bench benchmark/zlib/zlib_bench.wado
```

| Benchmark       | Wado on Node (jco) | Wado on wasmtime        |
| --------------- | ------------------ | ----------------------- |
| mandelbrot      | ~4.0 M px/s        | ~4.2 M                  |
| sieve           | ~150 M numbers/s   | ~64 M (V8 ~2.3× faster) |
| fts             | ~12 M conv/s       | —                       |
| zlib compress   | ~65 MB/s           | —                       |
| zlib decompress | ~220 MB/s          | —                       |

The Node column is `mise run jco-bench <program.wado>` as above; the wasmtime
column is `mise run -C benchmark all-wado <name>`.

Compute throughput on V8 lands within ~5–10% of wasmtime (sieve is much faster
on V8). Numbers are indicative on a noisy cloud VM; keep best-of-3.

The other filesystem benchmarks (json-{twitter,canada,catalog}, sqlite-parse,
syntax-highlight, cbor) load their data the same way, outside the timed loop,
but have not been run on Node yet.

## Debugging jco runtime errors

Transpiled output is one large JS file. Useful canonical-builtin → JS mappings:

| Wasm builtin          | jco JS function                                      | Notes             |
| --------------------- | ---------------------------------------------------- | ----------------- |
| `stream.write`        | `streamWrite()`                                      | JSPI Suspending   |
| `stream.read`         | `streamRead()`                                       | JSPI Suspending   |
| `canon lower (async)` | `_lowerImportBackwardsCompat()`                      | JSPI Suspending   |
| `task.return`         | `taskReturn()`                                       |                   |
| `future.new` (lift)   | `_genStreamHostInjectFn` / `createReadableStreamEnd` | host→guest wiring |

### Techniques

- **Catch swallowed errors** — jco's async machinery loses errors as unhandled
  rejections:

  ```js
  process.on('unhandledRejection', e => { console.error('UNHANDLED:', e); process.exit(1); });
  ```
- **`JCO_DEBUG=1 node run.mjs`** — verbose trace of every instruction/trampoline,
  from output transpiled with `runtimeProfile: "debug"`; the default leaves it out.
  A trailing `[ComponentAsyncState#suspendTask()]` with no progress = a
  rendezvous deadlock.
- **Inject logging** by string-replacing a function header in the transpiled JS.
- **Timeout hangs**: `timeout 12 node run.mjs` so a deadlock doesn't wedge.

### Common error patterns

| Error                                                                                     | Likely cause                                                                                   |
| ----------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------- |
| `invalid numeric opcode: 0xfc16`, or `wide arithmetic support is not enabled` (transpile) | Wide-arithmetic — recompile with `-f no-wide-arithmetic`                                       |
| `WebAssembly.Suspending is not a constructor`                                             | Node < 24, or Node 22 picked up outside the repo (use Node 26)                                 |
| `FutureReadableEnd is not defined`                                                        | Future-end classes not injected (run via `transpile-released.mjs`)                             |
| stdout empty or missing lines                                                             | The runner exits before the shim has written it all (await the shim's `cli._shutdown()`)       |
| Bare `unreachable` from a program that reads files                                        | No preopen set (`_setPreopens`), or a path outside it; the panic message is lost with the exit |
| Hang / timeout                                                                            | JSPI Suspending missing on a trampoline, or a stream rendezvous deadlock                       |
