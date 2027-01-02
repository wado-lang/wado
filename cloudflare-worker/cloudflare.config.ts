import { bindings, defineConfig, exports } from "cf/config";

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
