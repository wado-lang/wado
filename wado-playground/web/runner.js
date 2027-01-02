// `run` and `doc`, each in a worker of its own, so a slow compile does not
// freeze the page and a runaway program can be stopped. This module imports
// nothing heavy: the compiler and jco load in the worker.

import { checkRunOptions } from "./run-options.js";

/**
 * Start `run(options)` in a new worker. Returns `{ result, cancel }`:
 * `result` settles as `run` would, and `cancel()` terminates the worker,
 * rejecting `result` if it has not settled. Malformed options throw the
 * `TypeError` `run` would, before any worker starts.
 */
export function runInWorker(options) {
  checkRunOptions(options);
  const { onEvent, ...rest } = options;
  return inWorker({ call: "run", options: rest }, onEvent);
}

/**
 * Start `doc(source)` in a new worker. Returns `{ result, cancel }` as
 * `runInWorker` does.
 */
export function docInWorker(source) {
  return inWorker({ call: "doc", source }, () => {});
}

function inWorker(message, onEvent) {
  const worker = new Worker(new URL("./runner-worker.js", import.meta.url), { type: "module" });
  let cancel;
  const result = new Promise((resolve, reject) => {
    cancel = () => reject(new Error("cancelled"));
    worker.onmessage = (e) => {
      const { event, result, error } = e.data;
      if (event) onEvent(event);
      else if (result) resolve(result);
      else reject(new Error(error));
    };
    worker.onerror = (e) => reject(new Error(e.message || "worker error"));
    worker.postMessage(message);
  }).finally(() => worker.terminate());
  return { result, cancel };
}
