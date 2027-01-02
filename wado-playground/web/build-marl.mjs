// Transpile Marl, the Markdown formatter and renderer, into vendor/marl/, which
// `doc` in playground.js loads. Marl is a Wado library, so it is built here
// once rather than compiled in every page.
//
// Usage: node build-marl.mjs <marl.wasm>, built with `-f no-wide-arithmetic`

import { mkdir, readFile, rm, writeFile } from "node:fs/promises";
import { dirname, join } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { SHIMS } from "./shims/map.js";

const WEB = dirname(fileURLToPath(import.meta.url));
const OUT = join(WEB, "vendor", "marl");

const { transpileBytes } = await import(
  pathToFileURL(join(WEB, "../../tools/jco/node_modules/@bytecodealliance/jco-transpile/dist/index.js")).href
);
const map = {
  ...Object.fromEntries(Object.entries(SHIMS).map(([spec, file]) => [spec, `../../${file}#*`])),
  "wado-lang:marl/render-hook": "../../shims/marl-render-hook.js",
};
const { files } = await transpileBytes(await readFile(process.argv[2]), {
  name: "marl",
  wasiShim: false,
  map,
});

await rm(OUT, { recursive: true, force: true });
await mkdir(OUT, { recursive: true });
for (const [name, bytes] of Object.entries(files)) {
  if (!name.endsWith(".d.ts")) await writeFile(join(OUT, name), bytes);
}
console.log("transpiled →", OUT);
