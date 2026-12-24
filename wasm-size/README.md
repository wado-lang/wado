# Wasm Size Comparison

Compares WebAssembly binary sizes across different languages.

## Languages

- **C** - via LLVM + wasi-libc
- **Rust** - wasm32-wasip1 target
- **Zig** - wasm32-wasi target
- **Moonbit** - wasm target with peter-jerry-ye/wasi
- **Wado** - WASI P3 component model (under development)

## Programs

- `hello_world` - Minimal "Hello, World!" program
- `pi_approx` - Pi approximation using Leibniz formula (1M iterations)
- `zlib` - gzip decompress from stdin (read gzip data from stdin, decompress, write to stdout)
- `sqlite_highlight` - SQL syntax highlighter (reads SQL from stdin, writes HTML to stdout).
  Wado uses the Gale-generated highlighter from `SQLite.g4`; Rust uses
  `tree-sitter` + `tree-sitter-sequel`.

## Results

Measured 2026-12-24 with rustc 1.100.0, Zig 0.17.1, wasi-sdk 35.0, and Moonbit
0.10.14 (`moonc v0.10.14+7d59c7ec9`, `moon` 0.1.20260920, `peter-jerry-ye/wasi`
0.25.0). Sizes are toolchain- but not host-dependent, so a row whose program,
dependencies and toolchain have not moved does not need remeasuring.

Moonbit stays at 0.10.14, the last release found that reads `moon.mod.json`.
0.10.16 and later reject it, and `peter-jerry-ye/wasi` 0.25.0, the latest
published, still ships one.

### hello_world

| Language | Size (bytes) |
| -------- | -----------: |
| wado     |        3,426 |
| c        |        5,939 |
| moonbit  |        9,313 |
| zig      |       31,421 |
| rust     |       37,429 |

### pi_approx

| Language | Size (bytes) |
| -------- | -----------: |
| wado     |        7,587 |
| c        |       18,861 |
| moonbit  |       23,593 |
| zig      |       36,087 |
| rust     |       56,811 |

### zlib

Reads gzip data from stdin and decompresses it.

| Language | Size (bytes) | Notes                                  |
| -------- | -----------: | -------------------------------------- |
<<<<<<< HEAD
| wado     |       26,106 | stdin + gzip decompress (core:zlib)    |
||||||| e8606ec7630
| wado     |       25,847 | stdin + gzip decompress (core:zlib)    |
=======
| wado     |       25,847 | stdin + gzip decompress (core:deflate) |
>>>>>>> origin/main
| c        |       36,316 | stdin + gzip decompress (zlib 1.3.1)   |
| zig      |       47,393 | stdin + gzip decompress (std.compress) |
| rust     |       91,141 | stdin + gzip decompress (zlib-rs)      |

### sqlite_highlight

Reads SQL from stdin and writes syntax-highlighted HTML to stdout.

| Language | Size (bytes) | Notes                                       |
| -------- | -----------: | ------------------------------------------- |
| wado     |      343,394 | Gale-generated highlighter from `SQLite.g4` |
| rust     |    3,489,763 | tree-sitter + tree-sitter-sequel            |

## Usage

```sh
# Install mise-managed tools
mise install

# Show other dependency requirements
mise run install-deps

# Build all and report sizes
mise run report-wasm-size

# Clean build artifacts
mise run clean
```

## Size Optimization Flags

All languages are compiled with size optimization and symbol stripping enabled:

| Language | WASI Version | Optimization Flags                                                            | Notes                                        |
| -------- | ------------ | ----------------------------------------------------------------------------- | -------------------------------------------- |
| C        | Preview 1    | `-Oz -Wl,--strip-all`                                                         | Aggressive size opt + strip all symbols      |
| Rust     | Preview 1    | `opt-level="z"`, `lto=true`, `codegen-units=1`, `strip=true`, `panic="abort"` | Configured in Cargo.toml `[profile.release]` |
| Zig      | Preview 1    | `-O ReleaseSmall`                                                             | Built-in size optimization mode              |
| Moonbit  | Preview 1    | `--release --strip`                                                           | Release mode + strip symbols                 |
| Wado     | Preview 3    | `-Os`                                                                         | Component model                              |

## Requirements

### Managed by mise

Run `mise install` to install:

- **Zig** - wasm32-wasi target
- **wasi-sdk** - clang + wasi-sysroot, for C and the Rust `sqlite_highlight`
  tree-sitter parser

wasmtime is inherited from the root `mise.toml`.

### Manual installation

```sh
rustup target add wasm32-wasip1  # Rust wasm target
curl -fsSL https://cli.moonbitlang.com/install/unix.sh | bash -s '0.10.14+7d59c7ec9'  # Moonbit
```
