# wado-manifest

`wado.toml` parsing and validation, `wado.lock` management, and dependency
resolution. See `README.md` for the crate's scope and status, and
[WEP: Package Manifest](../docs/wep-2026-02-14-package-manifest.md) for the
specification.

## Rules

- This crate must compile for `wasm32-unknown-unknown`. CI enforces it.
- It performs no I/O — no filesystem, no network, no env. Fetching is injected
  by `wado-cli` through the `DependencyProvider` seam; reading the disk belongs
  to the filesystem `CompilerHost` (`wado_lsp::host::discovery`). Keep both
  boundaries: this crate says where a dependency _belongs_, never what is there.
- A path is text. It is joined onto its declarer's directory, and `.` and
  `name/..` are folded out by text. Two spellings that fold to one text are one
  place; nothing else is.
- Symlinks are not resolved, and their edge cases are not handled: a loop, or
  one file reached under two names, is out of scope. No symlink fuzz.
