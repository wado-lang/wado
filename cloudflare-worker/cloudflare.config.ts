import { bindings, defineConfig } from "cf/config";

const perClient = (namespace: string) => bindings.rateLimit({ namespace, simple: { limit: 60, period: 60 } });

// `--mode` names the Worker of an MCP server; without it, that of
// `example/http_bin.wado`.
const ENVS = {
  skein: { RATE_LIMITER: perClient("1001") },
  kite: {
    RATE_LIMITER: perClient("1002"),
    // The pace arXiv asks for. `package-kite/src/arxiv.wado` cites it, and keeps
    // it within one instance.
    REQUEST_GAPS_MS: bindings.json({ "export.arxiv.org": 3_000, "arxiv.org": 15_000 }),
  },
};

export default defineConfig(({ mode }) => {
  const name = mode === "skein" || mode === "kite" ? mode : undefined;
  return {
    worker: {
      name: name ?? "http-bin",
      compatibilityDate: "2026-12-17",
      entrypoint: "worker.mjs",
      env: name ? ENVS[name] : {},
    },
  };
});
