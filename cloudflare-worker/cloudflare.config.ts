import { bindings, defineConfig } from "cf/config";

// `--mode bluesky-mcp` names the Worker of `example/bluesky-mcp`; without it,
// that of `example/http_bin.wado`.
export default defineConfig(({ mode }) => ({
  worker: {
    name: mode === "bluesky-mcp" ? "bluesky-mcp" : "http-bin",
    compatibilityDate: "2026-12-17",
    entrypoint: "worker.mjs",
    env: mode === "bluesky-mcp"
      ? { RATE_LIMITER: bindings.rateLimit({ namespace: "1001", simple: { limit: 60, period: 60 } }) }
      : {},
  },
}));
