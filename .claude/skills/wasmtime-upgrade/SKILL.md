---
name: wasmtime-upgrade
description: Move the repository to a new wasmtime release — the wasmtime crates, the wasm-tools generation and cranelift-entity pinned with them, vendor/wasmtime, the WASI stdlib when its WIT changed, and wado-run-webgpu with the wasi-gfx host crate it links. Use for any wasmtime version bump, major or patch.
---

# wasmtime Upgrade

## 1. Read the release notes

```sh
gh release view v51.0.0 -R bytecodealliance/wasmtime --json body --jq .body
```

Report to the user what is worth noting beyond the API breaks: GC and
collector changes, Component Model async behaviour made stricter, new default
limits, and security fixes.

## 2. Re-pin the root workspace

In the root `Cargo.toml`:

- `wasmtime`, `wasmtime-wasi`, `wasmtime-wasi-http` and `wasmtime-wasi-tls`
  take the exact version (`=51.0.0`).
- `cranelift-entity` takes the cranelift version that wasmtime release depends
  on.
- The wasm-tools family moves to wasmtime's generation, as the comment above
  those pins says. The comment is the procedure; `mise run check-deps` checks
  the result.

```sh
cargo update -p wasmtime -p wasmtime-wasi -p wasmtime-wasi-http -p wasmtime-wasi-tls
mise run sync-vendor   # vendor/wasmtime to Cargo.lock's version, the rest to latest
```

A lowercase `m` on `vendor/wasmtime` or `vendor/wasm-tools` afterwards is their
nested test-suite submodules, and is left alone.

## 3. Regenerate the WASI stdlib only if its WIT changed

Wado supports exactly the WASI version wasmtime implements.

```sh
git -C vendor/wasmtime fetch --depth 1 origin tag v50.0.1   # the checkout is shallow
git -C vendor/wasmtime diff --stat v50.0.1 v51.0.0 -- crates/wasi/src/p3/wit crates/wasi-http/src/p3/wit crates/wasi-tls/src/p3/wit
```

Empty output means nothing to regenerate. Otherwise run
`mise run update-stdlib-wasi` and commit what it writes.

## 4. Fix the API breaks

```sh
cargo clippy --all --all-features --all-targets -- -D warnings
```

Use clippy rather than `cargo build --all-targets`: the latter builds
`wado-runtime`'s lib test, which its `main` symbol makes fail on any version.

Read the new signature in the registry source before adapting a call. A fallible
return that wasmtime added (`Result` from a stream's `remaining()`, say)
propagates with `?`: `Poll<Result<…>>` accepts it.

## 5. Move `wado-run-webgpu` with it

It is a workspace of its own so that no root build compiles wgpu, but it links
`wado-host` by path, so it cannot resolve until it takes the same wasmtime.
Re-pin its `wasmtime`, `wasmtime-wasi` and `wat` in `wado-run-webgpu/Cargo.toml`.

`wasi-webgpu-wasmtime` and `wasi-gfx-runtime-shared` (wasi-gfx/wasi-gfx-runtime)
cap wasmtime with an upper bound. When no release accepts the new version,
patch them from the fork `wado-lang/wasi-gfx-runtime`:

1. Have the user press "Sync fork" on GitHub first. Upstream's workflow changes
   need the `workflow` OAuth scope to push, which the session's token lacks.
2. Branch from upstream main (`chore/wasmtime-<N>`), raise the workspace's
   `wasmtime` and `wasmtime-wasi` bounds, and
   `cargo update -p wasmtime -p wasmtime-wasi --precise <version>`. Then run
   `cargo check --workspace --all-targets` and push. Main is what an upstream
   pull request can target; the user sends that pull request.
3. Point `[patch.crates-io]` in `wado-run-webgpu/Cargo.toml` at the pushed rev,
   for both crates.

Then, in `wado-run-webgpu/`, with lavapipe (`mesa-vulkan-drivers`) installed:

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
WADO="$PWD/../target/debug/wado" cargo test
```

## 6. Test and remeasure

- `mise run check-deps`, `mise run test`, then `mise run test-wado`.
- Remeasure with the `benchmark` skill. Its README's Environment line names
  wasmtime's version.
