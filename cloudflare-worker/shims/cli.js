// wasi:cli for a Worker: each `write-via-stream` drains to `console`.

import { chunks } from "./bytes.js";

/// The interfaces one instance imports, and `settled`, which resolves once none
/// of that instance's writes is in flight. A write lands only while `worker.mjs`
/// holds its request open, so each instance answers for its own.
///
/// `variables` is the environment the guest reads, as name and value pairs.
export function createCli(variables) {
  const inFlight = new Set();

  async function drain(kind, stream) {
    const decoder = new TextDecoder();
    let text = "";
    try {
      for await (const chunk of chunks(stream)) text += decoder.decode(chunk, { stream: true });
      text += decoder.decode();
      if (text) console.log(`[${kind}] ${text.trimEnd()}`);
      return { tag: "ok" };
    } catch (err) {
      // `error-code` is an enum; an arbitrary string cannot be lowered.
      return { tag: "err", val: err?.code === "EPIPE" ? "pipe" : "io" };
    }
  }

  function output(kind) {
    const writeViaStream = (stream) => {
      const done = drain(kind, stream);
      inFlight.add(done);
      return done.finally(() => inFlight.delete(done));
    };
    writeViaStream._isHostProvided = true;
    return { writeViaStream };
  }

  return {
    imports: {
      environment: {
        getArguments: () => [],
        getEnvironment: () => variables,
        getInitialCwd: () => undefined,
      },
      types: { OutputStream: class OutputStream {} },
      stdout: output("stdout"),
      stderr: output("stderr"),
    },
    async settled() {
      while (inFlight.size) await Promise.allSettled([...inFlight]);
    },
  };
}
