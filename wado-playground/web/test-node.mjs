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
import { CASES, DOC_CASE, documentsExpected, producesExpected, runOptions } from "./test-cases.mjs";
import { SHIMS } from "./shims/map.js";
import { OPT_LEVELS } from "./run-options.js";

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

const { run, doc, compile, transpileToModule } = await import(pathToFileURL(join(WEB, "playground.js")).href);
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
await check("doc", async () => {
  const out = await doc(DOC_CASE.src);
  if (!documentsExpected(out)) throw new Error(JSON.stringify(out));
  return `${out.markdown.length}B Markdown, ${out.html.length}B HTML`;
});
await check("doc refuses a program with an error", async () => {
  const error = await doc(`pub fn f() -> i32 { return ""; }`).then(() => null, (e) => e);
  if (!error?.message.includes("playground.wado")) throw new Error(`not refused: ${error}`);
  return error.message;
});
for (const [key, bad] of [
  ["files", { "./in.txt": "x" }],
  ["files", null],
  ["files", ["x"]],
  ["files", new Map([["a", "x"]])],
  ["files", { a: "x", "a/b": "y" }],
  ["files", { "a/b": "y", a: "x" }],
  ["optLevel", "O4"],
  ["optLevel", undefined],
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
// The compiler takes every level `run` lets through.
for (const optLevel of OPT_LEVELS) {
  await check(`compiles at ${optLevel}`, async () => `${(await compile(CASES[0].src, optLevel)).length}B`);
}
// The stdlib's bindings are generated from the WIT the host implements, so the
// functions they import are the ones a shim must serve, under jco's names: a
// function on its interface, a resource as a class, a method on its prototype.
// A resource no served function returns has no method to call.
const UNOBTAINABLE = new Set(["gpu-canvas-context", "gpu-uncaptured-error-event", "responder"]);
const camel = (kebab) => kebab.replace(/-(\w)/g, (_, c) => c.toUpperCase());
const pascal = (kebab) => camel(kebab).replace(/^\w/, (c) => c.toUpperCase());
const served = (shim, iface, kind, name) => {
  const [resource, func] = name.split(".");
  const api = shim[camel(iface)];
  if (kind === "") return typeof api?.[camel(name)] === "function";
  const Class = api?.[pascal(resource)];
  if (kind === "constructor") return typeof Class === "function";
  if (kind === "static") return typeof Class?.[camel(func)] === "function";
  return typeof Class?.prototype?.[camel(func)] === "function";
};
for (const [spec, file] of Object.entries(SHIMS)) {
  const pkg = spec.slice(0, -"/*".length);
  await check(`${file} serves ${pkg}`, async () => {
    const dir = join(WEB, "..", "..", "wado-compiler", "lib", ...pkg.split(":"));
    const sources = await Promise.all((await readdir(dir)).map((name) => readFile(join(dir, name), "utf8")));
    const exported = new Set(sources.flatMap((s) => [...s.matchAll(/^\s*export (\w+);/gm)].map((m) => m[1])));
    const exportedIfaces = new Set(
      sources.flatMap((s) =>
        [...s.matchAll(/#\[cm\("[a-z]+:[a-z]+\/([a-z-]+)@[\w.-]+"\)\]\s*pub interface (\w+)/g)]
          .filter((m) => exported.has(m[2]))
          .map((m) => m[1]),
      ),
    );
    const wanted = sources.flatMap((s) =>
      [...s.matchAll(/#\[cm\("[a-z]+:[a-z]+\/([a-z-]+)@[\w.-]+#(?:\[(method|static|constructor)\])?([a-z0-9.-]+)"\)\](?:\s*#\[[^\]]*\])*\s*(?:pub\s+)?(?:async\s+)?fn\b/g)]
        .filter((m) => !exportedIfaces.has(m[1]) && !UNOBTAINABLE.has(m[3].split(".")[0]))
        .map(([, iface, kind = "", name]) => ({ iface, kind, name })),
    );
    if (wanted.length === 0) throw new Error(`no function found in ${dir}`);
    const shim = await import(pathToFileURL(join(WEB, file)).href);
    const missing = wanted.filter((w) => !served(shim, w.iface, w.kind, w.name));
    if (missing.length) throw new Error(`missing ${missing.map((w) => `${w.iface}#${w.kind && `[${w.kind}]`}${w.name}`).join(", ")}`);
    return `${wanted.length} functions`;
  });
}
for (const ex of examples) {
  await check(`example ${ex.name}`, async () => {
    if (!ex.benchmark) {
      const out = await run(runOptions(ex.source));
      if (out.exitCode !== 0) throw new Error(`exit code ${out.exitCode}: ${out.stderr}`);
      return `${out.stdout.length}B stdout`;
    }
    await import(await transpileToModule(await compile(ex.source, "O1")));
    return "built and loaded, not run";
  });
}
proc.exit(failed ? 1 : 0);
