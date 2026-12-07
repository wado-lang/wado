// Runs a wasm32-wasip1 command module on Node's own WASI: `node wasi.mjs <module.wasm>`.
import { WASI } from "node:wasi";
import { readFile } from "node:fs/promises";

const path = process.argv[2];
const wasi = new WASI({ version: "preview1", args: [path], env: {} });
const module = await WebAssembly.compile(await readFile(path));
process.exitCode = wasi.start(await WebAssembly.instantiate(module, wasi.getImportObject()));
