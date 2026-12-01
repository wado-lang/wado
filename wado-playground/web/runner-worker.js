// Worker running one Wado program: compile → transpile → run, streaming
// stdout/stderr back as it is written. One run per worker instance; the page
// terminates the worker to stop a runaway program.
//
// Inbound: `{type:"run", options}`, `run`'s options without `onPhase`.
// Outbound: `{type:"status", phase}`, `{type:"phase", name}` (fine-grained
// compiler phase, for progress), `{type:"stdout"|"stderr", text}`,
// `{type:"done", exitCode, ms}`, `{type:"error", text}`.

import { compile, execute, transpileToModule } from "./playground.js";

self.onmessage = async (e) => {
  const { type, options } = e.data;
  if (type !== "run") return;
  const { source, stdin, args, files } = options;
  const t0 = performance.now();
  try {
    postMessage({ type: "status", phase: "compiling" });
    // Stream each compiler phase so the page can show live progress; on a slow
    // (mobile) client this is the only sign the frozen-looking compile is alive.
    const component = await compile(source, (name) => postMessage({ type: "phase", name }));
    postMessage({ type: "status", phase: "transpiling" });
    const moduleUrl = await transpileToModule(component);
    postMessage({ type: "status", phase: "running" });
    try {
      const onOutput = (kind, text) => postMessage({ type: kind, text });
      const exitCode = await execute({ moduleUrl, stdin, args, files, onOutput });
      postMessage({ type: "done", exitCode, ms: Math.round(performance.now() - t0) });
    } finally {
      URL.revokeObjectURL(moduleUrl);
    }
  } catch (err) {
    postMessage({ type: "error", text: String(err?.message ?? err) });
  }
};
