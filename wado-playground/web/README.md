# Wado Browser Playground

Compile **and** run Wado entirely in the browser — no server round-trip. The
Wado compiler and jco's component transpiler both run as WebAssembly in the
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
- **③** `shims/{cli,clocks,random}.js` implement the WASI P3 imports that
  `shims/map.js` routes to them, against browser APIs (`console`/DOM,
  `performance.now`, `crypto.getRandomValues`). The
  released-jco P3 gaps (future-end classes, stdout write hook) are re-injected by
  the same post-process as the Node pipeline.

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
`wado-lsp.wasm`, `vendor/*`, `examples.json`).

`examples.json` (built by `build-examples.mjs`) collects the `example/*.wado`
programs the playground can load: single-file, with an exported `run`, and
importing only what `shims/` exports. It reads the imports off each program's
transpiled output rather than its source, since a `core:*` module may import
WASI itself (`core:fs` imports `wasi:filesystem`). An entry that imports
`core:benchmark` is marked `benchmark`.

## Test

```sh
mise run playground-web-test-node  # no browser: Node's JSPI runs the pipeline
mise run playground-web-test       # Chromium 137+: the page, the workers, the LSP
```

Both run the cases in `test-cases.mjs` and the examples. `test-browser.mjs`
runs every example; `test-node.mjs` builds a `benchmark` one and loads it
without running it.
It runs `playground.js` itself, so it tests the wasm32 compiler, the bundled
jco and the shims, but not the page or the workers.

## Run

```sh
mise run playground-web-serve      # http://127.0.0.1:8088
```

Open the URL in a JSPI-capable browser and click **Run**.

## Limitations

- **Compute + stdout/stderr only.** No shim serves `wasi:filesystem` or stdin,
  so a program importing either fails to load.
- `wasi:http/service` programs transpile, but the page runs `run` exports only —
  serving one needs a `fetch` harness the playground does not have.
- Multi-file programs (relative `use "./x.wado"`) would need the host to feed
  those sources into `InMemoryCompilerHost`; the current UI compiles one file.
