# WEP: Native Executables

## Context

A Wado program reaches its users today as a component that `wado run` or
another Wasm host runs. A command-line tool distributed that way asks every user
to install a runtime first, and few will. The tool must ship as one native
executable that runs with nothing else installed.

The intended workflow builds on CI, one job per platform. Each job fetches the
release `wado` for its platform and builds the executable for that same
platform. A build therefore only has to target the host it runs on.

## Decision

### `wado build --exe` links a native executable

`wado build --exe` builds the program and links it, with the system linker, into
one executable for the host. The executable holds:

- the Wado runtime: `wado-host` without its `toolchain` feature, on a wasmtime
  that has no Cranelift;
- the program's component, compiled ahead of time to machine code (`.cwasm`).

Nothing is fetched at build time or at run time.

### The release `wado` carries the runtime as a static library

The release workflow builds the runtime as a static library
(`libwado_runtime.a`, or `wado_runtime.lib` on Windows) and embeds it in the
`wado` binary. It also records the native libraries the runtime needs, as
`rustc --print native-static-libs` reports them, so `wado build --exe` passes
the linker the same list.

### The component goes in an object file of its own

`wado build --exe` compiles the component with `Engine::precompile_component`
for the host. It wraps the result in an object file with the `object` crate, as
one page-aligned section of the read-only, executable segment (`__TEXT` on
macOS, `.text` on ELF and PE), under a symbol the runtime reads. The runtime
finds the component by that symbol and never reads its own file to find it.

The runtime runs the code where it lies. It loads the component with
`Component::deserialize_raw`, which uses the memory it is given rather than a
copy. Its `Engine` takes a `CustomCodeMemory` whose `publish_executable` changes
nothing, since the linker already mapped that memory executable. No page is
remapped from writable to executable, so a notarized macOS executable needs no
JIT entitlement (`com.apple.security.cs.allow-jit` or
`com.apple.security.cs.allow-unsigned-executable-memory`).

The runtime and the compiler that produced the `.cwasm` must configure the
`Engine` identically, or wasmtime refuses the code. `wado-host`'s
`default_config` is the one source of that configuration, and the runtime library
and the compiler come from the same release.

### The system linker links, and signs on macOS

`wado build --exe` calls the linker the host already has: `cc` on Linux, the
Xcode Command Line Tools' `ld` on macOS, and MSVC's `link.exe` on Windows.

When it finds none, the error says so, names the linker it looked for, and tells
the user to install that linker or a compatible one. It recommends none: any
linker the host's C toolchain uses will do.

On macOS, Apple's linker ad-hoc signs its output, as it does every executable it
links. A distributor then signs it with a Developer ID and notarizes it as any
other executable. Wado ships no code that writes Mach-O or a code signature.

### The executable grants what `wado run` grants

The executable reaches what `wado run` grants a program given no flags. Its
filesystem is the current directory and what lies under it. The limit guards the
user's machine against a bug in the program, not against a malicious one.

Every argument belongs to the program, so the executable takes no flag of its
own to widen the grant.

### What was rejected

#### Append the component to a prebuilt executable

`deno compile` and `bun build --compile` work this way, and the `libsui` crate
offers it. Appending breaks the code signature on macOS, so the tool has to
rewrite the Mach-O load commands and sign the binary again. `libsui` does both,
but it belongs to Deno, whose own development ends after Cloudflare's
acquisition. Writing that part ourselves keeps hundreds of lines of Mach-O and
code-signing logic for what a linker already does.

#### Generate a Rust crate and build it with cargo

This embeds the component with `include_bytes!` and links `wado-host` from
source. It works, but every build needs a Rust toolchain and a full wasmtime
build.

#### Link with a linker written in Rust

`libwild` links ELF only, and a static musl link with it still needs the musl
startup objects and `libc.a`. That is a toolchain to ship.

#### Compile the Wasm to C

wasm2c and similar tools translate no Wasm GC, stack switching or Component Model
code, all of which Wado emits.

## Roadmap

- [ ] A `wado-runtime` crate builds `wado-host` without `toolchain`, on wasmtime
  without Cranelift, as a static library that runs an embedded `.cwasm`.
- [ ] The release workflow embeds that library and its native library list in
  `wado`.
- [ ] `wado build --exe` precompiles the component, writes its object file and
  runs the linker, and an integration test runs the executable it produces
  on each CI platform.
- [ ] A notarized macOS executable runs with no entitlement. This holds only if
  loading writes nothing into the `.cwasm`: wasmtime applies no relocation
  to it, and `MmapVec::from_raw` skips `make_readonly`.
