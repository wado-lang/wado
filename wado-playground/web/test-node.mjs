// The playground's pipeline under Node, no browser: playground.js compiles with
// the wasm32 compiler, transpiles with the bundled jco, and runs on the shims
// under Node's JSPI. It leaves out what only a browser has: the page, the
// workers, and Chromium's own behaviour (test-browser.mjs covers those).
//
// Usage: node wado-playground/web/test-node.mjs (after playground-web-build)

import { readdir, readFile } from "node:fs/promises";
import { dirname, join } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { inspect } from "node:util";
import { CASES, producesExpected, runOptions } from "./test-cases.mjs";
import { SHIMS } from "./shims/map.js";

const WEB = dirname(fileURLToPath(import.meta.url));
const proc = globalThis.process;

const fetchRemote = globalThis.fetch;
globalThis.fetch = async (input, init) => {
  const url = new URL(String(input));
  if (url.protocol !== "file:") return fetchRemote(input, init);
  return new Response(await readFile(fileURLToPath(url)), { headers: { "content-type": "application/wasm" } });
};
// Node's loader refuses a blob: URL, so the module goes as a data: URL.
const sources = new WeakMap();
globalThis.Blob = class extends Blob {
  constructor(parts, options) {
    super(parts, options);
    sources.set(this, parts.join(""));
  }
};
URL.createObjectURL = (blob) => `data:text/javascript;base64,${Buffer.from(sources.get(blob)).toString("base64")}`;
// The bundled jco reads its core modules with node:fs once it sees Node, and
// the bundle stubs node:fs out; without `process` it fetches them instead.
delete globalThis.process;

const { run, compile, transpileToModule } = await import(pathToFileURL(join(WEB, "playground.js")).href);
const examples = JSON.parse(await readFile(join(WEB, "examples.json"), "utf8"));

let failed = 0;
async function check(name, body) {
  try {
    console.log(`✅ ${name}: ${await body()}`);
  } catch (e) {
    failed++;
    console.log(`❌ ${name}: ${e?.stack ?? e}`);
  }
}

for (const c of CASES) {
  await check(c.name, async () => {
    const out = await run(runOptions(c.src, c));
    if (!producesExpected(c, out)) throw new Error(JSON.stringify(out));
    return JSON.stringify(out);
  });
}
for (const [key, bad] of [
  ["files", { "./in.txt": "x" }],
  ["files", null],
  ["files", ["x"]],
  ["files", new Map([["a", "x"]])],
  ["files", { a: "x", "a/b": "y" }],
  ["files", { "a/b": "y", a: "x" }],
  ["args", "one"],
  ["stdin", null],
  ["onEvent", null],
  ["onEvent", undefined],
]) {
  await check(`run refuses ${key}: ${inspect(bad)}`, async () => {
    const error = await run({ ...runOptions(CASES[0].src), [key]: bad }).then(() => null, (e) => e);
    if (!(error instanceof TypeError) || !error.message.includes(key)) throw new Error(`not refused: ${error}`);
    if (!producesExpected(CASES[0], await run(runOptions(CASES[0].src)))) throw new Error("the next run failed");
    return error.message;
  });
}
// The stdlib's bindings are generated from the WIT the host implements, so the
// functions they import are the ones a shim must serve, under jco's names.
const camel = (kebab) => kebab.replace(/-(\w)/g, (_, c) => c.toUpperCase());
for (const [spec, file] of Object.entries(SHIMS)) {
  const pkg = spec.slice("wasi:".length, -"/*".length);
  await check(`${file} serves wasi:${pkg}`, async () => {
    const wanted = {};
    const dir = join(WEB, "..", "..", "wado-compiler", "lib", "wasi", pkg);
    for (const name of await readdir(dir)) {
      const source = await readFile(join(dir, name), "utf8");
      for (const [, iface, func] of source.matchAll(/#\[cm\("wasi:[a-z]+\/([a-z-]+)@[\d.]+#([a-z0-9-]+)"\)\](?:\s*#\[[^\]]*\])*\s*(?:pub\s+)?(?:async\s+)?fn\b/g)) {
        (wanted[camel(iface)] ??= []).push(camel(func));
      }
    }
    const shim = await import(pathToFileURL(join(WEB, file)).href);
    const missing = Object.entries(wanted).flatMap(([iface, funcs]) =>
      funcs.filter((f) => typeof shim[iface]?.[f] !== "function").map((f) => `${iface}.${f}`),
    );
    if (missing.length) throw new Error(`missing ${missing.join(", ")}`);
    return Object.entries(wanted).map(([iface, funcs]) => `${iface}(${funcs.length})`).join(" ");
  });
}
for (const ex of examples) {
  await check(`example ${ex.name}`, async () => {
    if (!ex.benchmark) {
      const out = await run(runOptions(ex.source));
      if (out.exitCode !== 0) throw new Error(`exit code ${out.exitCode}: ${out.stderr}`);
      return `${out.stdout.length}B stdout`;
    }
    await import(await transpileToModule(await compile(ex.source)));
    return "built and loaded, not run";
  });
}
proc.exit(failed ? 1 : 0);
