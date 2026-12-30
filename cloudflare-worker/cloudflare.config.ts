import { bindings, defineConfig } from "cf/config";

export default defineConfig({
  worker: {
    name: "http-bin",
    compatibilityDate: "2026-12-17",
    entrypoint: "worker.mjs",
    env: {
      // Per client address. Drop it to serve without a limit.
      RATE_LIMITER: bindings.rateLimit({ namespace: "1001", simple: { limit: 60, period: 60 } }),
    },
  },
});
