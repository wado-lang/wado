import { bindings, defineConfig, exports } from "cf/config";

<<<<<<< HEAD
// `--mode skein` names the Worker of `package-skein`; without it,
// that of `example/http_bin.wado`.
export default defineConfig(({ mode }) => ({
  worker: {
    name: mode === "skein" ? "skein" : "http-bin",
    compatibilityDate: "2026-12-17",
    entrypoint: "worker.mjs",
    env: mode === "skein"
      ? {
        RATE_LIMITER: bindings.rateLimit({ namespace: "1001", simple: { limit: 60, period: 60 } }),
        GUEST_ENV: bindings.text("SKEIN_SEAL_KEY SKEIN_SEAL_KEY_PREVIOUS SKEIN_CLIENT_KEY SKEIN_CLIENT_KEY_PREVIOUS"),
        // Each `_PREVIOUS` is there only while a key is being replaced.
        SKEIN_SEAL_KEY: bindings.secret(),
        SKEIN_CLIENT_KEY: bindings.secret(),
      }
      : {},
||||||| 036d00dee10
// `--mode skein` names the Worker of `package-skein`; without it,
// that of `example/http_bin.wado`.
export default defineConfig(({ mode }) => ({
  worker: {
    name: mode === "skein" ? "skein" : "http-bin",
    compatibilityDate: "2026-12-17",
    entrypoint: "worker.mjs",
    env: mode === "skein"
      ? { RATE_LIMITER: bindings.rateLimit({ namespace: "1001", simple: { limit: 60, period: 60 } }) }
      : {},
=======
const perClient = (namespace: string) => bindings.rateLimit({ namespace, simple: { limit: 60, period: 60 } });

// `--mode` names the Worker of an MCP server; without it, that of
// `example/http_bin.wado`.
const SERVERS = {
  skein: { env: { RATE_LIMITER: perClient("1001") } },
  kite: {
    env: {
      RATE_LIMITER: perClient("1002"),
      // One object serves all, so that arXiv sees one pace.
      SERVICE: bindings.durableObject({ worker: "kite", exportName: "Service" }),
      // The pace arXiv asks for, which `package-kite/src/arxiv.wado` cites.
      REQUEST_GAPS_MS: bindings.json({ "export.arxiv.org": 3_000, "arxiv.org": 15_000 }),
      // A paper's page changes only when its authors send another version. What
      // holds no `<article` is some other page, such as one for an outage.
      KEEP: bindings.json({ "arxiv.org": { ms: 24 * 60 * 60_000, holding: "<article" } }),
    },
    exports: { Service: exports.durableObject({ storage: "sqlite" }) },
>>>>>>> origin/main
  },
};

export default defineConfig(({ mode }) => {
  const name = mode === "skein" || mode === "kite" ? mode : undefined;
  return {
    worker: {
      name: name ?? "http-bin",
      compatibilityDate: "2026-12-17",
      entrypoint: "worker.mjs",
      ...(name ? SERVERS[name] : {}),
    },
  };
});
