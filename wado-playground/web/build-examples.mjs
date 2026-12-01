// Collect example programs the playground can load: single-file programs from
// example/*.wado (the playground compiles one file) that export a `run` entry
// point and import nothing the browser lacks. Emits web/examples.json, consumed
// by the playground page's example picker and by both playground tests. One
// marked `benchmark` (it imports core:benchmark) is built by test-node.mjs but
// not run: its timing loops would dominate the test.
//
// What a program imports is read off its transpiled output, not its source: a
// `core:*` module reaches WASI itself (`core:fs` imports wasi:filesystem).

import { execFile } from "node:child_process";
import { mkdtemp, readdir, readFile, rm, writeFile } from "node:fs/promises";
import { availableParallelism, tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { promisify } from "node:util";
import { shimMap } from "./shims/map.js";

const WEB = dirname(fileURLToPath(import.meta.url));
const ROOT = join(WEB, "..", "..");
const EXAMPLES_DIR = join(ROOT, "example");
const WADO = process.env.WADO;
if (!WADO) throw new Error("WADO must name the native wado binary");

const { transpileBytes } = await import(
  pathToFileURL(join(ROOT, "tools/jco/node_modules/@bytecodealliance/jco-transpile/dist/index.js")).href
);
const MAP = shimMap(pathToFileURL(`${WEB}/`));
const SHIM_EXPORTS = new Map(
  await Promise.all(
    Object.values(MAP).map(async (target) => {
      const url = target.slice(0, -"#*".length);
      return [url, new Set(Object.keys(await import(url)))];
    }),
  ),
);

async function browserBacks(path, work) {
  const wasm = join(work, "program.wasm");
  await promisify(execFile)(WADO, ["compile", "-o", wasm, path]);
  const { files, imports } = await transpileBytes(await readFile(wasm), {
    name: "program",
    wasiShim: false,
    map: MAP,
  });
  const [, js] = Object.entries(files).find(([f]) => f.endsWith(".js"));
  const text = new TextDecoder().decode(js);
  return imports.every((from) => {
    const offered = SHIM_EXPORTS.get(from);
    const clauses = [...text.matchAll(/^import\s+([^;]*?)\s+from\s+"([^"]+)";/gm)].filter(([, , f]) => f === from);
    return (
      offered !== undefined &&
      clauses.length > 0 &&
      clauses.every(([, clause]) => {
        const braced = clause.match(/^\{([^}]*)\}$/);
        return braced !== null && braced[1].split(",").every((n) => offered.has(n.trim().split(/\s+as\s+/)[0]));
      })
    );
  });
}

const candidates = [];
for (const name of (await readdir(EXAMPLES_DIR)).filter((f) => f.endsWith(".wado")).sort()) {
  const source = await readFile(join(EXAMPLES_DIR, name), "utf8");
  const specs = [...source.matchAll(/from\s+"([^"]+)"/g)].map((m) => m[1]);
  if (specs.some((s) => s.startsWith("."))) continue;
  if (!/export\s+fn\s+run\b/.test(source)) continue;
  candidates.push({ name, source, benchmark: specs.includes("core:benchmark") });
}

const backed = new Set();
const queue = [...candidates];
await Promise.all(
  Array.from({ length: availableParallelism() }, async () => {
    const work = await mkdtemp(join(tmpdir(), "wado-playground-example-"));
    try {
      for (let c; (c = queue.shift()); ) {
        if (await browserBacks(join(EXAMPLES_DIR, c.name), work)) backed.add(c.name);
      }
    } finally {
      await rm(work, { recursive: true, force: true });
    }
  }),
);
const examples = candidates.filter((c) => backed.has(c.name));

examples.sort((a, b) =>
  a.name === "hello.wado" ? -1 : b.name === "hello.wado" ? 1 : a.name.localeCompare(b.name),
);

const outfile = join(WEB, "examples.json");
await writeFile(outfile, `${JSON.stringify(examples, null, 1)}\n`);
console.log(`examples.json: ${examples.length} programs (${examples.map((e) => e.name).join(", ")})`);
