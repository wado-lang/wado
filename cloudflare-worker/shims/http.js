// wasi:http for a Worker, which `preview3-shim` serves its browser build.

import { client as shim, types } from "@bytecodealliance/preview3-shim/http";

export { types };

// When the next request to each host may go, for the hosts that ask for a pace.
const next = new Map();

/// A client whose requests to a host in `gaps` start that many milliseconds
/// apart. The guest's instances cannot see each other, so a pace they keep
/// together is kept here, for as long as the isolate lives.
export function createClient(gaps = {}) {
  return {
    async send(request) {
      const host = request.getAuthority();
      if (host in gaps) {
        const now = Date.now();
        const turn = Math.max(now, next.get(host) ?? 0);
        next.set(host, turn + gaps[host]);
        if (turn > now) await new Promise((resolve) => setTimeout(resolve, turn - now));
      }
      return shim.send(request);
    },
  };
}
