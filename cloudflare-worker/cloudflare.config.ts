import { defineConfig } from "cf/config";

export default defineConfig({
  worker: {
    name: "wado-http-bin",
    compatibilityDate: "2026-12-17",
    entrypoint: "worker.mjs",
  },
});
