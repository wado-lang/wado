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
import { CASES, DOC_CASE, documentsExpected, producesExpected, runOptions } from "./test-cases.mjs";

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

// The machine may have no GPU, so WebGPU runs on Chromium's software adapter.
const browser = await chromium.launch({
  executablePath: chromePath(),
  args: ["--no-sandbox", "--enable-unsafe-webgpu", "--use-webgpu-adapter=swiftshader"],
});
let failed = 0;
try {
  const page = await browser.newPage();
  page.on("pageerror", (e) => console.log("[pageerror]", e.message));
  await page.goto(`http://127.0.0.1:${port}/index.html`, { waitUntil: "load" });
  // A function cannot cross into the page, so `onEvent` is made there.
  const runInPage = ({ onEvent: _, ...options }) =>
    page.evaluate(async (opts) => {
      try {
        const { run } = await import("./playground.js");
        return { ok: true, ...(await run({ ...opts, onEvent: () => {} })) };
      } catch (e) {
        return { ok: false, error: String(e?.stack ?? e) };
      }
    }, options);

  for (const c of CASES) {
    const r = await runInPage(runOptions(c.src, c));
    const pass = r.ok && producesExpected(c, r);
    console.log(`${pass ? "✅" : "❌"} ${c.name}: ${JSON.stringify(r.ok ? { stdout: r.stdout, stderr: r.stderr, exitCode: r.exitCode } : r.error)}`);
    if (!pass) failed++;
  }

  // WebGPU, in a worker, where a page runs every program.
  for (const [path, expect] of [
    ["wado-run-webgpu/tests/fixtures/compute_double.wado", "compute ok\n"],
    ["wado-playground/web/test-webgpu.wado", "webgpu ok\n"],
  ]) {
    const { onEvent: _, ...options } = runOptions(await readFile(join(WEB, "..", "..", path), "utf8"));
    const r = await page.evaluate(async (options) => {
      const { runInWorker } = await import("./runner.js");
      return runInWorker({ ...options, onEvent: () => {} }).result.catch((e) => ({ error: String(e?.stack ?? e) }));
    }, options);
    const pass = r.stdout === expect && r.exitCode === 0;
    console.log(`${pass ? "✅" : "❌"} ${path}: ${JSON.stringify(r)}`);
    if (!pass) failed++;
  }

  // The same pipeline via runInWorker: the events stream, then the result.
  const { onEvent: _, ...workerOptions } = runOptions(CASES[2].src, CASES[2]);
  const w = await page.evaluate(async (options) => {
    const { runInWorker } = await import("./runner.js");
    const events = [];
    const result = await runInWorker({ ...options, onEvent: (e) => events.push(e) }).result;
    return { events, result };
  }, workerOptions);
  const streamed = (stream) => w.events.filter((e) => e.type === "output" && e.stream === stream).map((e) => e.text).join("");
  const stages = w.events.filter((e) => e.type === "stage").map((e) => e.stage);
  const compilerPhases = w.events.filter((e) => e.type === "phase").map((e) => e.name);
  const workerPass =
    producesExpected(CASES[2], w.result) &&
    streamed("stdout") === w.result.stdout &&
    streamed("stderr") === w.result.stderr &&
    stages.join() === "compiling,transpiling,running" &&
    compilerPhases.some((p) => p.startsWith("parse")) &&
    compilerPhases.includes("codegen");
  console.log(`${workerPass ? "✅" : "❌"} runInWorker: ${JSON.stringify({ stages, compilerPhaseCount: compilerPhases.length, result: w.result })}`);
  if (!workerPass) failed++;

  // `doc` in its worker, then through the page's button.
  const documented = await page.evaluate(async (source) => {
    const { docInWorker } = await import("./runner.js");
    return docInWorker(source).result.catch((e) => ({ markdown: String(e?.stack ?? e), html: "" }));
  }, DOC_CASE.src);
  const docPass = documentsExpected(documented);
  console.log(`${docPass ? "✅" : "❌"} docInWorker: ${JSON.stringify(documented)}`);
  if (!docPass) failed++;
  // The headings take the ids `doc` and `doc-markdown`, which the page has too.
  await page.fill("#src", "//! # Doc\n//!\n//! # Doc Markdown\n");
  await page.click("#show-doc");
  await page.waitForFunction(() => ["done", "error"].includes(document.getElementById("status").textContent));
  const shown = {
    headings: await page.locator("#docs article :is(h1, h2)").allTextContents(),
    markdown: await page.locator("#docs details pre").textContent(),
    outHidden: await page.locator("#out").isHidden(),
  };
  const shownPass =
    shown.headings.join() === "playground,Doc,Doc Markdown" &&
    shown.markdown === "# playground\n\n# Doc\n\n# Doc Markdown\n" &&
    shown.outHidden;
  console.log(`${shownPass ? "✅" : "❌"} Doc button: ${JSON.stringify(shown)}`);
  if (!shownPass) failed++;

  // A malformed option is refused on the page, as `run` refuses it.
  const refused = await page.evaluate(async () => {
    const { runInWorker } = await import("./runner.js");
    try {
      runInWorker({ source: "", optLevel: "O1", stdin: "", args: [], files: { "./a": "x" }, onEvent: () => {} });
      return "accepted";
    } catch (e) {
      return `${e.constructor.name}: ${e.message}`;
    }
  });
  const refusedPass = refused === "TypeError: run: invalid files";
  console.log(`${refusedPass ? "✅" : "❌"} runInWorker refuses: ${refused}`);
  if (!refusedPass) failed++;

  // cancel() stops a program that never ends, and rejects its result.
  const cancelled = await page.evaluate(async (options) => {
    const { runInWorker } = await import("./runner.js");
    const job = runInWorker({
      ...options,
      onEvent: (e) => e.type === "stage" && e.stage === "running" && job.cancel(),
    });
    return job.result.then(() => "settled", (e) => e.message);
  }, { source: `export fn run() {\n    loop { }\n}\n`, optLevel: "O1", stdin: "", args: [], files: {} });
  const cancelPass = cancelled === "cancelled";
  console.log(`${cancelPass ? "✅" : "❌"} runInWorker cancel: ${cancelled}`);
  if (!cancelPass) failed++;

  // Every playground example (examples.json) must compile and run cleanly.
  const examples = JSON.parse(await readFile(join(WEB, "examples.json"), "utf8"));
  for (const ex of examples) {
    const r = await runInPage(runOptions(ex.source));
    const pass = r.ok && r.exitCode === 0;
    console.log(`${pass ? "✅" : "❌"} example ${ex.name}: ${pass ? `${r.stdout.length}B stdout` : (r.error ?? `exit code ${r.exitCode}`)}`);
    if (!pass) failed++;
  }
} finally {
  await browser.close();
  server.close();
}
process.exit(failed ? 1 : 0);
