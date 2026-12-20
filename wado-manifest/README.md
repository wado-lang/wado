# wado-manifest

Parsing, validation, and dependency resolution for `wado.toml` and `wado.lock`.

Pure and `wasm32-unknown-unknown`-safe: this crate models and resolves the
dependency graph but performs **no I/O**. Network and git fetching are injected
by `wado-cli` through the `DependencyProvider` seam; reading the disk belongs to
the filesystem `CompilerHost` (`wado_lsp::host::discovery`).

[The packages spec](../docs/spec-packages.md) states the rules it implements,
and [WEP: Package Manifest](../docs/wep-2026-02-14-package-manifest.md#known-gaps)
what is not built yet.

## What it does

- `Manifest` — parse + validate `wado.toml` (`[package]`, `[world]`,
  `[registries]`, `[dependencies]`, …).
- `WorkspaceManifest` — parse + validate `wado-workspace.toml`.
- `LockFile` — read/write `wado.lock`.
- `resolve` — solve the dependency graph with PubGrub through a
  `DependencyProvider` and produce locked packages.
