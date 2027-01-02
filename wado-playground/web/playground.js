// Client-side Wado playground: compile → transpile (jco) → import and run, or
// extract a module's documentation, all in the browser. See README.md for the
// pipeline.

import { transpileBytes } from "./vendor/jco-transpile.browser.js";
import { shimMap } from "./shims/map.js";
import { checkRunOptions, fileTree } from "./run-options.js";
// The same modules shimMap hands the program, so what is set here is what it reads.
import * as cli from "./vendor/preview3-shim/cli.js";
import * as filesystem from "./vendor/preview3-shim/filesystem.js";
import { bufferedInputStream } from "./vendor/preview3-shim/helpers.js";

const BASE = new URL(".", import.meta.url);

let _compilerInstance = null;
// Set for the duration of one wado_compile call; the wasm `wado_phase` import
// forwards phase names here so a slow (mobile) compile shows live progress.
let _onPhase = null;

async function loadCompiler() {
  if (_compilerInstance) return _compilerInstance;
  const wasmUrl = new URL("./wado-playground.wasm", BASE);
  const resp = await fetch(wasmUrl);
  if (!resp.ok) throw new Error(`failed to load ${wasmUrl}: HTTP ${resp.status}`);
  // The compiler calls env.wado_phase(ptr, len) once per phase while compiling.
  const imports = {
    env: {
      wado_phase: (ptr, len) => {
        if (!_onPhase) return;
        const mem = _compilerInstance.exports.memory;
        const name = new TextDecoder().decode(new Uint8Array(mem.buffer, ptr, len));
        _onPhase(name);
      },
    },
  };
  const { instance } = await WebAssembly.instantiateStreaming(resp, imports);
  _compilerInstance = instance;
  return instance;
}

/**
 * Call `compiler`'s export `name` with `texts`, each as a buffer it frees,
 * then `flags`. Returns the bytes it answers, or throws the diagnostics.
 */
function callCompiler(compiler, name, texts, ...flags) {
  const { memory, wado_alloc, wado_free, [name]: call } = compiler.exports;
  const buffers = texts.flatMap((text) => {
    const bytes = new TextEncoder().encode(text);
    const ptr = wado_alloc(bytes.length);
    new Uint8Array(memory.buffer, ptr, bytes.length).set(bytes);
    return [ptr, bytes.length];
  });
  const outPtr = call(...buffers, ...flags);
  const header = new DataView(memory.buffer, outPtr, 8);
  const status = header.getUint32(0, true);
  const len = header.getUint32(4, true);
  const payload = new Uint8Array(memory.buffer, outPtr + 8, len).slice();
  wado_free(outPtr, 8 + len);

  if (status === 1) return payload;
  throw new Error(new TextDecoder().decode(payload));
}

/**
 * Compile Wado source → Component Model Wasm bytes (or throw with diagnostics),
 * at `optLevel`, one of `OPT_LEVELS`.
 * `onPhase(name)`, if given, is called synchronously for each compiler phase
 * (`parse`, `monomorphize`, `codegen`, …) as compilation progresses.
 */
export async function compile(source, optLevel, onPhase) {
  const compiler = await loadCompiler();
  // Synchronous from here, so no other compile reports to this listener.
  _onPhase = onPhase ?? null;
  try {
    // Without a listener the compiler skips the per-phase debug stream.
    return callCompiler(compiler, "wado_compile", [source, optLevel], onPhase ? 1 : 0);
  } finally {
    _onPhase = null;
  }
}

/**
 * The documentation of the module `source`, as `wado doc` extracts it:
 * `{ markdown, html }`, formatted and rendered by Marl, which the first call
 * loads. A program with an error has none, and throws its diagnostics.
 */
export async function doc(source) {
  const unformatted = new TextDecoder().decode(callCompiler(await loadCompiler(), "wado_doc", [source]));
  const { marl } = await import("./vendor/marl/marl.js");
  const markdown = await marl.format(unformatted);
  const { html } = await marl.render(markdown);
  return { markdown, html };
}

/** Transpile a component to a single importable ES module URL (blob). */
export async function transpileToModule(componentBytes, name = "program") {
  const { files } = await transpileBytes(componentBytes, {
    name,
    wasiShim: false,
    // Inline every core Wasm as base64 so the output is a single JS module.
    base64Cutoff: 1 << 30,
    // A `LinearArray64` is in a second memory. V8 has multi-memory, and jco's
    // rewrite for an engine without it refuses a module with GC types.
    multiMemory: true,
    map: shimMap(BASE),
  });

  const decoder = new TextDecoder();
  const jsFiles = Object.entries(files).filter(([f]) => f.endsWith(".js"));
  if (jsFiles.length !== 1) {
    throw new Error(`expected a single JS file, got: ${jsFiles.map(([f]) => f).join(", ")}`);
  }
  const blob = new Blob([decoder.decode(jsFiles[0][1])], { type: "text/javascript" });
  return URL.createObjectURL(blob);
}

/** An output handler that decodes what the guest writes and hands it to `emit`. */
function textOutput(emit) {
  const decoder = new TextDecoder();
  const flush = () => {
    const text = decoder.decode();
    if (text) emit(text);
  };
  return {
    write(bytes) {
      const text = decoder.decode(bytes, { stream: true });
      if (text) emit(text);
    },
    flush,
    blockingFlush: flush,
    drop: flush,
  };
}

let _running = false;

/** Import the transpiled program at `moduleUrl` and run it to its exit code. */
async function execute(moduleUrl, { stdin, args, files }, onOutput) {
  if (_running) throw new Error("a program is already running");
  _running = true;
  try {
    cli._setArgs(["main.wado", ...args]);
    cli._setStdin(bufferedInputStream(stdin));
    cli._setStdout(textOutput((text) => onOutput("stdout", text)));
    cli._setStderr(textOutput((text) => onOutput("stderr", text)));
    filesystem._setPreopens({ ".": fileTree(files) });
    const mod = await import(moduleUrl);
    await mod.run.run();
    return 0;
  } catch (e) {
    if (e?.exitError) return e.code;
    throw e;
  } finally {
    try {
      // The guest returns while its output streams may still be in transfer.
      await cli._shutdown();
    } finally {
      _running = false;
    }
  }
}

/**
 * Compile, transpile and run `source`, resolving to `{ stdout, stderr,
 * exitCode }`. Every option is required, and a malformed one is refused.
 * `optLevel` is one of `OPT_LEVELS`, `stdin` is a string or bytes, `args` follow the program name, and `files`
 * maps a path relative to the program's `.` to its string or bytes; no path
 * may be another's directory.
 * `onEvent(event)` receives, as each happens, and must not throw:
 *
 * - `{ type: "stage", stage }`: `compiling`, `transpiling` or `running` starts
 * - `{ type: "phase", name }`: a compiler phase starts, within `compiling`
 * - `{ type: "output", stream, text }`: the program wrote to `stdout` or `stderr`
 */
export async function run(options) {
  checkRunOptions(options);
  const { source, optLevel, onEvent } = options;
  const out = { stdout: "", stderr: "" };
  onEvent({ type: "stage", stage: "compiling" });
  const component = await compile(source, optLevel, (name) => onEvent({ type: "phase", name }));
  onEvent({ type: "stage", stage: "transpiling" });
  const moduleUrl = await transpileToModule(component);
  onEvent({ type: "stage", stage: "running" });
  try {
    const exitCode = await execute(moduleUrl, options, (stream, text) => {
      out[stream] += text;
      onEvent({ type: "output", stream, text });
    });
    return { ...out, exitCode };
  } finally {
    URL.revokeObjectURL(moduleUrl);
  }
}
