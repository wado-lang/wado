---
name: wasmtime-upgrade
description: Applies to any wasmtime version bump, major or patch. Read this skill every time, rather than relying on memory of it.
---

# wasmtime Upgrade

`OLD` and `NEW` below are the two releases' tags, `v<version>`.

## 1. Read the release notes

```sh
gh release view "$NEW" -R bytecodealliance/wasmtime --json body --jq .body
```

Report to the user what is worth noting beyond the API breaks: GC and
collector changes, Component Model async behaviour made stricter, new default
limits, and security fixes.

A new default limit on a store guards against an untrusted guest, and a Wado
guest is the user's own program. `guest_store` in `wado-host/src/engine.rs`
lifts each such cap, and every host builds its guest stores through it.

Where the new version turns on by default what `wado-host/src/engine.rs` sets,
delete the setting. `Config::features` in `vendor/wasmtime` has the defaults.

## 2. Re-pin the root workspace

In the root `Cargo.toml`:

- `wasmtime`, `wasmtime-wasi`, `wasmtime-wasi-http` and `wasmtime-wasi-tls`
  take the exact version (`=<version>`).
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
return that wasmtime added propagates with `?`: `Poll<Result<…>>` accepts it.

## 5. Move `wado-run-webgpu` with it

It is a workspace of its own so that no root build compiles wgpu, but it links
`wado-host` by path, so it cannot resolve until it takes the same wasmtime.
Re-pin its `wasmtime`, `wasmtime-wasi` and `wat` in `wado-run-webgpu/Cargo.toml`.

`wasi-webgpu-wasmtime` and `wasi-gfx-runtime-shared` (wasi-gfx/wasi-gfx-runtime)
cap wasmtime with an upper bound. When no release accepts the new version, or
none has the fixes the comment above `[patch.crates-io]` names, patch them from
the fork `wado-lang/wasi-gfx-runtime`:

1. Where the fork's main and upstream's differ under `.github/`, have the user
   press "Sync fork" on GitHub first. Pushing a workflow change needs the
   `workflow` OAuth scope, which the session's token lacks.
2. Cut a new branch from upstream main, named `chore/` and what it moves to, as
   no branch of the fork is named yet. Keep the old ones, whose revs Wado's
   history pins. Cherry-pick the commits under the pinned rev that upstream
   still lacks. Where upstream lacks the new wasmtime, raise the workspace's
   `wasmtime` and `wasmtime-wasi` bounds, and
   `cargo update -p wasmtime -p wasmtime-wasi --precise <version>`. Then run
   `cargo test --workspace --exclude cts` and push to the fork. Nothing goes
   upstream as a pull request, since its guidelines want commit messages and
   descriptions written by a human: draft an issue for the user to file.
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
