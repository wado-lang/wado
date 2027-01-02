// wasi:http for a Worker, which `preview3-shim` serves its browser build.

import { client as shim, types } from "@bytecodealliance/preview3-shim/http";

export { types };

// The longest a request waits for its turn, in milliseconds.
const MAX_WAIT = 20_000;

// How long a request may keep the others out. A Worker stops one whose client
// has left, and then nothing says that it ended.
const LEASE = 30_000;

// How often to ask whether the request under way has ended.
const POLL = 250;

// When the next request to each host may go, for the hosts that ask for a pace.
const next = new Map();

/// A client that sends one request at a time to a host in `gaps`, and the next
/// one that many milliseconds after the answer to it began. The guest's instances
/// cannot see each other, so a pace they keep together is kept here, for as long
/// as the isolate lives.
export function createClient(gaps = {}) {
  return {
    async send(request) {
      const host = request.getAuthority();
      if (!(host in gaps)) return shim.send(request);
      const lease = await turnAt(host);
      try {
        return await shim.send(request);
      } finally {
        // Past its lease another may be under way.
        if (next.get(host) === lease) next.set(host, Date.now() + gaps[host]);
      }
    },
  };
}

// Waits until a request to `host` may go, and resolves to the end of its lease.
// Nothing is reserved for one that waits, so one that gives up leaves no turn
// empty.
async function turnAt(host) {
  const wanted = Date.now();
  for (;;) {
    const now = Date.now();
    const left = (next.get(host) ?? 0) - now;
    if (left <= 0) {
      next.set(host, now + LEASE);
      return now + LEASE;
    }
    const wait = Math.min(left, POLL);
    if (now + wait - wanted > MAX_WAIT) {
      throw Object.assign(new Error(`too many requests wait for ${host}`), {
        payload: { tag: "connection-limit-reached" },
      });
    }
    await new Promise((resolve) => setTimeout(resolve, wait));
  }
}
