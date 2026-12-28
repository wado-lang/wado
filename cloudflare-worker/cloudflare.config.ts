import { defineConfig } from "cf/config";

export default defineConfig({
  worker: {
    name: "wado-http-bin",
    compatibilityDate: "2026-08-01",
    entrypoint: "worker.mjs",
  },
});
