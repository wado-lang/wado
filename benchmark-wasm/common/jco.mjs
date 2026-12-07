// Runs a Wado component that jco transpiled: `node jco.mjs <dir>/<name>.js`.
import { resolve } from "node:path";

const m = await import(resolve(process.argv[2]));
await m.run.run();
// The WASI shim writes stdout from a worker that is torn down once the event
// loop empties, dropping lines still queued, so the loop stays open a second.
await new Promise((r) => setTimeout(r, 1000));
