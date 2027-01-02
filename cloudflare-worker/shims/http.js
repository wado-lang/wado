// wasi:http for a Worker, which `preview3-shim` serves its browser build.

import { client as shim, types } from "@bytecodealliance/preview3-shim/http";
import { collect } from "./bytes.js";
import { unzipped } from "./kept.js";

export { types };

const OK = { tag: "ok", val: undefined };

// What a guest needs to read a body that is kept.
const KEPT_HEADERS = new Set(["content-type", "content-encoding"]);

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
/// one that many milliseconds after the answer to it began, or after all of it
/// came where it is kept. The guest's instances cannot see each other, so a pace
/// they keep together is kept here, for as long as the isolate lives. What a host
/// in `keeps` answers with 200 and the text `holding` is kept in `kept` for `ms`
/// milliseconds, and asks the host for nothing until then.
export function createClient({ gaps = {}, keeps = {}, kept } = {}) {
  return {
    async send(request) {
      const host = request.getAuthority();
      const isKept = host in keeps && request.getMethod().tag === "get";
      const url = `${host}${request.getPathWithQuery()}`;
      const find = () => (isKept ? kept.get(url) : undefined);
      try {
        const found = find() ?? (host in gaps ? await turnAt(host, find) : undefined);
        if (found?.body) {
          request._resolve(OK);
          return responseOf(found.headers, await unzipped(found.body));
        }
        try {
          const response = await shim.send(request);
          if (!isKept || response.getStatusCode() !== 200) return response;
          const headers = response.getHeaders().copyAll().filter(([name]) => KEPT_HEADERS.has(name));
          const bytes = await bodyOf(response);
          const texts = headers.map(([name, value]) => [name, new TextDecoder().decode(value)]);
          const { ms, holding } = keeps[host];
          if (new TextDecoder().decode(bytes).includes(holding)) await kept.put(url, texts, bytes, ms);
          return responseOf(texts, bytes);
        } finally {
          // Past its lease another may be under way.
          if (found && next.get(host) === found.lease) next.set(host, Date.now() + gaps[host]);
        }
      } catch (err) {
        const payload = err?.payload ?? { tag: "internal-error", val: String(err?.message ?? err) };
        request._resolve({ tag: "err", val: payload });
        throw Object.assign(new Error(payload.tag), { payload });
      }
    },
  };
}

async function bodyOf(response) {
  const [body, trailers] = types.Response.consumeBody(response, Promise.resolve(OK));
  const bytes = await collect(body);
  const ended = await trailers;
  if (ended.tag === "err") throw { payload: ended.val };
  return bytes;
}

function responseOf(headers, bytes) {
  const fields = types.Fields.fromList(headers.map(([name, value]) => [name, new TextEncoder().encode(value)]));
  const [response] = types.Response.new(fields, whole(bytes), Promise.resolve(OK));
  return response;
}

// In one chunk. A Worker's own streams give small ones, and the guest waits
// milliseconds for each.
async function* whole(bytes) {
  yield bytes;
}

// Waits until a request to `host` may go, and resolves to `{ lease }`, the end
// of its lease. If `find` finds the answer meanwhile, resolves to that instead.
// Nothing is reserved for one that waits, so one that gives up leaves no turn
// empty.
async function turnAt(host, find) {
  const wanted = Date.now();
  for (;;) {
    const now = Date.now();
    const left = (next.get(host) ?? 0) - now;
    if (left <= 0) {
      next.set(host, now + LEASE);
      return { lease: now + LEASE };
    }
    const wait = Math.min(left, POLL);
    if (now + wait - wanted > MAX_WAIT) throw { payload: { tag: "connection-limit-reached" } };
    await new Promise((resolve) => setTimeout(resolve, wait));
    const found = find();
    if (found) return found;
  }
}
