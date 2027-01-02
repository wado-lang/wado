// wasi:http for a Worker, which `preview3-shim` serves its browser build.

// The shim leaves `redirect` unset, which has `fetch` follow a redirect. To
// `wasi:http` a redirect is a response like another.
const fetchFollowing = globalThis.fetch;
globalThis.fetch = (url, init) => fetchFollowing(url, { ...init, redirect: "manual" });

export { client, types } from "@bytecodealliance/preview3-shim/http";
