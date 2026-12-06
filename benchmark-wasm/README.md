# Wasm Characteristics Benchmarks

What WebAssembly does well and what it does badly, seen through three languages
that compile to it: C, Rust and Wado.

Each benchmark is one algorithm, written the way each language would write it,
not ported line by line. Every row prints the same result, which the table of
each benchmark lists, so all rows do the same computation.

[`benchmark/`](../benchmark/README.md) answers another question: how Wado
compares with the fastest native implementation of a task, library against
library. Here every Wasm row runs the same algorithm on the same engine, so a
gap between two Wasm rows is the compiler and the language, and a gap between a
language's Wasm row and its native row is Wasm.

Environment: Wado 2026-12-06, wasmtime 51.0.0, gcc 13.3.0, wasi-sdk 34 (clang
23.1.0), rustc 1.100.1, Ubuntu 24.04 x86_64 (Linux 6.18), a cloud VM.

## Method

Five rows per benchmark:

| Row           | Built with                                                                  | Runs on  |
| ------------- | --------------------------------------------------------------------------- | -------- |
| C (native)    | `gcc -O3`                                                                   | the host |
| Rust (native) | `rustc -C opt-level=3 -C codegen-units=1 -C panic=abort`                    | the host |
| C (Wasm)      | wasi-sdk `clang --target=wasm32-wasip1 -O3 -msimd128`                       | wasmtime |
| Rust (Wasm)   | the same `rustc` flags, `--target wasm32-wasip1 -C target-feature=+simd128` | wasmtime |
| Wado (Wasm)   | `wado compile -O2`, no profile (no benchmark here records one)              | wasmtime |

Every Wasm row runs on the `wasmtime` CLI, the version Wado embeds, under one
set of flags (`WASMTIME_FLAGS` in [`run.sh`](./run.sh)). Spectre mitigation is
off, as in `benchmark/`, since the native rows run unguarded. The GC settings
are those `wado run` uses and reach only Wado, the one row that allocates on the
GC heap. No row runs `wasm-opt`.

Each program times itself with one harness ([`common/`](./common/), and
`core:benchmark` for Wado): one warmup, then batches calibrated to about one
second. Each figure is the best of three runs. `vs best` is the fastest row's
throughput over this row's (1.00x = fastest).

## Results

### N-body

Five planets under gravity, 100,000 steps per iteration: scalar `f64`
arithmetic over a small array of structs. Result: `-0.169079859`.

| Implementation |      Throughput | ms/iter | vs best |
| -------------- | --------------: | ------: | ------- |
| C (native)     | 19.66 M steps/s |   5.086 | 1.27x   |
| Rust (native)  | 24.99 M steps/s |   4.001 | 1.00x   |
| C (Wasm)       | 17.09 M steps/s |   5.851 | 1.46x   |
| Rust (Wasm)    | 23.56 M steps/s |   4.244 | 1.06x   |
| Wado (Wasm)    | 10.22 M steps/s |   9.783 | 2.45x   |

C and Rust size the array at five bodies, a constant, so the compiler unrolls
the pair loop. Wado's bodies are a `List` of GC structs, read and written
through references.

### Fannkuch-redux

Every permutation of 1..9, each flipped until 1 is first: small integer arrays
and short, data-dependent loops. Result: `8629 30`.

| Implementation |      Throughput | ms/iter | vs best |
| -------------- | --------------: | ------: | ------- |
| C (native)     | 20.61 M perms/s |  17.605 | 1.00x   |
| Rust (native)  | 15.49 M perms/s |  23.420 | 1.33x   |
| C (Wasm)       | 14.51 M perms/s |  25.009 | 1.42x   |
| Rust (Wasm)    | 15.30 M perms/s |  23.720 | 1.35x   |
| Wado (Wasm)    |  9.43 M perms/s |  38.494 | 2.19x   |

C and Rust index linear memory, where wasmtime adds no check of its own: a
guard region of virtual memory catches an access out of range. A Wado `List` is
a GC array, and wasmtime checks the index of each `array.get` and `array.set`.

### Binary-trees

Builds and walks one tree of depth 15, then many of depth 4 to 14 beside one
long-lived tree of depth 14: one allocation per node, most dying young. Result: `3222190`
nodes.

| Implementation |      Throughput | ms/iter | vs best |
| -------------- | --------------: | ------: | ------- |
| C (native)     | 63.61 M nodes/s |  50.653 | 1.42x   |
| Rust (native)  | 56.79 M nodes/s |  56.734 | 1.59x   |
| C (Wasm)       | 59.96 M nodes/s |  53.736 | 1.51x   |
| Rust (Wasm)    | 44.78 M nodes/s |  71.958 | 2.02x   |
| Wado (Wasm)    | 90.26 M nodes/s |  35.699 | 1.00x   |

C calls `malloc` and `free` per node, Rust allocates a `Box` and drops it: glibc
natively, wasi-libc's dlmalloc and Rust's dlmalloc in Wasm. Wado allocates on
the WasmGC heap, where wasmtime's copying collector bump-allocates and never
touches a node that is dead when it collects.

### Bytecode interpreter

A stack machine running a counted loop of 1,000,000 iterations, 17 instructions
each: one dispatch per instruction. Result: `2028822816`.

| Implementation |        Throughput | ms/iter | vs best |
| -------------- | ----------------: | ------: | ------- |
| C (native)     | 761.49 M instrs/s |  22.325 | 1.00x   |
| Rust (native)  | 660.56 M instrs/s |  25.736 | 1.15x   |
| C (Wasm)       | 732.51 M instrs/s |  23.208 | 1.04x   |
| Rust (Wasm)    | 330.17 M instrs/s |  51.489 | 2.31x   |
| Wado (Wasm)    | 152.64 M instrs/s | 111.370 | 4.99x   |

C dispatches with a `switch` on an `enum` field, Rust and Wado with a `match` on
an enum with payloads. Each instruction reads and writes a 256-slot stack.

Rust checks every index. Natively the checks cost nothing measurable; in Wasm
each is a `br_if` out of the nested blocks of its `br_table` to the arm's body,
with the panic on the path that falls through.

Wado's program and stack are GC arrays, so each fetch and each stack access is
an `array.get` or `array.set` that wasmtime checks. Its `variant` is a GC struct
per case, told apart by one `ref.test` after another, but this dispatch is the
smaller part of the gap: the same loop over a C-style `enum` dispatched by
`br_table` stays far behind C.

## Summary

The cost of Wasm for one language is its Wasm row over its native row. The
cost of Wado within Wasm is its row over the faster of the other two Wasm rows.

| Benchmark      | C: Wasm / native | Rust: Wasm / native | Wado / best other Wasm |
| -------------- | ---------------: | ------------------: | ---------------------: |
| N-body         |            1.15x |               1.06x |                  2.31x |
| Fannkuch-redux |            1.42x |               1.01x |                  1.62x |
| Binary-trees   |            1.06x |               1.27x |                  0.66x |
| Interpreter    |            1.04x |               2.00x |                  4.80x |

## Running

```sh
mise run benchmark-wasm-all             # every benchmark, from the repository root
mise run -C benchmark-wasm nbody        # one: nbody, fannkuch, binary-trees, interp
mise exec -- node benchmark/pick.ts run1.log run2.log run3.log   # best of three
```

`benchmark-wasm-all` first builds the wasmtime CLI from `vendor/wasmtime`.
Running one benchmark alone needs that build (`mise run build-wasmtime`).
Prerequisites: `cc`, `rustc` with the `wasm32-wasip1` target, and wasi-sdk,
which `mise install` in this directory provides. `WASMTIME_EXTRA_FLAGS` appends
flags to every Wasm row.
