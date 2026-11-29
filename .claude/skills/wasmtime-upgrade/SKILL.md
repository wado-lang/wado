---
name: wasmtime-upgrade
description: Move the repository to a new wasmtime release — the wasmtime crates, the wasm-tools generation and cranelift-entity pinned with them, vendor/wasmtime, the WASI stdlib when its WIT changed, the store caps a new release adds, wado-run-webgpu with the wasi-gfx host crate it links, and the ICU runtime check. Use for any wasmtime version bump, major or patch.
---

# wasmtime Upgrade

`OLD` and `NEW` below are the two releases' tags, such as `v50.0.1` and
`v51.0.0`.

## 1. Read the release notes

```sh
gh release view "$NEW" -R bytecodealliance/wasmtime --json body --jq .body
```

Report to the user what is worth noting beyond the API breaks: GC and
collector changes, Component Model async behaviour made stricter, new default
limits, and security fixes.

A new default limit on a store guards against an untrusted guest, and a Wado
guest is the user's own program. `guest_store` in `wado-host/src/engine.rs`
lifts each such cap, and every host builds its guest stores through it. wasmtime
51's cap of 64 live fibers per store trapped `wado serve` past 64 handlers in
flight, until `guest_store` lifted it.

## 2. Re-pin the root workspace

In the root `Cargo.toml`:

- `wasmtime`, `wasmtime-wasi`, `wasmtime-wasi-http` and `wasmtime-wasi-tls`
  take the exact version (`=51.0.0`, say).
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
git -C vendor/wasmtime fetch --depth 1 origin tag "$OLD"   # the checkout is shallow
git -C vendor/wasmtime diff --stat "$OLD" "$NEW" -- crates/wasi/src/p3/wit crates/wasi-http/src/p3/wit crates/wasi-tls/src/p3/wit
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
4. Move `wgpu-core` and `wgpu-types` in `wado-run-webgpu/Cargo.toml` to the
   major the host crate's main is on, and adapt `src/host.rs` to the host
   crate's API there. Upstream's main may have moved past its last release.

Then, in `wado-run-webgpu/`, with lavapipe (`mesa-vulkan-drivers`) installed:

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
WADO="$PWD/../target/debug/wado" cargo test
```

Where the host crate changed how the runner waits on the GPU, measure GPT-2 on
WebGPU before and after, as `package-loam/benchmark/README.md` says. A test
run does not show the cost.

## 6. Move `wado-bundled-icu/runtime-check` with it

It path-depends on `vendor/wasmtime`, in a lock of its own. It needs the spike
asset its README builds; without one, `cargo check` reaches only as far as the
`include_bytes!` of the missing file. Commit the `Cargo.lock` it re-resolves.

## 7. Test and remeasure

- `mise run check-deps`, `mise run test`, then `mise run test-wado`.
- Remeasure with the `benchmark` skill. Its README's Environment line names
  wasmtime's version.
