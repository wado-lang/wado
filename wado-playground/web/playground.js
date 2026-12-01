// Client-side Wado playground: compile → transpile (jco) → import and run, all
// in the browser. See README.md for the pipeline.

import { transpileBytes } from "./vendor/jco-transpile.browser.js";
import { shimMap } from "./shims/map.js";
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
 * Compile Wado source → Component Model Wasm bytes (or throw with diagnostics).
 * `onPhase(name)`, if given, is called synchronously for each compiler phase
 * (`parse`, `monomorphize`, `codegen`, …) as compilation progresses.
 */
export async function compile(source, onPhase) {
  const { memory, wado_alloc, wado_compile, wado_free } = (await loadCompiler()).exports;
  const src = new TextEncoder().encode(source);
  const inPtr = wado_alloc(src.length);
  new Uint8Array(memory.buffer, inPtr, src.length).set(src);

  // wado_compile frees inPtr and returns an owned result buffer; copy, then
  // free. Pass reportPhases=0 when no listener wants progress, so the compiler
  // skips the per-phase debug stream entirely.
  _onPhase = onPhase ?? null;
  let outPtr;
  try {
    outPtr = wado_compile(inPtr, src.length, onPhase ? 1 : 0);
  } finally {
    _onPhase = null;
  }
  const header = new DataView(memory.buffer, outPtr, 8);
  const status = header.getUint32(0, true);
  const len = header.getUint32(4, true);
  const payload = new Uint8Array(memory.buffer, outPtr + 8, len).slice();
  wado_free(outPtr, 8 + len);

  if (status === 1) return payload;
  throw new Error(new TextDecoder().decode(payload));
}

/** Transpile a component to a single importable ES module URL (blob). */
export async function transpileToModule(componentBytes, name = "program") {
  const { files } = await transpileBytes(componentBytes, {
    name,
    wasiShim: false,
    // Inline every core Wasm as base64 so the output is a single JS module.
    base64Cutoff: 1 << 30,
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

/** `{ "data/a.txt": … }` as the shim's tree of `{ dir }` and `{ source }` entries. */
function fileTree(files) {
  // Prototype-free, so a directory named `constructor` is not Object's.
  const newDir = () => ({ dir: Object.create(null) });
  const root = newDir();
  for (const [path, source] of Object.entries(files)) {
    const parts = path.split("/");
    const name = parts.pop();
    let dir = root.dir;
    for (const part of parts) dir = (dir[part] ??= newDir()).dir;
    dir[name] = { source };
  }
  return root;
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

const isText = (v) => typeof v === "string" || v instanceof Uint8Array;
const isRelativePath = (p) => p.split("/").every((s) => s !== "" && s !== "." && s !== "..");
/** `a/b/c` → `["a", "a/b"]`. */
function parentDirs(p) {
  const segments = p.split("/");
  return segments.slice(1).map((_, i) => segments.slice(0, i + 1).join("/"));
}

const RUN_OPTIONS = {
  source: (v) => typeof v === "string",
  stdin: isText,
  args: (v) => Array.isArray(v) && v.every((a) => typeof a === "string"),
  files: (v) =>
    typeof v === "object" &&
    v !== null &&
    Object.entries(v).every(([p, data]) => isRelativePath(p) && isText(data) && !parentDirs(p).some((d) => Object.hasOwn(v, d))),
  onEvent: (v) => typeof v === "function",
};

/**
 * Compile, transpile and run `source`, resolving to `{ stdout, stderr,
 * exitCode }`. Every option is required, and a malformed one is refused.
 * `stdin` is a string or bytes, `args` follow the program name, and `files`
 * maps a path relative to the program's `.` to its string or bytes; no path
 * may be another's directory.
 * `onEvent(event)` receives, as each happens:
 *
 * - `{ type: "stage", stage }`: `compiling`, `transpiling` or `running` starts
 * - `{ type: "phase", name }`: a compiler phase starts, within `compiling`
 * - `{ type: "output", stream, text }`: the program wrote to `stdout` or `stderr`
 */
export async function run(options) {
  const invalid = Object.entries(RUN_OPTIONS).filter(([key, valid]) => !valid(options[key]));
  if (invalid.length) throw new TypeError(`run: invalid ${invalid.map(([key]) => key).join(", ")}`);
  const { source, onEvent } = options;
  const out = { stdout: "", stderr: "" };
  onEvent({ type: "stage", stage: "compiling" });
  const component = await compile(source, (name) => onEvent({ type: "phase", name }));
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
