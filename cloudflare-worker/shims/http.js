// wasi:http for a Worker, which `preview3-shim` serves its browser build.

<<<<<<< HEAD
// The shim leaves `redirect` unset, which has `fetch` follow a redirect. To
// `wasi:http` a redirect is a response like another.
const fetchFollowing = globalThis.fetch;
globalThis.fetch = (url, init) => fetchFollowing(url, { ...init, redirect: "manual" });

export { client, types } from "@bytecodealliance/preview3-shim/http";
||||||| 036d00dee10
export { client, types } from "@bytecodealliance/preview3-shim/http";
=======
import { client as shim, types } from "@bytecodealliance/preview3-shim/http";
import { collect } from "./bytes.js";
import { unzipped } from "./kept.js";
import { giveUpTime, Turns } from "./turns.js";

export { types };

const OK = { tag: "ok", val: undefined };

// What a guest needs to read a body.
const BODY_HEADERS = new Set(["content-type", "content-encoding"]);

/// A client that sends one request at a time to a host in `gaps`, and the next
/// one that many milliseconds after the whole answer came, or later where the
/// host refuses one. A GET it refuses takes another turn. A request that cannot
/// have its turn soon is answered by a 429 whose `Retry-After` says when to come
/// back. The guest's instances cannot see each other, so a pace they keep together
/// is kept here, for as long as the client lives. What a host in `keeps` answers
/// with 200 and the text `holding` is kept in `kept` for `ms` milliseconds, and
/// asks the host for nothing until then.
export function createClient({ gaps = {}, keeps = {}, kept } = {}) {
  const turns = new Map(Object.entries(gaps).map(([host, gap]) => [host, new Turns(gap)]));

  // Sends `request` and reads the whole answer, which is then kept if it may be.
  async function exchange(request, host, url, isKept) {
    const response = await shim.send(request);
    const status = response.getStatusCode();
    const headers = response.getHeaders().copyAll().map(([name, value]) => [name, new TextDecoder().decode(value)]);
    const bytes = await bodyOf(response);
    if (host in gaps && (status === 429 || status === 503)) {
      const asked = new Headers(headers).get("retry-after");
      console.log(`[wado] ${host} answered ${status}, Retry-After: ${asked}`);
      return { refused: (Number.parseInt(asked, 10) || 0) * 1000 };
    }
    const shown = headers.filter(([name]) => BODY_HEADERS.has(name));
    if (isKept && status === 200) {
      const { ms, holding } = keeps[host];
      if (new TextDecoder().decode(bytes).includes(holding)) await kept.put(url, shown, bytes, ms);
    }
    return { status, headers: shown, bytes };
  }

  return {
    async send(request) {
      const host = request.getAuthority();
      const isGet = request.getMethod().tag === "get";
      const isKept = host in keeps && isGet;
      if (!isKept && !turns.has(host)) return shim.send(request);
      const url = `${host}${request.getPathWithQuery()}`;
      const find = () => (isKept ? kept.get(url) : undefined);
      const giveUp = giveUpTime();
      try {
        for (;;) {
          const found = find() ?? (await turns.get(host)?.take(url, giveUp, find));
          if (found?.body) {
            request._resolve(OK);
            return responseOf(200, found.headers, await unzipped(found.body));
          }
          if (found?.retryAfter) {
            request._resolve(OK);
            return refusal(found.retryAfter);
          }
          let answer;
          try {
            answer = await exchange(request, host, url, isKept);
          } finally {
            turns.get(host)?.end(found.turn, answer?.refused);
          }
          if (answer.refused === undefined) return responseOf(answer.status, answer.headers, answer.bytes);
          // A body cannot be sent twice.
          if (!isGet) return refusal(Math.max(1, answer.refused / 1000));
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
  const bytes = body ? await collect(body) : new Uint8Array();
  const ended = await trailers;
  if (ended.tag === "err") throw { payload: ended.val };
  return bytes;
}

const refusal = (seconds) => responseOf(429, [["retry-after", `${seconds}`]], new Uint8Array());

function responseOf(status, headers, bytes) {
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
>>>>>>> origin/main
