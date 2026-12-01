// Worker running one Wado program: compile → transpile → run, streaming
// stdout/stderr back as it is written. One run per worker instance; the page
// terminates the worker to stop a runaway program.
//
// Inbound: `{type:"run", options}`, `run`'s options without the callbacks.
// Outbound: `{type:"status", phase}`, `{type:"phase", name}` (fine-grained
// compiler phase, for progress), `{type:"stdout"|"stderr", text}`,
// `{type:"done", exitCode, ms}`, `{type:"error", text}`.

import { run } from "./playground.js";

self.onmessage = async (e) => {
  const { type, options } = e.data;
  if (type !== "run") return;
  const t0 = performance.now();
  try {
    const { exitCode } = await run({
      ...options,
      onStatus: (phase) => postMessage({ type: "status", phase }),
      // Stream each compiler phase so the page can show live progress; on a slow
      // (mobile) client this is the only sign the frozen-looking compile is alive.
      onPhase: (name) => postMessage({ type: "phase", name }),
      onOutput: (kind, text) => postMessage({ type: kind, text }),
    });
    postMessage({ type: "done", exitCode, ms: Math.round(performance.now() - t0) });
  } catch (err) {
    postMessage({ type: "error", text: String(err?.message ?? err) });
  }
};
