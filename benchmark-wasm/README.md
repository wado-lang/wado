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

Environment: Wado 2026-12-06, wasmtime 51.0.0, clang 18.1.3, wasi-sdk 34
(clang 23.1.0), rustc 1.100.1, Ubuntu 24.04 x86_64 (Linux 6.18), a cloud VM.

## Method

Five rows per benchmark:

| Row           | Built with                                                                  | Runs on  |
| ------------- | --------------------------------------------------------------------------- | -------- |
| C (native)    | `clang -O3`                                                                 | the host |
| Rust (native) | `rustc -C opt-level=3 -C codegen-units=1 -C panic=abort`                    | the host |
| C (Wasm)      | wasi-sdk `clang --target=wasm32-wasip1 -O3 -msimd128`                       | wasmtime |
| Rust (Wasm)   | the same `rustc` flags, `--target wasm32-wasip1 -C target-feature=+simd128` | wasmtime |
| Wado (Wasm)   | `wado compile -O2`, no profile (no benchmark here records one)              | wasmtime |

Both C rows build with clang, so their gap is Wasm rather than a change of
compiler; gcc's native code runs fannkuch faster than either. The two clangs
are not one version, which the native and Wasm rows of N-body show.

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
| C (native)     | 15.93 M steps/s |   6.279 | 1.59x   |
| Rust (native)  | 25.30 M steps/s |   3.953 | 1.00x   |
| C (Wasm)       | 16.35 M steps/s |   6.117 | 1.55x   |
| Rust (Wasm)    | 21.09 M steps/s |   4.742 | 1.20x   |
| Wado (Wasm)    | 12.56 M steps/s |   7.961 | 2.01x   |

C (Wasm) beats C (native) here: wasi-sdk's clang 23 generates better code for
this loop than the system's clang 18.

C and Rust size the array at five bodies, a constant, but that is not what
keeps them ahead: C with the count read at run time is 4% slower. Wado's bodies
are a `List` of GC structs, so each body read is an `array.get` that wasmtime
checks. Wado's own index checks are gone: the optimizer proves each index in
range, and moves the read of `bodies[i]` out of the loop over `j`, behind that
loop's entry test, since the loop may run zero times and `array.get` traps.
Hoisting the read by hand gains nothing more.

### Fannkuch-redux

Every permutation of 1..9, each flipped until 1 is first: small integer arrays
and short, data-dependent loops. Result: `8629 30`.

| Implementation |      Throughput | ms/iter | vs best |
| -------------- | --------------: | ------: | ------- |
| C (native)     | 17.44 M perms/s |  20.813 | 1.00x   |
| Rust (native)  | 15.09 M perms/s |  24.055 | 1.16x   |
| C (Wasm)       | 14.33 M perms/s |  25.321 | 1.22x   |
| Rust (Wasm)    | 15.25 M perms/s |  23.789 | 1.14x   |
| Wado (Wasm)    |  9.37 M perms/s |  38.745 | 1.86x   |

C and Rust index linear memory, where wasmtime adds no check of its own: a
guard region of virtual memory catches an access out of range. C's Wasm row
pays in two other places, counted with callgrind:

| Where C (Wasm) spends more         | C (native) |  C (Wasm) |
| ---------------------------------- | ---------: | --------: |
| Instructions in the benchmark body |      88.7M |      130M |
| Instructions in `memory.copy`      |          — | about 22M |

Cranelift emits more instructions than LLVM for the same loop: it extends each
32-bit address to 64 bits, does not rotate loops, and spills more. Each
`memory.copy` of a few bytes is a call out of the compiled code into wasmtime.

A Wado `List` is a GC array, and wasmtime checks the null, the index and the
address of each `array.get` and `array.set`. That is the whole of Wado's gap:
the same Wado program over a `LinearArray`, with the indexing marked
`unchecked`, runs ahead of both other Wasm rows.

### Binary-trees

Builds and walks one tree of depth 15, then many of depth 4 to 14 beside one
long-lived tree of depth 14: one allocation per node, most dying young. Result: `3222190`
nodes.

| Implementation |      Throughput | ms/iter | vs best |
| -------------- | --------------: | ------: | ------- |
| C (native)     | 49.04 M nodes/s |  65.709 | 1.80x   |
| Rust (native)  | 55.82 M nodes/s |  57.723 | 1.58x   |
| C (Wasm)       | 60.79 M nodes/s |  53.003 | 1.45x   |
| Rust (Wasm)    | 43.89 M nodes/s |  73.416 | 2.01x   |
| Wado (Wasm)    | 88.21 M nodes/s |  36.530 | 1.00x   |

C calls `malloc` and `free` per node, Rust allocates a `Box` and drops it: glibc
natively, wasi-libc's dlmalloc and Rust's dlmalloc in Wasm. Wado allocates on
the WasmGC heap, where wasmtime's copying collector bump-allocates and never
touches a node that is dead when it collects.

### Bytecode interpreter

A stack machine running a counted loop of 1,000,000 iterations, 17 instructions
each: one dispatch per instruction. Result: `2028822816`.

| Implementation |        Throughput | ms/iter | vs best |
| -------------- | ----------------: | ------: | ------- |
| C (native)     | 758.55 M instrs/s |  22.411 | 1.00x   |
| Rust (native)  | 638.07 M instrs/s |  26.643 | 1.19x   |
| C (Wasm)       | 636.50 M instrs/s |  26.708 | 1.19x   |
| Rust (Wasm)    | 333.33 M instrs/s |  51.000 | 2.28x   |
| Wado (Wasm)    | 158.35 M instrs/s | 107.358 | 4.79x   |

C dispatches with a `switch` on an `enum` field, Rust and Wado with a `match` on
an enum with payloads. Each instruction reads and writes a 256-slot stack.

Rust checks every index; in Wasm each check is a `br_if` out of the nested
blocks of its `br_table`. The other half of its gap is inlining: the
interpreter's loop, inlined into the harness, keeps less in registers and
spills the stack's base. With `get_unchecked` and `#[inline(never)]` on the
loop, Rust (Wasm) runs level with C (Wasm).

Wado's program and stack are GC arrays, and its `variant` is a GC struct per
case, told apart by one `ref.test` after another. The same interpreter over a
C-style `enum` and `LinearArray` shows where the time goes, step by step, each
row's time over that of C (Wasm), measured beside it:

| Wado variant, cumulative                         | vs C (Wasm) |
| ------------------------------------------------ | ----------: |
| `LinearArray` program and stack, checked         |       1.79x |
| Reads marked `unchecked`                         |       1.40x |
| Writes marked `unchecked`                        |       1.14x |
| The stack's base pointer hoisted out of the loop |       1.02x |

The optimizer now hoists that base pointer itself, so the last row needs no
change to the source.

## Summary

The cost of Wasm for one language is its Wasm row over its native row. The
cost of Wado within Wasm is its row over the faster of the other two Wasm rows.

| Benchmark      | C: Wasm / native | Rust: Wasm / native | Wado / best other Wasm |
| -------------- | ---------------: | ------------------: | ---------------------: |
| N-body         |            0.97x |               1.20x |                  1.68x |
| Fannkuch-redux |            1.22x |               0.99x |                  1.63x |
| Binary-trees   |            0.81x |               1.27x |                  0.69x |
| Interpreter    |            1.19x |               1.91x |                  4.02x |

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
