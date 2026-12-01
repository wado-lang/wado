// Browser smoke test for the client-side playground. Serves web/ and drives a
// JSPI-capable Chromium to compile + transpile + run Wado in the page.
//
// Usage: node wado-playground/web/test-browser.mjs
// Requires playwright-core (mise run playground-web-test installs it) and a
// Chromium 137+. Set CHROME_PATH to override the browser binary.

import { createServer } from "node:http";
import { readFile } from "node:fs/promises";
import { join, extname, dirname } from "node:path";
import { fileURLToPath } from "node:url";
import { createRequire } from "node:module";
import { existsSync } from "node:fs";
import { CASES, producesExpected, runOptions } from "./test-cases.mjs";

const WEB = dirname(fileURLToPath(import.meta.url));
const require = createRequire(join(WEB, "..", "..", "tools", "jco") + "/");
const { chromium } = require("playwright-core");

function chromePath() {
  if (process.env.CHROME_PATH) return process.env.CHROME_PATH;
  const glob = "/opt/pw-browsers";
  if (existsSync(glob)) {
    const dir = require("node:fs")
      .readdirSync(glob)
      .find((d) => d.startsWith("chromium-") && existsSync(join(glob, d, "chrome-linux", "chrome")));
    if (dir) return join(glob, dir, "chrome-linux", "chrome");
  }
  return undefined; // let playwright resolve its own download
}

const MIME = {
  ".html": "text/html",
  ".js": "text/javascript",
  ".mjs": "text/javascript",
  ".wasm": "application/wasm",
  ".json": "application/json",
};

const server = createServer(async (req, res) => {
  try {
    const p = join(WEB, decodeURIComponent(new URL(req.url, "http://x").pathname));
    const body = await readFile(p);
    res.writeHead(200, { "content-type": MIME[extname(p)] ?? "application/octet-stream" });
    res.end(body);
  } catch {
    res.writeHead(404);
    res.end("not found");
  }
});
await new Promise((r) => server.listen(0, r));
const port = server.address().port;

const browser = await chromium.launch({ executablePath: chromePath(), args: ["--no-sandbox"] });
let failed = 0;
try {
  const page = await browser.newPage();
  page.on("pageerror", (e) => console.log("[pageerror]", e.message));
  await page.goto(`http://127.0.0.1:${port}/index.html`, { waitUntil: "load" });
  const runInPage = (options) =>
    page.evaluate(async (opts) => {
      try {
        return { ok: true, ...(await globalThis.__wadoRun(opts)) };
      } catch (e) {
        return { ok: false, error: String(e?.stack ?? e) };
      }
    }, options);

  for (const c of CASES) {
    const r = await runInPage(runOptions(c));
    const pass = r.ok && producesExpected(c, r);
    console.log(`${pass ? "✅" : "❌"} ${c.name}: ${JSON.stringify(r.ok ? { stdout: r.stdout, stderr: r.stderr, exitCode: r.exitCode } : r.error)}`);
    if (!pass) failed++;
  }

  // The same pipeline via runner-worker.js: streamed messages, then done.
  const { onPhase: _, ...workerOptions } = runOptions(CASES[2]);
  const w = await page.evaluate(async (options) => {
    const worker = new Worker("./runner-worker.js", { type: "module" });
    const events = [];
    const result = await new Promise((resolve, reject) => {
      setTimeout(() => reject(new Error("timeout: runner worker")), 120000);
      worker.onmessage = (e) => {
        events.push(e.data);
        if (e.data.type === "done" || e.data.type === "error") resolve(e.data);
      };
      worker.postMessage({ type: "run", options });
    }).finally(() => worker.terminate());
    return { events, result };
  }, workerOptions);
  const stdout = w.events.filter((e) => e.type === "stdout").map((e) => e.text).join("");
  const stderr = w.events.filter((e) => e.type === "stderr").map((e) => e.text).join("");
  const phases = w.events.filter((e) => e.type === "status").map((e) => e.phase);
  // Fine-grained compiler phases (log-level=debug) streamed for live progress.
  const compilerPhases = w.events.filter((e) => e.type === "phase").map((e) => e.name);
  const workerPass =
    w.result.type === "done" &&
    producesExpected(CASES[2], { stdout, stderr, exitCode: w.result.exitCode }) &&
    ["compiling", "transpiling", "running"].every((p) => phases.includes(p)) &&
    compilerPhases.some((p) => p.startsWith("parse")) &&
    compilerPhases.includes("codegen");
  console.log(`${workerPass ? "✅" : "❌"} runner-worker: ${JSON.stringify({ phases, compilerPhaseCount: compilerPhases.length, stdout, stderr, result: w.result })}`);
  if (!workerPass) failed++;

  // Every playground example (examples.json) must compile and run cleanly.
  const examples = JSON.parse(await readFile(join(WEB, "examples.json"), "utf8"));
  for (const ex of examples) {
    const r = await runInPage({ source: ex.source, onPhase: null, stdin: "", args: [], files: {} });
    const pass = r.ok && r.exitCode === 0;
    console.log(`${pass ? "✅" : "❌"} example ${ex.name}: ${pass ? `${r.stdout.length}B stdout` : (r.error ?? `exit code ${r.exitCode}`)}`);
    if (!pass) failed++;
  }
} finally {
  await browser.close();
  server.close();
}
process.exit(failed ? 1 : 0);
