// The worker behind runner.js: one call into playground.js per instance, each
// event posted as it happens.
//
// Inbound: `{ call: "run", options }`, `run`'s options without `onEvent`, or
// `{ call: "doc", source }`.
// Outbound: `{ event }`, then `{ result }` or `{ error }`.

import { doc, run } from "./playground.js";

const CALLS = {
  run: ({ options }) => run({ ...options, onEvent: (event) => postMessage({ event }) }),
  doc: ({ source }) => doc(source),
};

self.onmessage = async (e) => {
  try {
    const result = await CALLS[e.data.call](e.data);
    postMessage({ result });
  } catch (err) {
    postMessage({ error: String(err?.message ?? err) });
  }
};
