# Wado Browser Playground

Compile **and** run Wado, or read a module's documentation, entirely in the
browser — no server round-trip. The Wado compiler and jco's component transpiler both run as WebAssembly in the
page.

## Pipeline

```
Wado source
   │  ① wado-playground.wasm   (the Wado compiler, built for wasm32-unknown-unknown)
   ▼
Component Model Wasm
   │  ② jco transpileBytes      (js-component-bindgen, itself Wasm, bundled for the browser)
   ▼
JS module + inlined core Wasm
   │  ③ dynamic import() + WASI browser shims + JSPI
   ▼
program output
```

All three stages run client-side. `playground.js` orchestrates them; `index.html`
is the UI.

- **①** `wado-playground` exposes a tiny C ABI (`wado_alloc` / `wado_compile`)
  over `compile_with_options` + `InMemoryCompilerHost`. The stdlib is embedded in
  the compiler (`include_str!`), so a single-file program needs no host I/O.
  Compiled with `no-wide-arithmetic` — V8 has no wide-arithmetic proposal.
- **②** `@bytecodealliance/jco-transpile`'s `transpileBytes` is bundled with
  `build-jco.mjs` (esbuild + `node:*` stubs). jco's bindgen already loads its
  `.core.wasm` via `fetch` in the browser.
- **③** `shims/map.js` routes each import to the module serving it:
  `wasi:cli` and `wasi:filesystem` to the browser build of
  `@bytecodealliance/preview3-shim`, which `build-jco.mjs` bundles into
  `vendor/preview3-shim/`, and the rest to modules in `shims/`: `wasi:clocks`
  over `performance.now`, `wasi:random` over `crypto.getRandomValues`,
  `wasi:webgpu` over the browser's own WebGPU (`navigator.gpu`), and
  `core:message`. In a browser without WebGPU, `request_adapter` answers no
  adapter. Nothing serves `core:worker`, so no `Responder` exists.

## API

`playground.js` exports `run`, which compiles, transpiles and runs one program.
Every option is required, and a malformed one rejects with a `TypeError`:

```js
const { stdout, stderr, exitCode } = await run({
  source,                              // the program's Wado source
  optLevel: "O1",                      // "O0", "O1", "O2", "O3" or "Os", as `wado -O`
  stdin: "",                           // a string or a Uint8Array
  args: ["one"],                       // what follows the program name
  files: { "data/in.txt": "text" },    // the program's `.`, fresh per run; no `./`
  onEvent: (event) => {},              // each event below, as it happens
});
```

| Event                              | When                                           |
| ---------------------------------- | ---------------------------------------------- |
| `{ type: "stage", stage }`         | `compiling`, `transpiling` or `running` starts |
| `{ type: "phase", name }`          | a compiler phase starts, within `compiling`    |
| `{ type: "output", stream, text }` | the program wrote to `stdout` or `stderr`      |

`onEvent` must not throw: `run` calls it in the middle of its work, and a throw
there leaves that work undone.

`exitCode` is 0 unless the program called `exit` with another code. A compile
error rejects the promise with the diagnostics.

A page runs a program with `runner.js`'s `runInWorker` instead, which takes the
same options and runs `run` in a worker of its own, so the page stays
responsive and a runaway program can be stopped. It throws the `TypeError`
`run` would for a malformed option, before any worker starts, and otherwise
returns `{ result, cancel }`: `result` settles as `run` would, and `cancel()`
terminates the worker and rejects `result`. `runner.js` loads neither the
compiler nor jco; the worker does.

### Documentation

`playground.js` also exports `doc`, which documents a module as `wado doc` does:

```js
const { markdown, html } = await doc(source);
```

`wado-playground.wasm` extracts the page (`wado_doc`). Marl, the repository's
Markdown library in Wado, formats it and renders the HTML. A program with an
error rejects with the diagnostics. `runner.js`'s `docInWorker(source)` runs it
in a worker and returns `{ result, cancel }` as `runInWorker` does.

The headings of `html` carry ids taken from their text, so a page puts it in a
shadow root to keep them apart from its own ids, as `index.html` does.

`build-marl.mjs` transpiles Marl into `vendor/marl/` at build time, so no page
compiles it. The first `doc` loads it, and `run` never does.

## Language server

The `wado-lsp` engine is **bundled into `wado-playground.wasm`** (same
`wasm32-unknown-unknown` module — no second copy of the compiler). `lsp-worker.js`
drives it as a plain library: `wado_lsp_send(session, msg)` takes one JSON-RPC
message and returns the framed replies. No WASI shim, no JSPI, no stdio loop —
the browser LSP path needs none of them. The stdlib is embedded in the compiler,
so a single-file document needs no host I/O.

(The VS Code extension keeps its own `wasm32-wasip1` stdio build of the
`wado-lsp` binary, produced by `mise run build-vscode-lsp`; only the browser
uses this library path.)

`lsp-client.js` is the main-thread API: JSON-RPC over the worker port with
`initialize()` / `didOpen` / `didChange` / `request()` /
`onNotification()`. Editor bindings (Monaco providers) belong to the
consuming page (the official site's `playground/`).

## Requirements

- A **JSPI-capable browser**: Chromium/Chrome **137+** (stable JSPI). Both the
  transpiled program _and_ jco's own bindgen use `WebAssembly.Suspending`.
- WasmGC (Chrome 119+, Firefox 120+) — Wado uses GC.

## Build

```sh
mise run playground-web-build      # compiles the wasm, bundles jco, stages assets
mise run playground-web-build --dev  # the same, for a test: dev profile, no wasm-opt
```

This produces the git-ignored artifacts (`wado-playground.wasm`,
`vendor/*`, `examples.json`).

`examples.json` (built by `build-examples.mjs`) collects the `example/*.wado`
programs the playground can load: single-file, with an exported `run`, and
importing only what the shims export. It reads the imports off each program's
transpiled output rather than its source, since a `core:*` module may import
WASI itself (`core:fs` imports `wasi:filesystem`). An entry that imports
`core:benchmark` is marked `benchmark`.

## Test

```sh
mise run playground-web-test-node  # no browser: Node's JSPI runs the pipeline
mise run playground-web-test       # Chromium 137+: the page, the workers, the LSP
```

Both run the cases in `test-cases.mjs` and the examples. `test-browser.mjs`
runs every example, and two WebGPU programs on Chromium's software adapter:
`test-webgpu.wado` and the compute fixture of `wado-run-webgpu`.
`test-node.mjs` builds a `benchmark` example and loads it without running it.
It runs `playground.js` itself, so it tests the wasm32 compiler, the bundled
jco and the shims, but not the page or the workers. It also checks that each
shim in `shims/map.js` serves every function the stdlib's generated bindings
import, under jco's name for it.

## Run

```sh
mise run playground-web-serve      # http://127.0.0.1:8088
```

Open the URL in a JSPI-capable browser and click **Run** or **Doc**.

## Limitations

- No shim serves `wasi:http` or `wasi:sockets`, so a program importing either
  fails to load.
- Dropping a `wasi:webgpu` resource does not free its GPU memory at once. The
  browser frees it when it collects the object. `GpuBuffer.destroy` and
  `GpuTexture.destroy` free it immediately.
- `wasi:http/service` programs transpile, but the page runs `run` exports only —
  serving one needs a `fetch` harness the playground does not have.
- Multi-file programs (relative `use "./x.wado"`) would need the host to feed
  those sources into `InMemoryCompilerHost`; the current UI compiles one file.
