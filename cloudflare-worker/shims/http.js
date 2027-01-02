// wasi:http for a Worker, which `preview3-shim` serves its browser build.

import { client as shim, types } from "@bytecodealliance/preview3-shim/http";
import { collect } from "./bytes.js";
import { unzipped } from "./kept.js";

export { types };

const OK = { tag: "ok", val: undefined };

// What a guest needs to read a body that is kept.
const KEPT_HEADERS = new Set(["content-type", "content-encoding"]);

// The longest a request waits for its turn, in milliseconds.
const MAX_WAIT = 50_000;

// How long a request may keep the others out. A Worker stops one whose client
// has left, and then nothing says that it ended.
const LEASE = 30_000;

// How often to ask whether the request under way has ended.
const POLL = 250;

// When the next request to each host may go, for the hosts that ask for a pace,
// and the requests that wait for it.
const next = new Map();
const waiting = new Map();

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
        const found = find() ?? (host in gaps ? await turnAt(host, url, gaps[host], find) : undefined);
        if (found?.body || found?.retryAfter) request._resolve(OK);
        if (found?.body) return responseOf(found.headers, await unzipped(found.body));
        if (found?.retryAfter) return responseOf([["retry-after", `${found.retryAfter}`]], new Uint8Array(), 429);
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

function responseOf(headers, bytes, status = 200) {
  const fields = types.Fields.fromList(headers.map(([name, value]) => [name, new TextEncoder().encode(value)]));
  const [response] = types.Response.new(fields, whole(bytes), Promise.resolve(OK));
  response.setStatusCode(status);
  return response;
}

// In one chunk. A Worker's own streams give small ones, and the guest waits
// milliseconds for each.
async function* whole(bytes) {
  yield bytes;
}

// Waits until a request for `url` at `host` may go, and resolves to `{ lease }`,
// the end of its lease. If `find` finds the answer meanwhile, resolves to that
// instead, and where the wait would be too long, to `{ retryAfter }` in seconds.
// Nothing is reserved for one that waits, so one that gives up leaves no turn
// empty.
async function turnAt(host, url, gap, find) {
  const giveUp = Date.now() + MAX_WAIT;
  const queue = waiting.get(host) ?? new Set();
  waiting.set(host, queue);
  const self = { url, giveUp };

  const left = () => (next.get(host) ?? 0) - Date.now();
  // How long the others take. Two that want one URL take one turn.
  const expected = () => {
    const others = [...queue].filter((other) => other.url !== url && other.giveUp > Date.now());
    return Math.min(left(), gap) + gap * new Set(others.map((other) => other.url)).size;
  };
  const refusal = () => ({ retryAfter: Math.max(1, Math.ceil(expected() / 1000)) });

  if (left() > 0 && expected() > MAX_WAIT) return refusal();
  queue.add(self);
  try {
    for (;;) {
      if (left() <= 0) {
        const lease = Date.now() + LEASE;
        next.set(host, lease);
        return { lease };
      }
      const wait = Math.min(left(), POLL);
      if (Date.now() + wait > giveUp) return refusal();
      await new Promise((resolve) => setTimeout(resolve, wait));
      const found = find();
      if (found) return found;
    }
  } finally {
    queue.delete(self);
  }
}
