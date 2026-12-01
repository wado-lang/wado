// The worker behind runner.js's `runInWorker`: one `run` per instance, each
// event posted as it happens.
//
// Inbound: `{ options }`, `run`'s options without `onEvent`.
// Outbound: `{ event }`, then `{ result }` or `{ error }`.

import { run } from "./playground.js";

self.onmessage = async (e) => {
  try {
    const result = await run({ ...e.data.options, onEvent: (event) => postMessage({ event }) });
    postMessage({ result });
  } catch (err) {
    postMessage({ error: String(err?.message ?? err) });
  }
};
