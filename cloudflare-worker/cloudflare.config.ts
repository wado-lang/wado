import { bindings, defineConfig } from "cf/config";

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
  },
}));
