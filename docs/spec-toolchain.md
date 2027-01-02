# Toolchain Requirements

What a machine needs to run the prebuilt `wado`, and the executables `wado exe`
links. A Wado program itself needs only a host that runs its component.

## Platforms

| Platform                    | Requirement                                                   |
| --------------------------- | ------------------------------------------------------------- |
| Linux `x86_64`, `aarch64`   | `/proc` mounted; no particular distribution, libc or library  |
| macOS `arm64`               | macOS 11 or later                                             |
| Windows `x86_64`, `aarch64` | Windows 10 or later, and the Visual C++ Redistributable (v14) |

On Linux `wado` is statically linked with musl, and so is every executable
`wado exe` links. Both resolve a host name through `/etc/hosts` and DNS alone.
A name that only a plugin of glibc's Name Service Switch knows, such as an mDNS
`.local` name, does not resolve.

`wado run-pjrt` and `wado run-webgpu` are separate programs. They load a
device's driver, so they need the libc that driver was built for.

## CPU

Compiling a program and running one that makes no TLS connection need nothing
beyond the architecture's baseline, unless the program itself uses SIMD.

HTTPS and TLS need these features:

- `x86_64`: AES, PCLMULQDQ, AVX, AVX2, BMI1, BMI2 and ADX, as most CPUs since
  about 2014 have
- `aarch64`: NEON, AES, PMULL and SHA-2, which a Raspberry Pi 4 lacks

Where one is missing, the first TLS connection stops the program with a message
naming the features. That covers a program's `wasi:http` and `wasi:tls`, and
what `wado` itself fetches: a remote module, or a package from a registry.

## What a Feature Needs

| Feature                                       | Linux                                | macOS              | Windows                          |
| --------------------------------------------- | ------------------------------------ | ------------------ | -------------------------------- |
| [`core:process`](./stdlib-core-process.md)    | Landlock ABI 6, which Linux 6.12 has | `sandbox-exec`     | not offered; use WSL2            |
| `wado exe`                                    | `cc`, such as GCC or Clang           | Command Line Tools | MSVC's `link.exe`; `x86_64` only |
| [Git sources](./spec-packages.md#git-sources) | `git`                                | `git`              | `git`                            |

A program asks `availability()` whether its host offers `core:process`.

## Building from Source

`wado` builds with the Rust version its `rust-toolchain.toml` names and a C
compiler. For a musl target, which is the host's own on a distribution such as
Alpine, that compiler is Clang.

On Linux the binary released is the musl target's. A build for a glibc target
needs the glibc it was linked with, or a later one.
