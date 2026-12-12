# WEP: CLI Subcommands for Package Management

## Context

[WEP: Package Manifest](./wep-2026-02-14-package-manifest.md) designs
`wado.toml` and `wado.lock`. This WEP designs the commands that work on them.

Cargo's dependency commands grew piecemeal. `cargo update` touches only
`Cargo.lock`, raising a requirement in `Cargo.toml` takes a third-party tool
(`cargo upgrade`), and a breaking update is nightly-only
(`cargo update --breaking`). Wado can design one set from the start.

A library should keep loose requirements, so its consumers have room. An
application should tighten its requirements to the versions it tested. The
commands should serve both.

[Packages](./spec-packages.md#tools) states the rules of the commands that are
built.

## Decision

### The commands

```sh
wado init | new <dir>              # create a package
wado workspace init | new | add    # create a workspace, or add a package to it
wado add <key> [source]            # declare a dependency
wado remove <key>                  # remove one
wado update [<key>]                # resolve within the requirements
wado update --pin [<key>]          # ... and raise each requirement to what resolved
wado update --breaking [<key>]     # ... across major versions
wado fetch                         # download what the lock pins
wado list [filter]                 # list the cache
wado clean                         # evict what the lock can rebuild
wado tool <key | file> [-- args]   # run a dependency's command, or a file
```

None prompts: a flag gives what the directory and the workspace do not.
`wado workspace` is a family of its own because it edits
`wado-workspace.toml`. A command on one member, such as `publish`, stays
top-level.

### `compile` builds a file, `build` the package

`wado compile` compiles the one file it is given, and embeds nothing.
`wado build` builds every world the package declares and embeds the
`[package]` metadata; `run`, `serve`, `test` and `publish` share it. A bare
`wado compile` once built the package, so its behavior hung on the shape of its
argument. One more command name removed that, as `rustc` and `cargo build`
split the same two jobs.

Each command plays one role toward the dependency graph:

- Resolving writes the lock: `update`, `fetch`, `add`, `remove`.
- Consuming reads the graph to build or analyze code: `compile`, `build`,
  `exe`, `run`, `serve`, `test`, `publish`, `tool`, `check`, `doc`, `wit`,
  `dump`, `query`, `lean`. One whose lock is stale resolves through the core a
  build uses, so there is one resolver.
- `list` and `clean` read the cache alone.
- `init`, `new`, `workspace`, `format`, `syntax`, `spec` and `lsp` touch no
  dependency state.

Every command that reads the graph takes `--locked`, `--offline` and
`--frozen`, as Cargo's do, and one gate guards every write of a lock and every
fetch, so a flag cannot miss a writer.

### How far a command goes for a cold cache

`check` acquires as a build does: a tree where `wado run` works is a tree where
`wado check` works. `query` alone holds back. It pulls only what the lock pins,
and reports an unpinned version rather than listing versions, because an editor
asks it on every edit and must never wait on a registry. The language server
resolves offline and hands what it lacks to a prefetcher, so a later request
resolves what this one could not.

`check` runs a build's every phase, codegen included, so no diagnostic is lost,
at `O0`, since it throws the component away.

### Three update modes

`wado update` moves the lock within the requirements and leaves `wado.toml`
alone, which suits a library. `--pin` also writes each resolved version back
into its requirement, keeping the operator, which suits an application.
`--breaking` resolves past the requirements, across major versions, and writes
both. `--pin` is shorter than `--sync-toml` and says the intent.
`--breaking` is a flag rather than a separate `upgrade` command, so the update
family stays one command.

### The cache is browsable

Dependencies live under a visible `~/wado/`, laid out by host and path as
[ghq](https://github.com/x-motemen/ghq) lays out clones, rather than in a
content-addressed store like Cargo's. A dependency is source a person depends
on, so it should be one `cd` away, and Wasm packages are small enough that
browsability costs little storage. A root shared with `ghq` shares its clones.

`run` and `serve` keep the Wasm they built, never machine code. Wasmtime
validates a component each time it loads one, while a precompiled `.cwasm` is
run as written, so caching machine code would trust whatever replaced the file.

### `wado tool`

A dependency that declares a command world can be run as a tool, from
`[dependencies]` or `[dev-dependencies]`. The name is Go's (`go tool`): it says
what runs, not that only development runs it.

## Roadmap

- [x] `wado new` and `wado init`: create a package in
  [the standard layout](./spec-package-standard.md). A package it creates
  holds the required root files and passes `wado test`.

## Known gaps

- `wado add`, `wado remove` and `wado list` do not exist.
- `wado update` takes no key and no `--pin` or `--breaking`: it resolves every
  dependency within the requirements.
- `wado publish` does not verify its build against a full, fresh lock, as
  `cargo publish` does.
- `wado build --lib` is withdrawn. A library has no command entry point, and
  building one into `wasi:cli/command` with a stubbed `run` never surfaced its
  `export` items. `[package].lib` stays the data model until a world fits
  libraries.
- `wado doc` parses one module and resolves no imports, so it cannot follow a
  type a dependency defines, or a `pub use` across packages.
